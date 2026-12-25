//! A process that takes samples: it chooses random places, and asks btrfs who uses them.
//!
//! These are processes of their own because btrfs can take long to answer, and until then, nothing
//! can stop the thread that asked, not even the end of its process.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Instant;

use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::sys::prctl;
use nix::sys::signal::Signal;

use crate::btrfs::{self, Chunk, Device, DeviceExtent, Failure, TOP_LEVEL, chunk_flags};
use crate::disk_map;
use crate::protocol::{Message, Sample, Use};
use crate::random::Random;
use crate::samples::Offset;

/// A part of the space that samples are chosen from.
#[derive(Clone, Debug, PartialEq)]
struct Zone {
    /// The flags of the chunk, or 0 if this isn't part of one.
    chunk_flags: u64,
    /// The logical address of the chunk, or what this is instead. Also the device, and where on it
    /// this starts, if the space is that of the devices.
    start: Offset,
    length: u64,
    /// None if this isn't a part of a chunk on a device.
    stripes: Option<Stripes>,
}

/// Which part of a chunk is on a device. Each device in turn gets a stripe of data.
#[derive(Clone, Debug, PartialEq)]
struct Stripes {
    /// How many bytes a stripe has.
    length: u64,
    /// In how many places the chunk is. Each is on another device, except for DUP.
    devices: u64,
    /// Which of these places this is, starting with 0.
    device: u64,
}

impl Stripes {
    /// How far the data that is `distance` bytes after the start of the chunk on this device is from
    /// the start of the chunk in the logical space. `chunk_flags` are those of the chunk.
    ///
    /// Parity is computed from all data stripes of its row. One of them stands for it. It is another
    /// one in other rows, and for the two parity stripes of RAID6, so that each file gets its share.
    fn logical_distance(&self, chunk_flags: u64, distance: u64) -> u64 {
        let &Stripes { length, devices, device } = self;
        let row = distance / length;
        let stripe = if chunk_flags & chunk_flags::RAID0 != 0 {
            row * devices + device
        } else if chunk_flags & chunk_flags::RAID10 != 0 {
            // Each two devices have the same
            row * (devices / 2) + device / 2
        } else if chunk_flags & (chunk_flags::RAID5 | chunk_flags::RAID6) != 0 {
            let data_stripes = devices - if chunk_flags & chunk_flags::RAID5 != 0 { 1 } else { 2 };
            // Each row starts one device later than the one before. The parity comes after the data
            let mut column = (device + devices - row % devices) % devices;
            if column >= data_stripes {
                column = (row / devices + column) % data_stripes;
            }
            row * data_stripes + column
        } else {
            row
        };
        stripe * length + distance % length
    }
}

impl Zone {
    /// The place that is `distance` bytes after the start.
    fn place(&self, distance: u64) -> Offset {
        let Offset { mut logical, device, mut physical } = self.start;
        if let Some(stripes) = &self.stripes {
            logical += stripes.logical_distance(self.chunk_flags, distance);
        } else if self.chunk_flags != 0 {
            logical += distance;
        }
        if device != Offset::NONE.device {
            physical += distance;
        }
        Offset { logical, device, physical }
    }
}

/// The zones, one after another.
struct Space {
    zones: Vec<Zone>,
    /// Where each zone ends in the space.
    ends: Vec<u64>,
}

impl Space {
    fn new(zones: Vec<Zone>) -> Space {
        let mut end = 0;
        let ends = zones.iter().map(|zone| {
            end += zone.length;
            end
        });
        let ends = ends.collect();
        Space { zones, ends }
    }

    fn size(&self) -> u64 {
        self.ends.last().copied().unwrap_or(0)
    }

    /// Finds the flags of the chunk (see [`Zone`]) and the place at a position, which is less than
    /// the size.
    fn find(&self, position: u64) -> (u64, Offset) {
        let index = self.ends.partition_point(|&end| end <= position);
        let zone = &self.zones[index];
        (zone.chunk_flags, zone.place(position - (self.ends[index] - zone.length)))
    }
}

