//! What btdu asks the kernel about a btrfs filesystem.
//!
//! The structures are those of `linux/btrfs.h` and `linux/btrfs_tree.h`.

use std::collections::HashMap;
use std::ffi::CStr;
use std::fs::File;
use std::mem::offset_of;
use std::ops::RangeInclusive;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;

use nix::errno::Errno;
use nix::sys::statfs::{BTRFS_SUPER_MAGIC, fstatfs};

/// The tree with the subvolumes. Samples can refer to it as if it were a subvolume itself.
pub const ROOT_TREE: u64 = 1;
const CHUNK_TREE: u64 = 3;
const DEVICE_TREE: u64 = 4;
/// The top-level subvolume.
pub const TOP_LEVEL: u64 = 5;

/// The inode number of the root directory in each subvolume. Nothing else has it.
pub const ROOT_DIRECTORY: u64 = 256;

/// The kinds of items in trees.
const INODE_REFERENCE:     u8 = 12;
const INODE_REFERENCE2:    u8 = 13;
const ROOT_BACK_REFERENCE: u8 = 144;
const DEVICE_EXTENT:       u8 = 204;
const CHUNK:               u8 = 228;

/// Flags of chunks: what they contain, and how that is distributed over the devices.
pub mod chunk_flags {
    pub const DATA:     u64 = 1 << 0;
    pub const SYSTEM:   u64 = 1 << 1;
    pub const METADATA: u64 = 1 << 2;
    pub const RAID0:    u64 = 1 << 3;
    pub const RAID10:   u64 = 1 << 6;
    pub const RAID5:    u64 = 1 << 7;
    pub const RAID6:    u64 = 1 << 8;

    /// What the tree calls each flag, from the lowest bit upwards.
    pub const NAMES: [&str; 11] = [
        "\0DATA", "\0SYSTEM", "\0METADATA", "\0RAID0", "\0RAID1", "\0DUP", "\0RAID10", "\0RAID5", "\0RAID6",
        "\0RAID1C3", "\0RAID1C4",
    ];

    /// The flags from RAID0 on. If none of them is set, there is only one copy on one device.
    pub const PROFILES: u64 = (1 << NAMES.len()) - (1 << 3);
}

/// The name of an error, for example `ENOENT`.
pub fn error_name(number: i32) -> String {
    match Errno::from_raw(number) {
        Errno::UnknownErrno => number.to_string(),
        error               => format!("{error:?}"),
    }
}

/// Something that btdu wanted to know and couldn't find out.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    /// What btdu tried, in a few words. A sample that fails counts for an item with this name, so
    /// changing it makes exports of different versions hard to compare.
    pub what: String,
    /// The number of the error, or 0 if there is none.
    pub errno: i32,
    /// The path that this is about, or empty.
    pub path: Vec<u8>,
}

/// What [`owners`] tried if it fails.
const LOGICAL_OWNERS: &str = "logical ino";

impl Failure {
    pub fn new(what: &str) -> Failure {
        Failure { what: what.to_string(), errno: 0, path: Vec::new() }
    }

    /// Makes a function that adds `what` to the error of the last system call.
    fn of(what: &str) -> impl Fn(Errno) -> Failure {
        move |errno| {
            // Some errors in the kernel have numbers that programs shouldn't see, and don't know
            let errno = if errno == Errno::UnknownErrno { Errno::last_raw() } else { errno as i32 };
            Failure { what: what.to_string(), errno, path: Vec::new() }
        }
    }

    /// Whether this says that nothing uses the data that was asked about.
    pub fn is_unused(&self) -> bool {
        self.what == LOGICAL_OWNERS && self.errno == Errno::ENOENT as i32
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.what)?;
        if !self.path.is_empty() {
            write!(f, " '{}'", String::from_utf8_lossy(&self.path))?;
        }
        if self.errno != 0 {
            write!(f, ": {}", std::io::Error::from_raw_os_error(self.errno))?;
        }
        Ok(())
    }
}

type Result<T> = std::result::Result<T, Failure>;

// Structures

#[repr(C)]
struct SearchArguments {
    tree: u64,
    min_object: u64,
    max_object: u64,
    min_offset: u64,
    max_offset: u64,
    min_transaction: u64,
    max_transaction: u64,
    min_kind: u32,
    max_kind: u32,
    /// How many items to find at most, and then how many were found.
    items: u32,
    unused: [u32; 9],
    buffer_size: u64,
    /// For each item a header of 32 bytes, and then the item.
    buffer: [u8; 1 << 16],
}

#[repr(C)]
struct LookupArguments {
    tree: u64,
    object: u64,
    name: [u8; 4080],
}

