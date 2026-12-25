//! Takes samples: starts workers, adds what they find to the data, and knows when to stop.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, ppoll};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

use crate::btrfs::{self, Failure, ROOT_TREE, SubvolumePlace, TOP_LEVEL, chunk_flags, error_name};
use crate::comparison::{Datasets, Live};
use crate::dataset::{Dataset, Main, Subvolume};
use crate::disk_map::{Category, DiskMap};
use crate::options::Resolution;
use crate::paths::{GlobalPath, Paths, SubPathId};
use crate::protocol::{Message, Sample, Use};
use crate::rules::PathRule;
use crate::samples::Offset;

// Adding to the data

/// The names in a path, without the empty ones that repeated slashes would give.
fn names(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.split(|&byte| byte == b'/').filter(|name| !name.is_empty())
}

/// Adds what a worker found out about a subvolume. `place` is where it is.
fn add_subvolume(main: &mut Dataset<Main>, id: u64, place: Option<SubvolumePlace>) {
    if main.subvolumes.contains_key(&id) {
        // Another worker has already found it
        return;
    }
    let sub_paths = &mut main.paths.sub_paths;
    let top = sub_paths.root();
    let path = match (&place, id) {
        (Some(SubvolumePlace { parent, path }), _) => GlobalPath {
            parent: Some(main.subvolumes[parent].path),
            sub_path: sub_paths.find_or_add_path(top, names(path)),
        },
        (None, TOP_LEVEL) => GlobalPath { parent: None, sub_path: top },
        (None, ROOT_TREE) => GlobalPath { parent: None, sub_path: sub_paths.find_or_add(top, b"\0ROOT_TREE") },
        (None, _) => {
            GlobalPath { parent: None, sub_path: sub_paths.find_or_add(top, format!("\0TREE_{id}").as_bytes()) }
        }
    };
    let is_orphan = place.is_none() && id != TOP_LEVEL && id != ROOT_TREE;
    let path = main.paths.subvolumes.push(path);
    main.subvolumes.insert(id, Subvolume { path, is_orphan });
}

/// What a sample found, for the disk map.
fn categorize(main: &Dataset<Main>, sample: &Sample) -> Category {
    let is_orphan = |user: &Use| main.subvolumes[&user.subvolume].is_orphan;
    let Sample { chunk_flags, uses, failure, .. } = sample;
    match sample.offset.logical {
        Offset::HOLE  => Category::Unallocated,
        Offset::SLACK => Category::Slack,
        _ if sample.ignores_offset && is_used(sample) => Category::Unreachable,
        _ if failure.as_ref().is_some_and(Failure::is_unused) => Category::Unused,
        _ if !uses.is_empty() && uses.iter().all(is_orphan) => Category::Orphan,
        _ if failure.is_some() || uses.iter().any(|user| user.paths.is_err()) => Category::Error,
        _ if chunk_flags & chunk_flags::SYSTEM != 0 => Category::System,
        _ if chunk_flags & chunk_flags::METADATA != 0 => Category::Metadata,
        _ => Category::Data,
    }
}

/// Whether btrfs named files that use the data, or something went wrong when btdu asked for them.
fn is_used(sample: &Sample) -> bool {
    !sample.uses.is_empty() || sample.failure.is_some()
}

/// The names of the directories in the tree that say what kind of space a sample is in.
fn kind_of_space(sample: &Sample) -> Vec<&'static str> {
    let flags = sample.chunk_flags;
    let mut names = match sample.offset.logical {
        Offset::HOLE  => vec!["\0UNALLOCATED"],
        Offset::SLACK => vec!["\0SLACK"],
        _ if flags & chunk_flags::PROFILES == 0 => vec!["\0SINGLE"],
        _ => vec![],
    };
    names.extend(chunk_flags::NAMES.iter().enumerate().rev().filter(|(bit, _)| flags >> bit & 1 != 0).map(|(_, name)| name));
    if flags & chunk_flags::DATA != 0 {
        if !is_used(sample) {
            names.push("\0NO_INODE");
        } else if sample.ignores_offset {
            names.push("\0UNREACHABLE");
        }
    }
    names
}

