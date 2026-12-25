use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::atomic::AtomicU32;
use std::time::Duration;

use super::*;
use crate::btrfs::{create_subvolume, is_btrfs, subvolume_id};
use crate::random::Random;

/// A directory with files for a test, which is deleted afterwards.
pub struct Files(pub PathBuf);

impl Files {
    /// Makes files at these paths. A path that ends with a slash makes a directory.
    pub fn new(paths: &[&str]) -> Files {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("btdu-deletion-test-{}-{number}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let files = Files(root);
        for path in paths {
            let full = files.0.join(path);
            if path.ends_with('/') {
                fs::create_dir_all(full).unwrap();
            } else {
                fs::create_dir_all(full.parent().unwrap()).unwrap();
                fs::write(full, path).unwrap();
            }
        }
        files
    }

    /// Lists all paths, but doesn't follow symbolic links.
    pub fn list(&self) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let mut rest = vec![self.0.clone()];
        while let Some(directory) = rest.pop() {
            for entry in fs::read_dir(directory).unwrap() {
                let entry = entry.unwrap();
                found.insert(entry.path().strip_prefix(&self.0).unwrap().to_str().unwrap().to_string());
                if entry.file_type().unwrap().is_dir() {
                    rest.push(entry.path());
                }
            }
        }
        found
    }

    pub fn plan(&self, targets: Vec<Target>) -> Result<Plan, String> {
        Plan::new(File::open(&self.0).unwrap(), targets)
    }

    /// Deletes targets, and gives these answers to the questions about subvolumes. Returns the
    /// questions, and the error. Checks that btdu knows what is gone.
    fn delete(&self, targets: Vec<Target>, answers: &[bool]) -> (Vec<String>, Option<(String, String)>) {
        self.run(self.plan(targets).unwrap(), answers)
    }