#[repr(C)]
struct FilesystemInfo {
    max_device: u64,
    device_count: u64,
    id: [u8; 16],
    unused: [u64; 124],
}

#[repr(C)]
struct DeviceInfo {
    device: u64,
    uuid: [u8; 16],
    bytes_used: u64,
    total_bytes: u64,
    unused: [u64; 379],
    path: [u8; 1024],
}

#[repr(C)]
struct PathsArguments {
    inode: u64,
    /// The number of bytes in the buffer.
    size: u64,
    unused: [u64; 4],
    /// The address of the buffer.
    buffer: u64,
}

#[repr(C)]
struct OwnersArguments {
    logical: u64,
    /// The number of bytes in the buffer.
    size: u64,
    unused: [u64; 3],
    flags: u64,
    /// The address of the buffer.
    buffer: u64,
}

#[repr(C)]
struct SubvolumeArguments {
    unused: i64,
    /// Ends with a zero byte.
    name: [u8; 4088],
}

impl SubvolumeArguments {
    fn new(name: &CStr) -> nix::Result<SubvolumeArguments> {
        let name = name.to_bytes_with_nul();
        let mut arguments = SubvolumeArguments { unused: 0, name: [0; 4088] };
        arguments.name.get_mut(..name.len()).ok_or(Errno::ENAMETOOLONG)?.copy_from_slice(name);
        Ok(arguments)
    }
}

/// Finds owners of an extent even if none of them uses the given part of it.
const IGNORE_OFFSET: u64 = 1;

nix::ioctl_write_ptr!(snapshot_destroy, 0x94, 15, SubvolumeArguments);
nix::ioctl_readwrite!(inode_lookup,    0x94, 18, LookupArguments);
nix::ioctl_readwrite!(device_info,     0x94, 30, DeviceInfo);
nix::ioctl_read!     (filesystem_info, 0x94, 31, FilesystemInfo);
nix::ioctl_readwrite!(inode_paths,     0x94, 35, PathsArguments);
nix::ioctl_readwrite!(logical_owners,  0x94, 36, OwnersArguments);
nix::ioctl_readwrite!(logical_owners2, 0x94, 59, OwnersArguments);

// The number doesn't include the size of the buffer
const TREE_SEARCH: nix::libc::Ioctl = nix::request_code_readwrite!(0x94, 17, offset_of!(SearchArguments, buffer)) as _;
nix::ioctl_readwrite_bad!(tree_search, TREE_SEARCH, SearchArguments);

/// What the kernel fills with a list: a header, a list of numbers, and more that these refer to.
struct ListBuffer {
    // The kernel wants this alignment
    words: Vec<u64>,
}

impl ListBuffer {
    const BYTES: u64 = 1 << 16;
    /// The header consists of 4 numbers with 32 bits each. The third is the length of the list, and
    /// the last one is how much longer it would be if there were more space.
    const HEADER_WORDS: usize = 2;

    fn new() -> ListBuffer {
        ListBuffer { words: vec![0; Self::BYTES as usize / 8] }
    }

    fn address(&mut self) -> u64 {
        self.words.as_mut_ptr() as u64
    }

    fn list(&self) -> &[u64] {
        &self.words[Self::HEADER_WORDS..][..self.lengths()[0] as usize]
    }

    /// Whether the kernel left out a part of the list.
    fn is_incomplete(&self) -> bool {
        self.lengths()[1] > 0
    }

    /// How many items of the list are there, and how many the kernel left out.
    fn lengths(&self) -> [u32; 2] {
        let bytes = self.words[1].to_ne_bytes();
        let (lengths, _) = bytes.as_chunks();
        [lengths[0], lengths[1]].map(u32::from_ne_bytes)
    }

    /// The string that starts `position` bytes after the header, and ends with a zero byte.
    fn string(&self, position: u64) -> Vec<u8> {
        let bytes = self.words[Self::HEADER_WORDS..].iter().flat_map(|word| word.to_ne_bytes());
        bytes.skip(position as usize).take_while(|&byte| byte != 0).collect()
    }
}

// Trees

/// The number of 1 to 8 bytes at a position in an item of a tree.
fn number<const N: usize>(item: &[u8], position: usize) -> Result<u64> {
    let bytes = item.get(position..position + N).ok_or_else(|| Failure::new("an item is too short"))?;
    Ok(bytes.iter().rev().fold(0, |number, &byte| number << 8 | u64::from(byte)))
}