/// The parts of the space that btrfs makes from the devices.
fn logical_zones(chunks: &[Chunk]) -> Vec<Zone> {
    let zone = |chunk: &Chunk| Zone {
        chunk_flags: chunk.flags,
        start: Offset { logical: chunk.logical, device: Offset::NONE.device, physical: 0 },
        length: chunk.length,
        stripes: None,
    };
    chunks.iter().map(zone).collect()
}

/// The parts of a device, which has `size` bytes, or 0 if that isn't known. `extents` are those
/// parts that belong to chunks, and `chunks` are all of the filesystem, sorted by address.
fn device_zones(device: &Device, size: u64, extents: &[DeviceExtent], chunks: &[Chunk]) -> Result<Vec<Zone>, Failure> {
    let mut zones: Vec<Zone> = Vec::new();
    // Adds a zone that ends at `end`, and starts where the last one ended
    let mut add = |end: u64, logical, chunk_flags, stripes| {
        let start = zones.last().map_or(0, |zone| zone.start.physical + zone.length);
        let length = end.checked_sub(start).ok_or_else(|| Failure::new("Unordered extents"))?;
        if length > 0 {
            zones.push(Zone {
                chunk_flags,
                start: Offset { logical, device: device.id, physical: start },
                length,
                stripes,
            });
        }
        Ok(())
    };
    for extent in extents {
        add(extent.offset, Offset::HOLE, 0, None)?;
        let index = chunks.binary_search_by_key(&extent.chunk, |chunk| chunk.logical);
        let chunk = &chunks[index.map_err(|_| Failure::new("Chunk for extent not found"))?];
        let index = chunk.stripes.iter().position(|&stripe| stripe == (device.id, extent.offset));
        let stripes = Stripes {
            length:  chunk.stripe_length,
            devices: chunk.stripes.len() as u64,
            device:  index.ok_or_else(|| Failure::new("Stripe for extent not found in chunk"))? as u64,
        };
        add(extent.offset + extent.length, chunk.logical, chunk.flags, Some(stripes))?;
    }
    add(device.total_bytes, Offset::HOLE, 0, None)?;
    add(size.max(device.total_bytes), Offset::SLACK, 0, None)?;
    Ok(zones)
}

/// Lists the parts of the space: of all devices if `physical`, and otherwise of what btrfs makes
/// from them.
fn zones(fs: &File, physical: bool) -> Result<Vec<Zone>, Failure> {
    let chunks = btrfs::chunks(fs)?;
    if !physical {
        return Ok(logical_zones(&chunks));
    }
    let mut zones = Vec::new();
    for device in btrfs::devices(fs)? {
        // If the device can't be opened, for example in a container, there is just no slack
        let path = OsStr::from_bytes(&device.path);
        let size = File::open(path).and_then(|mut file| file.seek(SeekFrom::End(0))).unwrap_or(0);
        zones.extend(device_zones(&device, size, &btrfs::device_extents(fs, device.id)?, &chunks)?);
    }
    Ok(zones)
}

/// The name of the failure to find files in a subvolume if its path leads to something else.
pub const COVERED: &str = "Something is mounted over the subvolume";

fn open_directory(path: &[u8]) -> Result<File, Failure> {
    let directory = File::options().read(true).custom_flags(OFlag::O_DIRECTORY.bits()).open(OsStr::from_bytes(path));
    directory.map_err(|error| Failure {
        errno: error.raw_os_error().unwrap_or(0),
        path: path.to_vec(),
        ..Failure::new("open")
    })
}

struct Worker<'a> {
    fs: &'a File,
    /// Its UUID.
    fs_id: [u8; 16],
    /// The path at which the top-level subvolume is mounted.
    fs_path: &'a Path,
    space: Space,
    /// The paths of the subvolumes that the receiver knows, or why one doesn't have a path.
    subvolumes: HashMap<u64, Result<Vec<u8>, Failure>>,
    /// Encoded messages that weren't sent yet.
    unsent: Vec<u8>,
}

