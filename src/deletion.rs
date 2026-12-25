//! Deletes files from the filesystem.
//!
//! Only what the user agreed to may go. So this finds everything from one file descriptor of the
//! top-level subvolume, and enters neither symbolic links nor other filesystems on the way.

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, OpenHow, ResolveFlag, openat2};
use nix::sys::stat::{Mode, SFlag, fstat, fstatat};
use nix::unistd::{UnlinkatFlags, unlinkat};

use crate::btrfs::{ROOT_DIRECTORY, delete_subvolume, is_btrfs};
use crate::path_set::PathSet;

#[cfg(test)]
pub mod tests;

/// The names that lead to a file from the root of the filesystem.
pub type FilePath = Vec<Vec<u8>>;

/// A file, or a directory with everything in it, that the user wants to delete.
#[derive(Debug, PartialEq)]
pub struct Target {
    /// This isn't the root.
    pub path: FilePath,
    /// Paths below it that have to stay.
    pub exceptions: Vec<FilePath>,
    /// Whether it was a directory when btdu asked the user.
    pub is_directory: bool,
}

impl Target {
    pub fn new(path: FilePath) -> Target {
        Target { path, exceptions: Vec::new(), is_directory: false }
    }
}

/// Prints a path as an absolute one, as if the filesystem were mounted at `/`.
pub fn print_path(path: &[Vec<u8>]) -> Vec<u8> {
    path.iter().flat_map(|name| [b"/", &name[..]]).flatten().copied().collect()
}

fn explain(error: Errno) -> String {
    match error {
        Errno::EXDEV  => "another filesystem is mounted there".to_string(),
        Errno::ELOOP  => "a directory on the way there is now a symbolic link".to_string(),
        Errno::ENOSYS => "deleting needs Linux 5.6 or newer".to_string(),
        error         => error.desc().to_string(),
    }
}

/// Opens a directory at a relative path, unless there is a symbolic link or another filesystem on
/// the way. Subvolumes of the same filesystem are fine.
fn open_directory(from: &File, path: &[u8]) -> nix::Result<File> {
    let resolve = ResolveFlag::RESOLVE_BENEATH | ResolveFlag::RESOLVE_NO_SYMLINKS | ResolveFlag::RESOLVE_NO_XDEV;
    let how = OpenHow::new().flags(OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC).resolve(resolve);
    Ok(File::from(openat2(from, path, how)?))
}

/// Opens the directory that contains a file, and returns it with the name of the file in it.
fn open_parent(root: &File, path: &[Vec<u8>]) -> nix::Result<(File, CString)> {
    let (name, directory) = path.split_last().expect("this isn't the root");
    let name = CString::new(name.as_slice()).map_err(|_| Errno::EINVAL)?;
    let directory = if directory.is_empty() { b".".to_vec() } else { directory.join(&b'/') };
    Ok((open_directory(root, &directory)?, name))
}

fn is_directory(parent: &File, name: &CStr) -> nix::Result<bool> {
    let mode = fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW)?.st_mode;
    Ok(SFlag::from_bits_truncate(mode) & SFlag::S_IFMT == SFlag::S_IFDIR)
}

/// Lists the names of what a directory contains.
fn list(directory: &File) -> nix::Result<Vec<CString>> {
    let mut names = Vec::new();
    for entry in Dir::openat(directory, ".", OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC, Mode::empty())?.iter() {
        let name = entry?.file_name().to_owned();
        if !matches!(name.to_bytes(), b"." | b"..") {
            names.push(name);
        }
    }
    Ok(names)
}

/// What btdu deletes if the user agrees.
pub struct Plan {
    /// The top-level subvolume.
    root: File,
    pub targets: Vec<Target>,
}

impl Plan {
    /// Looks which of the targets are directories. Fails with a message for the user if one of them
    /// isn't there. `root` is the top-level subvolume.
    pub fn new(root: File, mut targets: Vec<Target>) -> Result<Plan, String> {
        for target in &mut targets {
            target.is_directory = open_parent(&root, &target.path)
                .and_then(|(parent, name)| is_directory(&parent, &name))
                .map_err(|error| format!("{}: {}", String::from_utf8_lossy(&print_path(&target.path)), explain(error)))?;
        }
        Ok(Plan { root, targets })
    }