/// Finds items in a tree, and calls `each` with the object, the offset and the content of each.
///
/// These are the items of a kind that belong to `objects`.
fn search(
    fs: &File,
    tree: u64,
    objects: RangeInclusive<u64>,
    kind: u8,
    mut each: impl FnMut(u64, u64, &[u8]) -> Result<()>,
) -> Result<()> {
    let mut object = *objects.start();
    let mut offset = 0;
    loop {
        // The order of items is by object, kind and offset, as if these were one long number. So
        // there can be items of other kinds between those that are wanted
        let mut arguments = SearchArguments {
            tree,
            min_object: object,
            max_object: *objects.end(),
            min_offset: offset,
            max_offset: u64::MAX,
            min_transaction: 0,
            max_transaction: u64::MAX,
            min_kind: kind.into(),
            max_kind: kind.into(),
            items: u32::MAX,
            unused: [0; 9],
            buffer_size: 1 << 16,
            buffer: [0; 1 << 16],
        };
        // SAFETY: the structure is the one that the kernel expects
        unsafe { tree_search(fs.as_raw_fd(), &mut arguments) }.map_err(Failure::of("tree search"))?;
        if arguments.items == 0 {
            return Ok(());
        }

        let mut rest = &arguments.buffer[..];
        let mut last = (0, 0, 0);
        for _ in 0..arguments.items {
            let (header, after) = rest.split_at(32);
            let word = |index: usize| u64::from_ne_bytes(header[index * 8..][..8].try_into().expect("there are 8 bytes"));
            let half = |index: usize| u32::from_ne_bytes(header[index * 4..][..4].try_into().expect("there are 4 bytes"));
            last = (word(1), half(6), word(2));
            let (item, after) = after.split_at(half(7) as usize);
            rest = after;
            if objects.contains(&last.0) && last.1 == u32::from(kind) {
                each(last.0, last.2, item)?;
            }
        }

        // Continue with the next possible item of the wanted kind
        let (last_object, last_kind, last_offset) = last;
        let next = if last_kind < kind.into() {
            Some((last_object, 0))
        } else if last_kind == kind.into() && last_offset < u64::MAX {
            Some((last_object, last_offset + 1))
        } else {
            last_object.checked_add(1).map(|object| (object, 0))
        };
        let Some(next) = next.filter(|(object, _)| objects.contains(object)) else {
            return Ok(());
        };
        (object, offset) = next;
    }
}

/// A part of the logical space, and where it is on the devices.
#[derive(Clone, Debug, PartialEq)]
pub struct Chunk {
    pub logical: u64,
    pub length: u64,
    /// See [`chunk_flags`].
    pub flags: u64,
    /// How many bytes go to one device before the next one gets some.
    pub stripe_length: u64,
    /// The device and the position on it for each stripe.
    pub stripes: Vec<(u64, u64)>,
}

/// Lists all chunks, sorted by address.
pub fn chunks(fs: &File) -> Result<Vec<Chunk>> {
    let mut chunks = Vec::new();
    search(fs, CHUNK_TREE, 0..=u64::MAX, CHUNK, |_, logical, item| {
        let mut stripes = Vec::new();
        for index in 0..number::<2>(item, 44)? as usize {
            let start = 48 + index * 32;
            stripes.push((number::<8>(item, start)?, number::<8>(item, start + 8)?));
        }
        chunks.push(Chunk {
            logical,
            length: number::<8>(item, 0)?,
            flags: number::<8>(item, 24)?,
            stripe_length: number::<8>(item, 16)?,
            stripes,
        });
        Ok(())
    })?;
    Ok(chunks)
}

/// A part of a device that belongs to a chunk.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceExtent {
    pub offset: u64,
    pub length: u64,
    /// The logical address of the chunk.
    pub chunk: u64,
}

/// Lists the parts of a device that belong to chunks, in the order of their positions.
pub fn device_extents(fs: &File, device: u64) -> Result<Vec<DeviceExtent>> {
    let mut extents = Vec::new();
    search(fs, DEVICE_TREE, device..=device, DEVICE_EXTENT, |_, offset, item| {
        extents.push(DeviceExtent { offset, chunk: number::<8>(item, 16)?, length: number::<8>(item, 24)? });
        Ok(())
    })?;
    Ok(extents)
}

/// Where a subvolume is.
#[derive(Clone, Debug, PartialEq)]
pub struct SubvolumePlace {
    /// The subvolume that contains it.
    pub parent: u64,
    /// Its path in the parent.
    pub path: Vec<u8>,
}