/// Finds or adds the path that stands for a failure.
fn failure_path(paths: &mut Paths<Main>, failure: &Failure) -> SubPathId<Main> {
    let sub_paths = &mut paths.sub_paths;
    let error = sub_paths.find_or_add_path(sub_paths.root(), [&b"\0ERROR"[..], failure.what.as_bytes()]);
    if failure.errno == 0 {
        return error;
    }
    let number = sub_paths.find_or_add(error, error_name(failure.errno).as_bytes());
    sub_paths.find_or_add_path(number, names(&failure.path))
}

/// Adds a sample to the main dataset, for which there must be a disk map.
fn add_sample(data: &mut Datasets, sample: &Sample, rules: &[PathRule]) {
    let main = &mut data.main;
    let root = main.tree.find_or_add_path(main.tree.root(), kind_of_space(sample).into_iter().map(str::as_bytes));
    let top = main.paths.sub_paths.root();
    let mut paths = Vec::new();
    for Use { subvolume, paths: found } in &sample.uses {
        let parent = Some(main.subvolumes[subvolume].path);
        let mut add = |sub_path| paths.push(GlobalPath { parent, sub_path });
        match found {
            Ok(found) if found.is_empty() => add(main.paths.sub_paths.find_or_add(top, b"\0NO_PATH")),
            Ok(found)    => found.iter().for_each(|path| add(main.paths.sub_paths.find_or_add_path(top, names(path)))),
            Err(failure) => add(failure_path(&mut main.paths, failure)),
        }
    }
    if let Some(failure) = &sample.failure {
        let sub_path = if failure.is_unused() {
            main.paths.sub_paths.find_or_add(top, b"\0UNUSED")
        } else {
            failure_path(&mut main.paths, failure)
        };
        paths.push(GlobalPath { parent: None, sub_path });
    }
    if paths.is_empty() {
        paths.push(GlobalPath { parent: None, sub_path: top });
    }

    let category = categorize(main, sample);
    let is_new = main.add_sample(root, &mut paths, sample.offset, sample.duration, rules);
    let live = data.live.as_mut().expect("this dataset is sampled");
    live.disk_map.add(sample.sector, category, is_new);
}

/// Does what a message from a worker says. Returns an error if the worker can't go on. `asked` is
/// [`Worker::asked`].
fn handle(message: Message, asked: &mut usize, data: &mut Datasets, rules: &[PathRule]) -> Result<(), String> {
    match message {
        Message::Forgot => {
            assert!(*asked > 0, "nobody asked for this");
            *asked -= 1;
        }
        // This can be about files that are deleted by now
        Message::Subvolume { .. } | Message::Sample(_) if *asked > 0 => {}
        // All workers send the same, unless btrfs changes the chunks while they start
        Message::Start { total_size }    => data.main.total_size = total_size,
        Message::Subvolume { id, place } => add_subvolume(&mut data.main, id, place),
        Message::Sample(sample)          => add_sample(data, &sample, rules),
        Message::Failed(reason)          => return Err(format!("A sampling process failed: {reason}")),
    }
    Ok(())
}

// Workers

struct Worker {
    process: Child,
    input: ChildStdin,
    output: ChildStdout,
    /// What it sent and wasn't decoded yet.
    received: Vec<u8>,
    /// How often it was asked to forget the subvolumes, and hasn't done that yet.
    asked: usize,
}