    /// Starts to delete the targets.
    pub fn start(self) -> io::Result<Deletion> {
        let status = Status { path: print_path(&self.targets[0].path), step: Step::Files };
        let shared = Arc::new(Shared { status: Mutex::new(status.clone()), is_stopping: AtomicBool::new(false) });
        let (answers, receiver) = channel();
        let mut deleter = Deleter { shared: shared.clone(), answers: receiver, path: Vec::new() };
        // Each directory in a path needs some of the stack
        let thread = thread::Builder::new().stack_size(100 << 20).spawn(move || {
            let mut deleted = PathSet::default();
            let result = self.targets.iter().try_for_each(|target| deleter.delete_target(&self.root, target, &mut deleted));
            Outcome { deleted, error: result.err().map(|message| (deleter.path, message)) }
        })?;
        Ok(Deletion { thread: Some(thread), shared, answers, seen: status })
    }
}

/// What is happening now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// Files are being deleted.
    Files,
    /// The user must say whether to delete a subvolume.
    Question,
    /// A subvolume is being deleted, all at once.
    Subvolume,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    /// Where, as [`print_path`] prints it.
    pub path: Vec<u8>,
    pub step: Step,
}

struct Shared {
    status: Mutex<Status>,
    is_stopping: AtomicBool,
}

/// What came of it.
pub struct Outcome {
    /// What is gone.
    pub deleted: PathSet,
    /// Why the rest wasn't deleted: a path, as in [`Status`], and what is the matter with it.
    pub error: Option<(Vec<u8>, String)>,
}

/// What the thread that deletes knows.
struct Deleter {
    shared: Arc<Shared>,
    /// Whether to delete the subvolume that the last [`Step::Question`] was about.
    answers: Receiver<bool>,
    /// What it is about to delete. After an error, this is where that happened.
    path: Vec<u8>,
}

/// Deletes what isn't a directory, and adds it to `deleted`.
fn delete_file(parent: &File, name: &CStr, deleted: &mut PathSet) -> Result<(), String> {
    match unlinkat(parent, name, UnlinkatFlags::NoRemoveDir) {
        // Something else can delete it in the meantime
        Ok(()) | Err(Errno::ENOENT) => deleted.insert_all(),
        Err(Errno::EISDIR)          => return Err("This was a file, and now it is a directory".to_string()),
        Err(error)                  => return Err(explain(error)),
    }
    Ok(())
}

/// The message if the user stopped the deletion.
const STOPPED: &str = "Stopped by the user";

impl Deleter {
    fn set_step(&self, step: Step) {
        *self.shared.status.lock().unwrap() = Status { path: self.path.clone(), step };
    }

    /// Asks whether to delete the subvolume at the current path. Returns an error if not.
    fn ask(&self) -> Result<(), String> {
        self.set_step(Step::Question);
        // An error means that nobody is there any more to answer
        if self.answers.recv() != Ok(true) {
            return Err(STOPPED.to_string());
        }
        Ok(())
    }