/// Finds out where a subvolume is. Returns None for the top level, for a deleted subvolume, and for
/// a tree that isn't a subvolume.
pub fn subvolume_place(fs: &File, subvolume: u64) -> Result<Option<SubvolumePlace>> {
    let mut place = None;
    search(fs, ROOT_TREE, subvolume..=subvolume, ROOT_BACK_REFERENCE, |_, parent, item| {
        let length = number::<2>(item, 16)? as usize;
        let name = item.get(18..18 + length).ok_or_else(|| Failure::new("an item is too short"))?;
        let (_, mut path) = lookup(fs, parent, number::<8>(item, 0)?)?;
        path.extend_from_slice(name);
        if place.replace(SubvolumePlace { parent, path }).is_some() {
            return Err(Failure::new("Multiple root locations"));
        }
        Ok(())
    })?;
    Ok(place)
}

// Other questions

/// Finds the path of a directory in a subvolume. It is empty or ends with a slash.
///
/// Also returns the id of the subvolume. If `subvolume` is 0, it is the one that `fs` is in.
fn lookup(fs: &File, subvolume: u64, directory: u64) -> Result<(u64, Vec<u8>)> {
    let mut arguments = LookupArguments { tree: subvolume, object: directory, name: [0; 4080] };
    // SAFETY: the structure is the one that the kernel expects
    unsafe { inode_lookup(fs.as_raw_fd(), &mut arguments) }.map_err(Failure::of("ino lookup"))?;
    let path = arguments.name.split(|&byte| byte == 0).next().unwrap_or_default();
    Ok((arguments.tree, path.to_vec()))
}

/// Whether a file or directory is on a btrfs filesystem.
pub fn is_btrfs(file: &File) -> nix::Result<bool> {
    Ok(fstatfs(file)?.filesystem_type() == BTRFS_SUPER_MAGIC)
}

/// The id of the subvolume that has `directory` as its root directory, or None if it is another
/// directory. It must be on btrfs.
pub fn subvolume_id(directory: &File) -> Result<Option<u64>> {
    let metadata = directory.metadata().map_err(|error| Failure {
        errno: error.raw_os_error().unwrap_or(0),
        ..Failure::new("fstat")
    })?;
    if metadata.ino() != ROOT_DIRECTORY {
        return Ok(None);
    }
    Ok(Some(lookup(directory, 0, ROOT_DIRECTORY)?.0))
}

fn info(fs: &File) -> Result<FilesystemInfo> {
    let mut info = FilesystemInfo { max_device: 0, device_count: 0, id: [0; 16], unused: [0; 124] };
    // SAFETY: the structure is the one that the kernel expects
    unsafe { filesystem_info(fs.as_raw_fd(), &mut info) }.map_err(Failure::of("fs info"))?;
    Ok(info)
}

/// The UUID of the filesystem.
pub fn filesystem_id(fs: &File) -> Result<[u8; 16]> {
    Ok(info(fs)?.id)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: u64,
    /// How many bytes the filesystem uses at most.
    pub total_bytes: u64,
    pub path: Vec<u8>,
}

/// Lists the devices of the filesystem.
pub fn devices(fs: &File) -> Result<Vec<Device>> {
    let info = info(fs)?;
    let mut devices = Vec::new();
    for id in 0..=info.max_device {
        let mut device =
            DeviceInfo { device: id, uuid: [0; 16], bytes_used: 0, total_bytes: 0, unused: [0; 379], path: [0; 1024] };
        // SAFETY: the structure is the one that the kernel expects
        match unsafe { device_info(fs.as_raw_fd(), &mut device) } {
            Err(Errno::ENODEV) => continue,
            result => result.map_err(Failure::of("dev info"))?,
        };
        let path = device.path.split(|&byte| byte == 0).next().unwrap_or_default().to_vec();
        devices.push(Device { id, total_bytes: device.total_bytes, path });
    }
    if devices.len() as u64 != info.device_count {
        return Err(Failure::new("Unexpected number of devices"));
    }
    Ok(devices)
}

/// A file that uses an extent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Owner {
    pub inode: u64,
    pub subvolume: u64,
}

/// Finds the files that use the data at a logical address. A file is there as often as it uses it.
///
/// If `ignore_offset`, finds the files that use anything of the extent that contains the address.
pub fn owners(fs: &File, logical: u64, ignore_offset: bool) -> Result<Vec<Owner>> {
    let mut buffer = ListBuffer::new();
    let mut arguments = OwnersArguments {
        logical,
        size: ListBuffer::BYTES,
        unused: [0; 3],
        flags: if ignore_offset { IGNORE_OFFSET } else { 0 },
        buffer: buffer.address(),
    };
    // SAFETY: the structure is the one that the kernel expects, and the buffer is as large as it says
    unsafe {
        // Linux before 4.15 has only the first one
        if ignore_offset {
            logical_owners2(fs.as_raw_fd(), &mut arguments)
        } else {
            logical_owners(fs.as_raw_fd(), &mut arguments)
        }
    }
    .map_err(Failure::of(LOGICAL_OWNERS))?;
    // For each owner: the inode, where in the file, and the subvolume
    let (owners, _) = buffer.list().as_chunks();
    Ok(owners.iter().map(|&[inode, _, subvolume]| Owner { inode, subvolume }).collect())
}