impl Worker<'_> {
    fn send(&mut self, message: Message) {
        self.unsent.extend(message.encode());
    }

    /// Forgets the subvolumes if `input`, which must not block, has a byte that asks for it.
    fn forget_if_asked(&mut self, input: &mut File) -> io::Result<()> {
        let mut bytes = [0; 64];
        match input.read(&mut bytes) {
            Ok(count) => {
                for _ in 0..count {
                    self.subvolumes.clear();
                    self.send(Message::Forgot);
                }
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Finds the path of a subvolume, or why it doesn't have one, and tells the receiver where it is.
    /// The outer error means that this can't be found out.
    fn subvolume_path(&mut self, id: u64) -> Result<Result<Vec<u8>, Failure>, Failure> {
        if let Some(known) = self.subvolumes.get(&id) {
            return Ok(known.clone());
        }
        let place = btrfs::subvolume_place(self.fs, id)?;
        let path = if let Some(place) = &place {
            self.subvolume_path(place.parent)?.map(|parent| [&parent, &b"/"[..], &place.path].concat())
        } else if id == TOP_LEVEL {
            Ok(self.fs_path.as_os_str().as_bytes().to_vec())
        } else {
            Err(Failure::new("Unresolvable root"))
        };
        self.send(Message::Subvolume { id, place });
        self.subvolumes.insert(id, path.clone());
        Ok(path)
    }

    /// Opens the root directory of a subvolume, if it is at `path`.
    fn open_subvolume(&self, id: u64, path: Vec<u8>) -> Result<File, Failure> {
        let directory = open_directory(&path)?;
        // Something else can be mounted there at any time, also another filesystem that has a
        // subvolume with the same id. Asking for the id fails on filesystems of other kinds
        if btrfs::subvolume_id(&directory).is_ok_and(|found| found == Some(id))
            && btrfs::filesystem_id(&directory).is_ok_and(|found| found == self.fs_id)
        {
            return Ok(directory);
        }
        Err(Failure { path, ..Failure::new(COVERED) })
    }

    /// Finds the files that use the data at a logical address.
    ///
    /// Returns an error only if there may be more than those that it added to `uses`.
    fn find_uses(&mut self, logical: u64, ignore_offset: bool, uses: &mut Vec<Use>) -> Result<(), Failure> {
        for owner in btrfs::owners(self.fs, logical, ignore_offset)? {
            let id = owner.subvolume;
            let path = self.subvolume_path(id)?;
            let paths = path.and_then(|path| btrfs::paths(&self.open_subvolume(id, path)?, owner.inode));
            uses.push(Use { subvolume: id, paths });
        }
        Ok(())
    }

    /// Finds out what is at a position in the space, which is less than its size.
    fn sample(&mut self, position: u64) -> Sample {
        let start = Instant::now();
        let (flags, offset) = self.space.find(position);
        let mut uses = Vec::new();
        let mut failure = None;
        let mut ignores_offset = false;
        if flags & chunk_flags::DATA != 0 {
            failure = self.find_uses(offset.logical, false, &mut uses).err();
            if uses.is_empty() && failure.is_none() {
                ignores_offset = true;
                failure = self.find_uses(offset.logical, true, &mut uses).err();
            }
        }
        Sample {
            chunk_flags: flags,
            offset,
            sector: disk_map::sector(position, self.space.size()),
            ignores_offset,
            uses,
            failure,
            duration: (start.elapsed().as_nanos() / 100) as u64,
        }
    }
}

/// Why the worker stops.
enum Stop {
    Failure(Failure),
    /// It can't reach the process that started it.
    Pipe(io::Error),
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Stop {
        Stop::Failure(failure)
    }
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Stop {
        Stop::Pipe(error)
    }
}

/// Sends samples to `out` until that fails. `input` is as for [`Worker::forget_if_asked`].
fn send_samples(fs_path: &Path, physical: bool, seed: u32, input: &mut File, out: &mut File) -> Result<(), Stop> {
    let fs = open_directory(fs_path.as_os_str().as_bytes())?;
    let space = Space::new(zones(&fs, physical)?);
    let total_size = space.size();
    if total_size == 0 {
        return Err(Failure::new("The filesystem has no chunks").into());
    }

    let fs_id = btrfs::filesystem_id(&fs)?;
    let mut worker = Worker { fs: &fs, fs_id, fs_path, space, subvolumes: HashMap::new(), unsent: Vec::new() };
    worker.send(Message::Start { total_size });
    let mut random = Random::new(seed);
    loop {
        out.write_all(&worker.unsent)?;
        worker.unsent.clear();
        worker.forget_if_asked(input)?;
        let sample = worker.sample(random.below(total_size));
        worker.send(Message::Sample(sample));
    }
}

/// Finds out whether a worker can read which chunks the filesystem that contains `fs` has, and returns
/// the reason if not. `physical` is as for [`run`].
pub fn check(fs: &File, physical: bool) -> Result<(), String> {
    zones(fs, physical).map(drop).map_err(|failure| failure.to_string())
}

/// Sends samples to standard output until nobody reads them any more. Standard input can ask it to
/// forget the subvolumes; see [`protocol`](crate::protocol).
///
/// `fs_path` is the path at which the top-level subvolume is mounted. If `physical`, the samples
/// are chosen from the space of all devices, and otherwise from what btrfs makes from them. The
/// same `seed` chooses the same places as long as the chunks stay the same.
pub fn run(fs_path: &Path, physical: bool, seed: u32) -> io::Result<()> {
    // It would be "exe", because that is the last part of the path that started this process
    prctl::set_name(c"btdu")?;
    // While this process is stopped, it can't notice that nobody reads its output any more
    prctl::set_pdeathsig(Signal::SIGKILL)?;
    // Rust's own standard output would write parts of messages at a time
    let mut out = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let mut input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    fcntl(&input, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
    let result = match send_samples(fs_path, physical, seed, &mut input, &mut out) {
        Err(Stop::Failure(failure)) => out.write_all(&Message::Failed(failure.to_string()).encode()),
        Err(Stop::Pipe(error))      => Err(error),
        Ok(())                      => Ok(()),
    };
    // The process that started this one has exited
    result.or_else(|error| if error.kind() == io::ErrorKind::BrokenPipe { Ok(()) } else { Err(error) })
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;

    use super::*;

    const STRIPE: u64 = 1 << 16;

    #[test]
    fn a_worker_forgets_when_it_is_asked() {
        let (input, mut asks) = io::pipe().unwrap();
        let mut input = File::from(OwnedFd::from(input));
        fcntl(&input, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).unwrap();
        let fs = File::open("/").unwrap();
        let subvolumes = HashMap::from([(TOP_LEVEL, Ok(vec![]))]);
        let space = Space::new(vec![]);
        let mut worker = Worker { fs: &fs, fs_id: [0; 16], fs_path: Path::new("/"), space, subvolumes, unsent: vec![] };
        worker.forget_if_asked(&mut input).unwrap();
        assert_eq!((worker.subvolumes.len(), worker.unsent.len()), (1, 0));
        asks.write_all(&[0, 0]).unwrap();
        worker.forget_if_asked(&mut input).unwrap();
        assert_eq!(worker.unsent, [Message::Forgot.encode(), Message::Forgot.encode()].concat());
        assert!(worker.subvolumes.is_empty());
        // The end doesn't ask for anything
        drop(asks);
        worker.forget_if_asked(&mut input).unwrap();
        assert_eq!(worker.unsent.len(), 2 * Message::Forgot.encode().len());
    }

    fn chunk(logical: u64, length: u64, flags: u64, stripes: &[(u64, u64)]) -> Chunk {
        Chunk { logical, length, flags, stripe_length: STRIPE, stripes: stripes.to_vec() }
    }

    #[test]
    fn logical_places_are_in_chunks() {
        let zones = logical_zones(&[chunk(1 << 30, STRIPE * 10, chunk_flags::DATA, &[(1, 0), (2, 0)])]);
        assert_eq!((zones.len(), zones[0].length), (1, STRIPE * 10));
        let distance = STRIPE * 7 + 123;
        assert_eq!(zones[0].place(distance), Offset { logical: (1 << 30) + distance, device: u64::MAX, physical: 0 });
    }

    /// Which stripe of the logical space each row of each device has.
    #[test]
    fn stripes_are_distributed_over_the_devices() {
        let check = |flags, rows: &[&[u64]]| {
            for (row, stripes) in rows.iter().enumerate() {
                for (device, &stripe) in stripes.iter().enumerate() {
                    let part = Stripes { length: STRIPE, devices: stripes.len() as u64, device: device as u64 };
                    let distance = part.logical_distance(chunk_flags::DATA | flags, STRIPE * row as u64 + 5);
                    assert_eq!(distance, STRIPE * stripe + 5, "row {row}, device {device}");
                }
            }
        };
        let raid1 = 1 << 4;
        check(0,     &[&[0], &[1], &[2]]);
        check(raid1, &[&[0, 0], &[1, 1]]);
        check(chunk_flags::RAID0,  &[&[0, 1, 2], &[3, 4, 5]]);
        check(chunk_flags::RAID10, &[&[0, 0, 1, 1], &[2, 2, 3, 3]]);
        // The parity of the first three rows counts for the first stripe of each row, and so on
        check(chunk_flags::RAID5,  &[&[0, 1, 0], &[2, 2, 3], &[5, 4, 4], &[6, 7, 7], &[9, 8, 9]]);
        check(chunk_flags::RAID6,  &[&[0, 1, 0, 1], &[3, 2, 3, 2], &[4, 5, 4, 5], &[7, 6, 7, 6], &[8, 9, 9, 8]]);
    }

    #[test]
    fn devices_have_holes_and_slack() {
        let device = Device { id: 2, total_bytes: STRIPE * 20, path: Vec::new() };
        let raid0  = chunk(1 << 30, STRIPE * 8, chunk_flags::DATA | chunk_flags::RAID0, &[(1, STRIPE), (2, STRIPE)]);
        let single = chunk(1 << 40, STRIPE * 3, chunk_flags::METADATA, &[(2, STRIPE * 5)]);
        let extents = [
            DeviceExtent { offset: STRIPE,     length: STRIPE * 4, chunk: raid0.logical },
            DeviceExtent { offset: STRIPE * 5, length: STRIPE * 3, chunk: single.logical },
        ];
        let chunks = [raid0, single];
        let zones = device_zones(&device, STRIPE * 21, &extents, &chunks).unwrap();
        let parts: Vec<_> =
            zones.iter().map(|zone| (zone.start.logical, zone.start.physical / STRIPE, zone.length / STRIPE)).collect();
        assert_eq!(parts, [
            (Offset::HOLE, 0, 1), (1 << 30, 1, 4), (1 << 40, 5, 3), (Offset::HOLE, 8, 12), (Offset::SLACK, 20, 1),
        ]);
        assert_eq!(zones[0].place(5), Offset { logical: Offset::HOLE, device: 2, physical: 5 });
        // Every second stripe of the chunk is on this device, starting with the second one
        let place = Offset { logical: (1 << 30) + STRIPE * 7 + 7, device: 2, physical: STRIPE * 4 + 7 };
        assert_eq!(zones[1].place(STRIPE * 3 + 7), place);
        let place = Offset { logical: (1 << 40) + STRIPE * 2, device: 2, physical: STRIPE * 7 };
        assert_eq!(zones[2].place(STRIPE * 2), place);

        let space = Space::new(zones.clone());
        assert_eq!(space.size(), STRIPE * 21);
        for zone in &zones {
            let start = zone.start.physical;
            let end = start + zone.length;
            assert_eq!(space.find(start), (zone.chunk_flags, zone.place(0)));
            assert_eq!(space.find(end - 1), (zone.chunk_flags, zone.place(zone.length - 1)));
        }

        // The size of the device can be unknown
        assert_eq!(device_zones(&device, 0, &extents, &chunks).unwrap(), zones[..4]);

        let error = |extents: &[DeviceExtent], chunks: &[Chunk]| device_zones(&device, 0, extents, chunks).unwrap_err().what;
        assert_eq!(error(&extents, &chunks[..1]), "Chunk for extent not found");
        assert_eq!(error(&[DeviceExtent { offset: 0, ..extents[0].clone() }], &chunks), "Stripe for extent not found in chunk");
        assert_eq!(error(&[extents[1].clone(), extents[0].clone()], &chunks), "Unordered extents");
    }
}