impl Worker {
    /// Runs a program that does what [`protocol`](crate::protocol) says.
    fn start(command: &mut Command) -> io::Result<Worker> {
        let mut process = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let input  = process.stdin.take().expect("it is a pipe");
        let output = process.stdout.take().expect("it is a pipe");
        fcntl(&output, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        Ok(Worker { process, input, output, received: Vec::new(), asked: 0 })
    }

    /// Asks it to forget the subvolumes, and ignores what it sends before that.
    fn forget(&mut self) {
        // If it has exited, `receive` returns an error
        let _ = self.input.write_all(&[0]);
        self.asked += 1;
    }

    fn signal(&self, signal: Signal) -> nix::Result<()> {
        // It is still a child even if it has exited, so nothing else can have its number
        kill(Pid::from_raw(self.process.id() as i32), signal)
    }

    /// Handles the messages that have arrived, until there are `max_samples` in total, or until
    /// about `deadline`.
    fn receive(
        &mut self,
        data: &mut Datasets,
        rules: &[PathRule],
        max_samples: u64,
        deadline: Instant,
    ) -> Result<(), String> {
        let mut buffer = [0; 1 << 13];
        loop {
            let mut rest = &self.received[..];
            while data.main.total_samples() < max_samples
                && let Some(message) = Message::decode(&mut rest)
                    .map_err(|error| format!("A sampling process sent a message that is damaged: {error}"))?
            {
                handle(message, &mut self.asked, data, rules)?;
            }
            let handled = self.received.len() - rest.len();
            self.received.drain(..handled);
            if data.main.total_samples() >= max_samples || Instant::now() >= deadline {
                return Ok(());
            }

            match self.output.read(&mut buffer) {
                Ok(0) => {
                    let status = self.process.wait().map_or_else(|error| error.to_string(), |status| status.to_string());
                    return Err(format!("A sampling process has ended unexpectedly ({status})"));
                }
                Ok(length) => self.received.extend_from_slice(&buffer[..length]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock  => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(format!("Can't read from a sampling process: {error}")),
            }
        }
    }
}

/// How to sample. This stays the same for the whole run of the program.
pub struct Settings {
    /// One for each worker. They choose the places.
    pub seeds: Vec<u32>,
    pub max_samples: Option<u64>,
    pub max_time: Option<Duration>,
    pub min_resolution: Option<Resolution>,
    /// See [`Live::is_auto_mounted`].
    pub is_auto_mounted: bool,
    /// Whether dropping the sampler waits until all workers have ended.
    pub waits_for_workers: bool,
}

/// Takes the samples of a dataset. Dropping this kills the workers.
pub struct Sampler {
    settings: Settings,
    workers: Vec<Worker>,
    /// Processes that were killed. The kernel can take long to end them.
    killed: Vec<Child>,
    start: Instant,
    /// Whether to stop at the limits in the settings.
    has_limits: bool,
}

impl Sampler {
    pub fn new(settings: Settings) -> Sampler {
        Sampler { settings, workers: Vec::new(), killed: Vec::new(), start: Instant::now(), has_limits: true }
    }

    /// Replaces the samples in the main dataset, if there are any, by new ones.
    pub fn start(&mut self, data: &mut Datasets) -> Result<(), String> {
        self.stop();
        let main = &mut data.main;
        main.reset();
        let fs_path = Path::new(OsStr::from_bytes(&main.fs_path));
        main.fs_id = File::open(fs_path)
            .map_err(|error| error.to_string())
            .and_then(|fs| btrfs::filesystem_id(&fs).map_err(|error| error.to_string()))
            .map_err(|error| format!("Can't examine '{}': {error}", fs_path.display()))?;
        data.live =
            Some(Live { is_paused: false, is_auto_mounted: self.settings.is_auto_mounted, disk_map: DiskMap::new() });

        for seed in &self.settings.seeds {
            // This is the same program even if another version has replaced its file
            let mut command = Command::new("/proc/self/exe");
            command.arg0("btdu").args(["--subprocess", "--seed", &seed.to_string()]);
            command.args(main.physical.then_some("--physical")).arg("--").arg(fs_path);
            let worker = Worker::start(&mut command).map_err(|error| format!("Can't start a sampling process: {error}"));
            self.workers.push(worker?);
        }
        self.start = Instant::now();
        self.has_limits = true;
        Ok(())
    }

    /// Makes sure that samples from now on aren't about files that were deleted before.
    pub fn forget_deleted(&mut self) {
        self.workers.iter_mut().for_each(Worker::forget);
    }

    /// Stops the workers if sampling is paused, because they may be running nevertheless.
    pub fn keep_pause(&self, data: &Datasets) -> Result<(), String> {
        if data.live.as_ref().is_some_and(|live| live.is_paused) {
            self.signal_workers(Signal::SIGSTOP).map_err(|error| format!("Can't pause a sampling process: {error}"))?;
        }
        Ok(())
    }

    fn signal_workers(&self, signal: Signal) -> nix::Result<()> {
        self.workers.iter().try_for_each(|worker| worker.signal(signal))
    }

    /// Stops to take samples if it does, and otherwise goes on. The main dataset can't be an import.
    pub fn toggle_pause(&mut self, data: &mut Datasets) -> io::Result<()> {
        let live = data.live.as_mut().expect("the main dataset is sampled");
        live.is_paused = !live.is_paused;
        self.signal_workers(if live.is_paused { Signal::SIGSTOP } else { Signal::SIGCONT })?;
        Ok(())
    }

    /// Kills the workers.
    pub fn stop(&mut self) {
        for mut worker in self.workers.drain(..) {
            // This only fails if it has already exited
            let _ = worker.process.kill();
            self.killed.push(worker.process);
        }
    }

    /// How long ago the sampling started.
    pub fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    /// Whether to stop, because the samples reached one of the limits in the settings.
    pub fn is_at_limit(&self, main: &Dataset<Main>) -> bool {
        let Settings { max_samples, max_time, min_resolution, .. } = self.settings;
        let samples = main.total_samples();
        let resolution = main.total_size.checked_div(samples).filter(|_| main.total_size > 0);
        self.has_limits
            && (max_samples.is_some_and(|max| samples >= max)
                || max_time.is_some_and(|max| self.elapsed() >= max)
                || min_resolution.zip(resolution).is_some_and(|(min, reached)| reached <= min.bytes(main.total_size)))
    }

    /// Goes on when the samples reach one of the limits, until the next [`Self::start`].
    pub fn forget_limits(&mut self) {
        self.has_limits = false;
    }

    /// Waits until one of `others` is readable, or if samples can be added, until workers sent
    /// something or a limit is reached. This takes at most until `end` if there is one.
    pub fn wait(&self, data: &Datasets, others: &[BorrowedFd], mut end: Option<Instant>) -> io::Result<()> {
        let mut fds: Vec<_> = others.iter().map(|&fd| PollFd::new(fd, PollFlags::POLLIN)).collect();
        if data.takes_samples() {
            fds.extend(self.workers.iter().map(|worker| PollFd::new(worker.output.as_fd(), PollFlags::POLLIN)));
            // The time can be too long to have an end
            let limit = self.settings.max_time.filter(|_| self.has_limits).and_then(|time| self.start.checked_add(time));
            end = end.into_iter().chain(limit).min();
        }
        let timeout = end.map(|end| end.saturating_duration_since(Instant::now()).into());
        match ppoll(&mut fds, timeout, None) {
            Ok(_) | Err(Errno::EINTR) => Ok(()),
            Err(error)                => Err(error.into()),
        }
    }

    /// Adds the samples that the workers sent, but not more than the limit. Takes about 1/60 s at
    /// most. `rules` choose the representatives of new groups.
    pub fn receive(&mut self, data: &mut Datasets, rules: &[PathRule]) -> Result<(), String> {
        const TURN: Duration = Duration::from_micros(1_000_000 / 60);
        let max_samples = self.settings.max_samples.filter(|_| self.has_limits).unwrap_or(u64::MAX);
        let end = Instant::now() + TURN;
        // Otherwise they could stay until this program exits
        self.killed.retain_mut(|process| !matches!(process.try_wait(), Ok(Some(_))));
        let count = self.workers.len();
        for (index, worker) in self.workers.iter_mut().enumerate() {
            let now = Instant::now();
            let share = end.saturating_duration_since(now) / (count - index) as u32;
            worker.receive(data, rules, max_samples, now + share)?;
        }
        Ok(())
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.stop();
        if self.settings.waits_for_workers {
            for process in &mut self.killed {
                // This can't fail, because nothing else waits for them
                let _ = process.wait();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;

    use super::*;
    use crate::path_set::PathSet;

    const DATA: u64 = chunk_flags::DATA;

    fn new_data() -> Datasets {
        let live = Live { is_paused: false, is_auto_mounted: false, disk_map: DiskMap::new() };
        Datasets { main: Dataset::new(), baseline: None, live: Some(live) }
    }

    fn sample(chunk_flags: u64, uses: Vec<Use>) -> Sample {
        let offset = Offset { logical: 4096, device: u64::MAX, physical: 0 };
        Sample { chunk_flags, offset, sector: 0, ignores_offset: false, uses, failure: None, duration: 10 }
    }

    fn user(subvolume: u64, paths: &[&str]) -> Use {
        Use { subvolume, paths: Ok(paths.iter().map(|path| path.as_bytes().to_vec()).collect()) }
    }

    fn failure(what: &str, errno: Errno, path: &str) -> Failure {
        Failure { what: what.to_string(), errno: errno as i32, path: path.as_bytes().to_vec() }
    }

    fn add_subvolumes(main: &mut Dataset<Main>) {
        let place = |parent, path: &str| Some(SubvolumePlace { parent, path: path.as_bytes().to_vec() });
        for (id, place) in [
            (TOP_LEVEL, None), (256, place(5, "home")), (257, place(256, "a//b/snapshot")), (300, None), (ROOT_TREE, None),
            (301, place(300, "nested")),
            // Another worker found it too, after it was renamed
            (256, place(5, "new")),
        ] {
            add_subvolume(main, id, place);
        }
    }

    #[test]
    fn deleted_subvolumes_are_forgotten() {
        let mut data = new_data();
        add_subvolumes(&mut data.main);
        let mut deleted = PathSet::default();
        deleted.insert([&b"home"[..], b"a"]);
        data.main.evict(&deleted, &[]);
        assert_eq!(Vec::from_iter(data.main.subvolumes.keys().copied()), [ROOT_TREE, TOP_LEVEL, 256, 300, 301]);
        // A new worker can't find it any more
        add_subvolume(&mut data.main, 257, None);
        assert!(data.main.subvolumes[&257].is_orphan);
    }

    /// Adds a sample to an empty dataset, and returns the paths of all leaves of the tree, sorted,
    /// and the category on the disk map.
    fn leaves(sample: &Sample) -> (Vec<String>, Category) {
        let mut data = new_data();
        data.main.expert = true;
        add_subvolumes(&mut data.main);
        add_sample(&mut data, sample, &[]);
        let tree = &data.main.tree;
        let leaves = tree.ids().filter(|&node| tree.children(node).next().is_none());
        let print = |name: &[u8]| String::from_utf8_lossy(name).replace('\0', "~");
        let mut leaves: Vec<_> =
            leaves.map(|leaf| tree.path(leaf).into_iter().map(print).collect::<Vec<_>>().join("/")).collect();
        leaves.sort();
        let category = data.live.unwrap().disk_map.summarize(1)[0].unwrap().0;
        (leaves, category)
    }

    #[test]
    fn the_tree_starts_with_the_kind_of_space() {
        let kind = |flags| leaves(&sample(flags, vec![]));
        let expected = |path: &str, category| (vec![path.to_string()], category);
        assert_eq!(kind(DATA), expected("~SINGLE/~DATA/~NO_INODE", Category::Data));
        assert_eq!(kind(1 << 2 | 1 << 5), expected("~DUP/~METADATA", Category::Metadata));
        assert_eq!(kind(1 << 1 | 1 << 9), expected("~RAID1C3/~SYSTEM", Category::System));
        assert_eq!(kind(1 << 2), expected("~SINGLE/~METADATA", Category::Metadata));
        for (logical, name, category) in [
            (Offset::HOLE,  "~UNALLOCATED", Category::Unallocated),
            (Offset::SLACK, "~SLACK",       Category::Slack),
        ] {
            let sample = Sample { offset: Offset { logical, device: 1, physical: 0 }, ..sample(0, vec![]) };
            assert_eq!(leaves(&sample), expected(name, category));
        }
    }

    #[test]
    fn paths_lead_through_subvolumes() {
        let uses = vec![user(5, &["f", "d//g"]), user(257, &["x/y"]), user(256, &[]), user(301, &["z"])];
        let expected = ["d/g", "f", "home/a/b/snapshot/x/y", "home/~NO_PATH", "~TREE_300/nested/z"];
        let expected = expected.map(|path| format!("~SINGLE/~DATA/{path}"));
        assert_eq!(leaves(&sample(DATA, uses.clone())), (expected.to_vec(), Category::Data));

        let (paths, category) = leaves(&Sample { ignores_offset: true, ..sample(DATA, uses) });
        assert_eq!((paths[1].as_str(), category), ("~SINGLE/~DATA/~UNREACHABLE/f", Category::Unreachable));
    }

    #[test]
    fn failures_have_paths_too() {
        let check = |sample: Sample, path: &str, category| {
            assert_eq!(leaves(&sample), (vec![format!("~SINGLE/~DATA/{path}")], category));
        };
        let failed = |failure| Sample { failure: Some(failure), ..sample(DATA, vec![]) };
        check(failed(failure("logical ino", Errno::ENOENT, "")), "~UNUSED", Category::Unused);
        check(failed(failure("logical ino", Errno::ENOTTY, "")), "~ERROR/logical ino/ENOTTY", Category::Error);
        check(failed(Failure::new("Multiple root locations")), "~ERROR/Multiple root locations", Category::Error);

        let used = |subvolume, failure| sample(DATA, vec![Use { subvolume, paths: Err(failure) }]);
        let open = failure("open", Errno::ENOENT, "/mnt/home");
        check(used(256, open), "home/~ERROR/open/ENOENT/mnt/home", Category::Error);
        // This is only unused if nothing at all uses it
        let not_found = failure("logical ino", Errno::ENOENT, "");
        check(used(5, not_found), "~ERROR/logical ino/ENOENT", Category::Error);
        check(used(300, Failure::new("Unresolvable root")), "~TREE_300/~ERROR/Unresolvable root", Category::Orphan);
        check(used(ROOT_TREE, Failure::new("Unresolvable root")), "~ROOT_TREE/~ERROR/Unresolvable root", Category::Error);
    }

    /// A shell command that sends messages.
    fn send(messages: &[Message]) -> String {
        let bytes = messages.iter().flat_map(Message::encode).map(|byte| format!("\\{byte:03o}"));
        format!("printf '{}'", bytes.collect::<String>())
    }

    /// Starts a shell script that sends messages, and then runs the command `then`.
    fn worker(messages: &[Message], then: &str) -> Worker {
        Worker::start(Command::new("sh").args(["-c", &format!("{}; {then}", send(messages))])).unwrap()
    }

    fn sampler(settings: Settings, workers: Vec<Worker>) -> Sampler {
        let mut sampler = Sampler::new(settings);
        sampler.workers = workers;
        sampler
    }

    fn no_limits() -> Settings {
        Settings {
            seeds: vec![],
            max_samples: None,
            max_time: None,
            min_resolution: None,
            is_auto_mounted: false,
            waits_for_workers: false,
        }
    }

    /// Receives until there are `count` samples, or a worker fails.
    fn receive(sampler: &mut Sampler, data: &mut Datasets, count: u64) -> Result<(), String> {
        while data.main.total_samples() < count {
            // Samples that arrived before the limit was gone don't end the waiting
            sampler.wait(data, &[], Some(Instant::now() + Duration::from_millis(1))).unwrap();
            sampler.receive(data, &[])?;
        }
        assert_eq!(data.main.total_samples(), count);
        Ok(())
    }

    #[test]
    fn samples_are_received_up_to_the_limit() {
        let messages = |size, count: usize| {
            let start = [Message::Start { total_size: size }, Message::Subvolume { id: 5, place: None }];
            let samples = (0..count).map(|number| Message::Sample(sample(DATA, vec![user(5, &[&format!("{number}")])])));
            start.into_iter().chain(samples).collect::<Vec<_>>()
        };
        let mut data = new_data();
        let workers = vec![worker(&messages(1 << 20, 6), "exec sleep 600"), worker(&messages(1 << 20, 500), "exec sleep 600")];
        let settings = Settings { max_samples: Some(300), max_time: Some(Duration::from_secs(1000)), ..no_limits() };
        let mut sampler = sampler(settings, workers);
        assert!(!sampler.is_at_limit(&data.main));
        receive(&mut sampler, &mut data, 300).unwrap();
        assert!(sampler.is_at_limit(&data.main));
        sampler.receive(&mut data, &[]).unwrap();
        assert_eq!((data.main.total_samples(), data.main.total_size), (300, 1 << 20));

        sampler.forget_limits();
        assert!(!sampler.is_at_limit(&data.main));
        receive(&mut sampler, &mut data, 506).unwrap();
        assert_eq!(data.live.as_ref().unwrap().disk_map.summarize(1), [Some((Category::Data, 500))]);

        sampler.toggle_pause(&mut data).unwrap();
        assert!(data.live.as_ref().unwrap().is_paused);
        sampler.stop();
        for process in &mut sampler.killed {
            assert_eq!(process.wait().unwrap().signal(), Some(Signal::SIGKILL as i32));
        }
    }

    #[test]
    fn samples_from_before_a_deletion_are_ignored() {
        let file = |name| Message::Sample(sample(DATA, vec![user(5, &[name])]));
        let top = Message::Subvolume { id: 5, place: None };
        let late = |id| Message::Subvolume { id, place: Some(SubvolumePlace { parent: 5, path: b"late".to_vec() }) };
        let start = [Message::Start { total_size: 1 }, top.clone(), file("before")];
        let first = [file("late"), late(300), Message::Forgot, top.clone(), late(301), file("between")];
        let second = [Message::Forgot, top, file("after")];
        let ask = "dd bs=1 count=1 > /dev/null 2>&1";
        let then = format!("{ask}; {}; {ask}; {}; exec sleep 600", send(&first), send(&second));
        let mut sampler = sampler(no_limits(), vec![worker(&start, &then)]);
        let mut data = new_data();
        receive(&mut sampler, &mut data, 1).unwrap();
        // The worker follows the first request only after the second one was made
        sampler.forget_deleted();
        sampler.forget_deleted();
        receive(&mut sampler, &mut data, 2).unwrap();
        let tree = &data.main.tree;
        let leaves = tree.ids().filter(|&node| tree.children(node).next().is_none());
        let names: Vec<_> = leaves.map(|leaf| String::from_utf8_lossy(tree.name(leaf)).into_owned()).collect();
        assert_eq!(names, ["before", "after"]);
        assert_eq!(Vec::from_iter(data.main.subvolumes.keys()), [&5]);
    }

    #[test]
    fn a_failed_worker_is_an_error() {
        let error = |messages: &[Message], then| {
            receive(&mut sampler(no_limits(), vec![worker(messages, then)]), &mut new_data(), 1).unwrap_err()
        };
        assert_eq!(error(&[], "exit 3"), "A sampling process has ended unexpectedly (exit status: 3)");
        let failed = [Message::Failed("open: it is gone".to_string())];
        assert_eq!(error(&failed, ""), "A sampling process failed: open: it is gone");
        let damaged = "printf '\\001\\000\\000\\000\\011'";
        assert_eq!(error(&[], damaged), "A sampling process sent a message that is damaged: the kind 9 is unknown");
    }

    #[test]
    fn time_and_resolution_are_limits_too() {
        let mut data = new_data();
        data.main.total_size = 1000;
        let is_at_limit = |data: &Datasets, settings| Sampler::new(settings).is_at_limit(&data.main);
        let resolution = |bytes| Settings { min_resolution: Some(Resolution::Bytes(bytes)), ..no_limits() };
        assert!(!is_at_limit(&data, resolution(500)));
        for _ in 0..2 {
            add_sample(&mut data, &sample(DATA, vec![]), &[]);
        }
        assert!(is_at_limit(&data, resolution(500)));
        assert!(!is_at_limit(&data, resolution(499)));
        assert!(is_at_limit(&data, Settings { max_time: Some(Duration::ZERO), ..no_limits() }));
        assert!(!is_at_limit(&data, Settings { max_time: Some(Duration::from_secs(1000)), ..no_limits() }));
        assert!(is_at_limit(&new_data(), Settings { max_samples: Some(0), ..no_limits() }));

        // Waiting ends at the limit
        let sampler = Sampler::new(Settings { max_time: Some(Duration::from_millis(20)), ..no_limits() });
        sampler.wait(&data, &[], None).unwrap();
        assert!(sampler.is_at_limit(&data.main));
        // But not if the user has paused the sampling, however long ago the limit was reached
        data.live.as_mut().unwrap().is_paused = true;
        let start = Instant::now();
        sampler.wait(&data, &[], Some(start + Duration::from_millis(20))).unwrap();
        assert!(start.elapsed() >= Duration::from_millis(20));
    }
}