    /// Deletes a file, or a directory with what it contains.
    ///
    /// `exceptions` is what has to stay in it, if there is anything; then the directory stays too.
    /// Adds to `deleted` what is gone, even if it returns an error.
    fn delete(
        &mut self,
        parent: &File,
        name: &CStr,
        exceptions: Option<&PathSet>,
        deleted: &mut PathSet,
    ) -> Result<(), String> {
        if !matches!(is_directory(parent, name), Ok(true)) {
            return delete_file(parent, name, deleted);
        }
        let directory = open_directory(parent, name.to_bytes()).map_err(explain)?;
        let status = fstat(&directory).map_err(explain)?;
        // Other filesystems, which only tests use, can have any file with that number
        let is_subvolume = status.st_ino == ROOT_DIRECTORY && is_btrfs(&directory).map_err(explain)?;
        if is_subvolume && exceptions.is_none() {
            self.ask()?;
            // Each subvolume has a device number, which isn't used again while the directory is open
            let now = fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW).map_err(explain)?;
            if (now.st_dev, now.st_ino) != (status.st_dev, status.st_ino) {
                return Err("Something else is there now than when btdu asked".to_string());
            }
            delete_subvolume(parent, name).map_err(|error| match error {
                Errno::ENOTEMPTY => "It contains other subvolumes, which must be deleted first".to_string(),
                error            => explain(error),
            })?;
        } else {
            self.delete_contents(&directory, exceptions, deleted)?;
            if exceptions.is_some() {
                return Ok(());
            }
            unlinkat(parent, name, UnlinkatFlags::RemoveDir).map_err(explain)?;
        }
        deleted.insert_all();
        Ok(())
    }

    /// Deletes what a directory contains. The arguments are as for [`Self::delete`].
    fn delete_contents(
        &mut self,
        directory: &File,
        exceptions: Option<&PathSet>,
        deleted: &mut PathSet,
    ) -> Result<(), String> {
        let length = self.path.len();
        for name in list(directory).map_err(explain)? {
            let bytes = name.to_bytes();
            let exceptions = exceptions.and_then(|exceptions| exceptions.part(bytes));
            if exceptions.is_some_and(PathSet::is_all) {
                continue;
            }
            self.path.push(b'/');
            self.path.extend_from_slice(bytes);
            if self.shared.is_stopping.load(Ordering::Relaxed) {
                return Err(STOPPED.to_string());
            }
            self.set_step(Step::Files);
            self.delete(directory, &name, exceptions, deleted.part_mut(bytes))?;
            self.path.truncate(length);
        }
        Ok(())
    }

    /// Deletes a target. `deleted` is about the whole filesystem.
    fn delete_target(&mut self, root: &File, target: &Target, deleted: &mut PathSet) -> Result<(), String> {
        self.path = print_path(&target.path);
        self.set_step(Step::Files);
        if self.shared.is_stopping.load(Ordering::Relaxed) {
            return Err(STOPPED.to_string());
        }
        let mut part = deleted;
        for name in &target.path {
            if part.is_all() {
                // Something else has deleted a directory around it, and made a new one
                return Ok(());
            }
            part = part.part_mut(name);
        }
        let (parent, name) = match open_parent(root, &target.path) {
            // Something else deleted the directory around it in the meantime
            Err(Errno::ENOENT) => {
                part.insert_all();
                return Ok(());
            }
            result => result.map_err(explain)?,
        };
        if !target.is_directory {
            // The user didn't agree to lose more than a file
            return delete_file(&parent, &name, part);
        }
        let mut exceptions = PathSet::default();
        for path in &target.exceptions {
            exceptions.insert(path[target.path.len()..].iter().map(Vec::as_slice));
        }
        self.delete(&parent, &name, (!target.exceptions.is_empty()).then_some(&exceptions), part)
    }
}

/// A thread that deletes files. Dropping this stops it after the current file.
pub struct Deletion {
    /// None once [`Self::outcome`] has returned what came of it.
    thread: Option<JoinHandle<Outcome>>,
    shared: Arc<Shared>,
    answers: Sender<bool>,
    /// What the user sees.
    seen: Status,
}

impl Deletion {
    /// Finds out what is happening now. Call this right before showing it to the user.
    pub fn look(&mut self) {
        self.seen = self.shared.status.lock().unwrap().clone();
    }

    /// What [`Self::look`] found, and so what the user sees.
    pub fn seen(&self) -> &Status {
        &self.seen
    }

    /// Whether the user sees a question, and hasn't stopped the deletion.
    pub fn is_asking(&self) -> bool {
        self.seen.step == Step::Question && !self.is_stopping()
    }

    /// Says whether to delete the subvolume that the question is about. If not, everything stops.
    pub fn answer(&mut self, is_yes: bool) {
        assert!(self.is_asking(), "there isn't a question");
        // The next answer must be about another question, which the user has seen. So this can't wait
        // until the thread goes on
        self.seen.step = Step::Subvolume;
        self.shared.status.lock().unwrap().step = Step::Subvolume;
        self.send(is_yes);
    }

    /// Stops after the current file.
    pub fn stop(&self) {
        self.shared.is_stopping.store(true, Ordering::Relaxed);
        // There may be a question that the user hasn't seen
        self.send(false);
    }

    fn send(&self, is_yes: bool) {
        // This only fails if the thread has ended
        let _ = self.answers.send(is_yes);
    }

    pub fn is_stopping(&self) -> bool {
        self.shared.is_stopping.load(Ordering::Relaxed)
    }

    /// Returns what came of it, once, when the thread has ended.
    pub fn outcome(&mut self) -> Option<Outcome> {
        let thread = self.thread.take_if(|thread| thread.is_finished())?;
        Some(thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
    }
}

impl Drop for Deletion {
    fn drop(&mut self) {
        self.stop();
    }
}