    fn run(&self, plan: Plan, answers: &[bool]) -> (Vec<String>, Option<(String, String)>) {
        let before = self.list();
        let mut questions = Vec::new();
        let outcome = wait(plan.start().unwrap(), |question| {
            questions.push(question.to_string());
            answers[questions.len() - 1]
        });
        let after = self.list();
        for path in before {
            let names: Vec<_> = path.split('/').map(str::as_bytes).collect();
            assert_eq!(outcome.deleted.contains(&names), !after.contains(&path), "{path}");
        }
        (questions, outcome.error.map(|(path, message)| (text(&path), message)))
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn file_path(path: &str) -> FilePath {
    path.split('/').map(|name| name.as_bytes().to_vec()).collect()
}

/// The paths of the exceptions are from the root too.
pub fn target(path: &str, exceptions: &[&str]) -> Target {
    Target { exceptions: exceptions.iter().map(|path| file_path(path)).collect(), ..Target::new(file_path(path)) }
}

/// Waits until a deletion has ended, and returns what came of it. `answer` gets each question.
fn wait(mut deletion: Deletion, mut answer: impl FnMut(&str) -> bool) -> Outcome {
    loop {
        if let Some(outcome) = deletion.outcome() {
            return outcome;
        }
        deletion.look();
        if deletion.is_asking() {
            let question = deletion.seen().clone();
            deletion.answer(answer(&text(&question.path)));
            assert!(!deletion.is_asking(), "the user hasn't seen the next question yet");
            deletion.look();
            assert!(!deletion.is_asking() || deletion.seen() != &question, "this one is already answered");
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn text(path: &[u8]) -> String {
    String::from_utf8(path.to_vec()).unwrap()
}

const NOTHING: (Vec<String>, Option<(String, String)>) = (Vec::new(), None);

#[test]
fn files_and_directories_are_deleted() {
    let files = Files::new(&["a/b/c", "a/b/empty/", "a/d", "e", "f/g", "f/h"]);
    let plan = files.plan(vec![target("a/b", &[]), target("e", &[]), target("f/g", &[])]).unwrap();
    assert_eq!(plan.targets.iter().map(|target| target.is_directory).collect::<Vec<_>>(), [true, false, false]);
    // Until the user agrees, nothing happens
    drop(plan);
    assert_eq!(files.list().len(), 9);
    assert_eq!(files.delete(vec![target("a/b", &[]), target("e", &[]), target("f/g", &[])], &[]), NOTHING);
    assert_eq!(Vec::from_iter(files.list()), ["a", "a/d", "f", "f/h"]);
}

#[test]
fn exceptions_and_what_contains_them_stay() {
    let files = Files::new(&["a/b/c/d", "a/b/c/e", "a/b/f", "a/g", "a/h/i"]);
    // An exception can be gone already
    let targets = vec![target("a", &["a/b/c", "a/h/gone"]), target("a/b/c/e", &[])];
    assert_eq!(files.delete(targets, &[]), NOTHING);
    assert_eq!(Vec::from_iter(files.list()), ["a", "a/b", "a/b/c", "a/b/c/d", "a/h"]);
}

#[test]
fn symbolic_links_are_not_followed() {
    let files = Files::new(&["outside/x", "a/b/x"]);
    symlink("../outside", files.0.join("a/link")).unwrap();
    symlink("outside", files.0.join("link")).unwrap();
    let error = |path| files.plan(vec![target(path, &[])]).map(drop).unwrap_err();
    assert_eq!(error("link/x"), "/link/x: a directory on the way there is now a symbolic link");
    // An import can't have such a name, but nothing above the root can be reached in any case
    let above = format!("a/../../{}/outside/x", files.0.file_name().unwrap().to_str().unwrap());
    assert!(files.0.join(&above).exists() && files.plan(vec![target(&above, &[])]).is_err());

    // One that replaces a directory after the user agreed
    let plan = files.plan(vec![target("a/b/x", &[])]).unwrap();
    fs::rename(files.0.join("a/b"), files.0.join("a/c")).unwrap();
    symlink("../outside", files.0.join("a/b")).unwrap();
    let message = "a directory on the way there is now a symbolic link";
    assert_eq!(files.run(plan, &[]), (Vec::new(), Some(("/a/b/x".to_string(), message.to_string()))));

    assert_eq!(files.delete(vec![target("a", &[]), target("link", &[])], &[]), NOTHING);
    assert_eq!(Vec::from_iter(files.list()), ["outside", "outside/x"]);
}

#[test]
fn files_can_change_after_the_user_agreed() {
    let files = Files::new(&["a", "b", "c", "d/e", "f/g/h"]);
    assert_eq!(files.plan(vec![target("a", &[]), target("x/y", &[])]).map(drop), Err("/x/y: No such file or directory".to_string()));

    let targets = ["a", "f/g/h", "b", "c", "d"].map(|path| target(path, &[]));
    let plan = files.plan(targets.into()).unwrap();
    fs::remove_file(files.0.join("a")).unwrap();
    fs::remove_dir_all(files.0.join("f")).unwrap();
    fs::remove_file(files.0.join("c")).unwrap();
    fs::create_dir(files.0.join("c")).unwrap();
    let outcome = wait(plan.start().unwrap(), |_| panic!("there are no subvolumes"));
    let message = "This was a file, and now it is a directory";
    assert_eq!(outcome.error, Some((b"/c".to_vec(), message.to_string())));
    assert_eq!([b"a", b"b", b"c", b"d"].map(|name| outcome.deleted.contains(&[name])), [true, true, false, false]);
    assert!(outcome.deleted.contains(&[b"f", b"g", b"h"]));
    assert_eq!(Vec::from_iter(files.list()), ["c", "d", "d/e"]);
}

#[test]
fn random_targets_are_deleted_without_their_exceptions() {
    let names = ["a", "b", "c"];
    let mut random = Random::new(1);
    for _ in 0..200 {
        let mut pick = |count: usize| random.below(count as u64) as usize;
        let mut path = |depth: usize| {
            let depth = 1 + pick(depth);
            (0..depth).map(|_| names[pick(names.len())]).collect::<Vec<_>>().join("/")
        };
        let directories: Vec<_> = (0..8).map(|_| path(4) + "/").collect();
        let files = Files::new(&directories.iter().map(String::as_str).collect::<Vec<_>>());
        for _ in 0..5 {
            let path = files.0.join(path(4)).join("file");
            if path.parent().unwrap().exists() {
                fs::write(path, "").unwrap();
            }
        }
        let before = files.list();
        let is_in = |path: &str, directory: &str| path.strip_prefix(directory).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        let deleted = path(2);
        if !before.contains(&deleted) {
            continue;
        }
        let exceptions: Vec<_> = (0..3).map(|_| path(4)).filter(|path| *path != deleted && is_in(path, &deleted)).collect();
        let target = target(&deleted, &exceptions.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(files.delete(vec![target], &[]), NOTHING);

        let stays = |path: &String| {
            !is_in(path, &deleted) || exceptions.iter().any(|exception| is_in(path, exception) || is_in(exception, path))
        };
        let expected: BTreeSet<_> = before.into_iter().filter(stays).collect();
        assert_eq!(files.list(), expected, "without {deleted}, except {exceptions:?}");
    }
}

/// Any user can make subvolumes, but only root can delete them all at once. The test in the VM does
/// that.
#[test]
fn the_user_must_agree_to_delete_a_subvolume() {
    let files = Files::new(&["a/b"]);
    let directory = File::open(files.0.join("a")).unwrap();
    if !is_btrfs(&directory).unwrap() {
        return;
    }
    create_subvolume(&directory, c"subvolume").unwrap();
    fs::write(files.0.join("a/subvolume/c"), "").unwrap();
    fs::write(files.0.join("a/subvolume/d"), "").unwrap();
    let subvolume = File::open(files.0.join("a/subvolume")).unwrap();
    assert!(subvolume_id(&subvolume).unwrap().is_some());

    let question = "/a/subvolume".to_string();
    let stopped = Some((question.clone(), STOPPED.to_string()));
    assert_eq!(files.delete(vec![target("a", &[])], &[false]), (vec![question.clone()], stopped));
    // This also answers a question that the user didn't see
    let deletion = files.plan(vec![target("a/subvolume", &[])]).unwrap().start().unwrap();
    while deletion.shared.status.lock().unwrap().step != Step::Question {
        thread::sleep(Duration::from_millis(1));
    }
    deletion.stop();
    assert!(deletion.is_stopping() && !deletion.is_asking());
    let outcome = wait(deletion, |_| panic!("it stopped"));
    assert_eq!(outcome.error, Some((b"/a/subvolume".to_vec(), STOPPED.to_string())));
    assert!(files.list().contains("a/subvolume/c"));

    // With an exception, the subvolume stays
    assert_eq!(files.delete(vec![target("a", &["a/subvolume/c"])], &[]), NOTHING);
    assert_eq!(Vec::from_iter(files.list()), ["a", "a/subvolume", "a/subvolume/c"]);

    // After a yes, the kernel decides
    let (questions, error) = files.delete(vec![target("a/subvolume", &[])], &[true]);
    assert_eq!(questions, [question]);
    if let Some((path, message)) = error {
        assert_eq!((path.as_str(), message.as_str()), ("/a/subvolume", "Operation not permitted"));
        fs::remove_file(files.0.join("a/subvolume/c")).unwrap();
    }
}