/// Takes the first `count` bytes from `item`, which then starts after them. It is an error if there
/// aren't as many.
fn take<'a>(item: &mut &'a [u8], count: usize) -> Result<&'a [u8]> {
    item.split_off(..count).ok_or_else(|| Failure::new("an item is too short"))
}

/// Finds all paths of a file, even if there are many. This is slower than [`paths`].
///
/// Leaves out those in directories without a path, for example because they were deleted in the
/// meantime. It is only an error if there isn't any other path.
fn many_paths(subvolume: &File, inode: u64) -> Result<Vec<Vec<u8>>> {
    let mut names = Vec::new();
    // One item has the names in one directory. The other kind is for those that don't fit there
    search(subvolume, 0, inode..=inode, INODE_REFERENCE, |_, directory, mut item| {
        while !item.is_empty() {
            let length = number::<2>(take(&mut item, 10)?, 8)?;
            names.push((directory, take(&mut item, length as usize)?.to_vec()));
        }
        Ok(())
    })?;
    search(subvolume, 0, inode..=inode, INODE_REFERENCE2, |_, _, mut item| {
        while !item.is_empty() {
            let header = take(&mut item, 18)?;
            names.push((number::<8>(header, 0)?, take(&mut item, number::<2>(header, 16)? as usize)?.to_vec()));
        }
        Ok(())
    })?;
    let mut directories = HashMap::new();
    let mut paths = Vec::new();
    let mut result = Ok(());
    for (directory, name) in names {
        match directories.entry(directory).or_insert_with(|| lookup(subvolume, 0, directory)) {
            Ok((_, directory)) => paths.push([&directory[..], &name].concat()),
            Err(failure)       => result = Err(failure.clone()),
        }
    }
    if paths.is_empty() {
        result?;
    }
    Ok(paths)
}

/// Finds all paths of a file. `subvolume` is any directory in the subvolume that contains it, and
/// the paths start at its root.
pub fn paths(subvolume: &File, inode: u64) -> Result<Vec<Vec<u8>>> {
    let mut buffer = ListBuffer::new();
    let mut arguments = PathsArguments { inode, size: ListBuffer::BYTES, unused: [0; 4], buffer: buffer.address() };
    // SAFETY: the structure is the one that the kernel expects, and the buffer is as large as it says
    unsafe { inode_paths(subvolume.as_raw_fd(), &mut arguments) }.map_err(Failure::of("ino paths"))?;
    // The kernel returns at most 4 KiB
    if buffer.is_incomplete() {
        return many_paths(subvolume, inode);
    }
    Ok(buffer.list().iter().map(|&position| buffer.string(position)).collect())
}

/// Deletes the subvolume that has a name in a directory, with everything in it. Fails with
/// `ENOTEMPTY` if it contains other subvolumes.
pub fn delete_subvolume(directory: &File, name: &CStr) -> nix::Result<()> {
    let arguments = SubvolumeArguments::new(name)?;
    // SAFETY: the structure is the one that the kernel expects
    unsafe { snapshot_destroy(directory.as_raw_fd(), &arguments) }?;
    Ok(())
}

/// Makes an empty subvolume in a directory.
#[cfg(test)]
pub fn create_subvolume(directory: &File, name: &CStr) -> nix::Result<()> {
    nix::ioctl_write_ptr!(subvolume_create, 0x94, 14, SubvolumeArguments);
    let arguments = SubvolumeArguments::new(name)?;
    // SAFETY: the structure is the one that the kernel expects
    unsafe { subvolume_create(directory.as_raw_fd(), &arguments) }?;
    Ok(())
}

const _: () = {
    assert!(size_of::<SubvolumeArguments>() == 4096);
    assert!(offset_of!(SearchArguments, buffer) == 112);
    assert!(size_of::<LookupArguments>() == 4096);
    assert!(size_of::<FilesystemInfo>() == 1024);
    assert!(size_of::<DeviceInfo>() == 4096 && offset_of!(DeviceInfo, path) == 3072);
    assert!(size_of::<PathsArguments>() == 56);
    assert!(size_of::<OwnersArguments>() == 56);
};
