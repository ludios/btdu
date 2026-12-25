//! Finds out which files the user wants to delete.

use std::collections::{BTreeSet, HashMap};

use super::{contains_files, file_names};
use crate::comparison::{Datasets, Item};
use crate::dataset::{Dataset, Main};
use crate::deletion::Target;

/// The path of an item in the filesystem, or None if it is something special, or the root.
fn deletable_path<'a>(names: &'a [&'a [u8]]) -> Option<&'a [&'a [u8]]> {
    file_names(names).filter(|path| !path.is_empty())
}

fn to_target(path: &[&[u8]]) -> Target {
    Target::new(path.iter().map(|name| name.to_vec()).collect())
}

/// The target if the user wants to delete one item, whether it is marked or not. Returns None if
/// it can't be deleted.
pub fn selected_target(data: &Datasets, item: Item) -> Option<Target> {
    deletable_path(&data.path(item)).map(to_target)
}

/// The targets if the user wants to delete everything that is marked. If something that is marked
/// can't be deleted, returns its name as an error.
///
/// The same file can be in the tree several times, for example below `<SINGLE>` and `<RAID1>`, and
/// can have different marks there. It is deleted only if it is marked somewhere, and isn't an
/// exception from a marked directory anywhere.
pub fn marked_targets(data: &Dataset<Main>) -> Result<Vec<Target>, Vec<u8>> {
    let tree = &data.tree;
    // The directories that have the root of the filesystem, and all paths with a mark of their own
    let mut roots = BTreeSet::new();
    let mut paths = BTreeSet::new();
    for (node, is_marked) in data.marks() {
        let names = tree.path(node);
        let root = names.iter().rposition(|name| contains_files(name));
        let Some(root) = root.filter(|_| deletable_path(&names).is_some()) else {
            if is_marked {
                return Err(tree.name(node).to_vec());
            }
            // It isn't on the disk, so it doesn't have to stay there
            continue;
        };
        roots.insert(names[..=root].to_vec());
        paths.insert(names[root + 1..].to_vec());
    }

    // The mark that decides about a path below one of the roots
    let find_mark = |root: &[&[u8]], path: &[&[u8]]| {
        let mut mark = None;
        let mut node = tree.root();
        for (depth, name) in root.iter().chain(path).enumerate() {
            let Some(child) = tree.find(node, name) else {
                break;
            };
            node = child;
            if depth >= root.len() {
                mark = data.own_mark(node).or(mark);
            }
        }
        mark
    };
    let mut targets: Vec<Target> = Vec::new();
    // The directories around the current path where the decision changes, each with the target if
    // it is to be deleted
    let mut around: Vec<(Vec<&[u8]>, Option<usize>)> = Vec::new();
    // A directory comes right before what it contains
    for path in paths {
        let marks: Vec<_> = roots.iter().filter_map(|root| find_mark(root, &path)).collect();
        let is_deleted = !marks.is_empty() && marks.iter().all(|&is_marked| is_marked);
        while around.last().is_some_and(|(directory, _)| !path.starts_with(directory)) {
            around.pop();
        }
        match around.last().and_then(|&(_, target)| target) {
            None if is_deleted => {
                around.push((path.clone(), Some(targets.len())));
                targets.push(to_target(&path));
            }
            Some(target) if !is_deleted => {
                targets[target].exceptions.push(path.iter().map(|name| name.to_vec()).collect());
                around.push((path, None));
            }
            _ => {}
        }
    }
    Ok(targets)
}

/// How many samples are of data that no file in `data` uses any more once the targets are deleted.
pub fn count_freed(data: &Dataset<Main>, targets: &[Target]) -> u64 {
    // The deepest of these around a path decides about it
    let mut decisions = HashMap::new();
    for target in targets {
        decisions.extend(target.exceptions.iter().map(|path| (path.iter().map(Vec::as_slice).collect::<Vec<_>>(), false)));
        decisions.insert(target.path.iter().map(Vec::as_slice).collect(), true);
    }
    data.count_exclusive(|path| (1..=path.len()).rev().find_map(|length| decisions.get(&path[..length])) == Some(&true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::tests::sample;
    use crate::deletion::tests::target;

    fn names(path: &str) -> impl Iterator<Item = &[u8]> {
        path.split('/').map(str::as_bytes)
    }

    fn print(path: &[Vec<u8>]) -> String {
        String::from_utf8(path.join(&b'/')).unwrap()
    }

    /// Marks items in this order, and returns the targets: `path (exception exception)`.
    fn targets(marks: &[(&str, bool)]) -> Result<Vec<String>, String> {
        const FILES: [&str; 6] = ["a/b/c/d", "a/b/e", "a/f", "a b/g", "\0NO_PATH", "a/\0NO_PATH"];
        let mut data = Dataset::new();
        for root in ["\0SINGLE/\0DATA", "\0RAID1/\0DATA", "\0SINGLE/\0DATA/\0UNREACHABLE"] {
            for (number, file) in FILES.iter().enumerate() {
                sample(&mut data, root, &[file], number as u64, &[]);
            }
        }
        for (path, is_marked) in marks {
            let node = names(path).try_fold(data.tree.root(), |node, name| data.tree.find(node, name)).unwrap();
            data.set_mark(node, *is_marked);
        }
        let print = |target: &Target| {
            let mut text = print(&target.path);
            if !target.exceptions.is_empty() {
                text += &format!(" ({})", target.exceptions.iter().map(|path| print(path)).collect::<Vec<_>>().join(" "));
            }
            text
        };
        marked_targets(&data)
            .map(|targets| targets.iter().map(print).collect())
            .map_err(|name| String::from_utf8(name).unwrap())
    }

    #[test]
    fn marks_become_targets_with_exceptions() {
        assert_eq!(targets(&[]).unwrap(), [""; 0]);
        let a = "\0SINGLE/\0DATA/a";
        assert_eq!(targets(&[(a, true)]).unwrap(), ["a"]);
        assert_eq!(targets(&[("\0SINGLE/\0DATA/a b", true), (a, true)]).unwrap(), ["a", "a b"]);
        let b = &format!("{a}/b")[..];
        let d = &format!("{a}/b/c/d")[..];
        let f = &format!("{a}/f")[..];
        assert_eq!(targets(&[(a, true), (b, false), (f, false)]).unwrap(), ["a (a/b a/f)"]);
        // Marked again inside of an exception
        assert_eq!(targets(&[(a, true), (b, false), (d, true)]).unwrap(), ["a (a/b)", "a/b/c/d"]);
    }

    #[test]
    fn a_file_with_several_places_is_deleted_only_if_all_marks_agree() {
        let a = |root| format!("{root}/a");
        let [single, raid, unreachable] =
            [a("\0SINGLE/\0DATA"), a("\0RAID1/\0DATA"), a("\0SINGLE/\0DATA/\0UNREACHABLE")];
        let [single_b, raid_b, raid_c] = [format!("{single}/b"), format!("{raid}/b"), format!("{raid}/b/c")];
        assert_eq!(targets(&[(&single, true), (&raid, true), (&unreachable, true)]).unwrap(), ["a"]);
        // Not marked is not the same as an exception
        assert_eq!(targets(&[(&single, true), (&raid_b, true)]).unwrap(), ["a"]);
        assert_eq!(targets(&[(&single, true), (&raid, true), (&raid_b, false)]).unwrap(), ["a (a/b)"]);
        assert_eq!(targets(&[(&single_b, true), (&raid, true), (&raid_b, false)]).unwrap(), ["a (a/b)"]);
        // An exception also protects what is in it
        assert_eq!(targets(&[(&single, true), (&single_b, false), (&raid_c, true)]).unwrap(), ["a (a/b)"]);
    }

    #[test]
    fn data_is_freed_if_everything_that_uses_it_is_deleted() {
        let mut data = Dataset::new();
        for (number, (root, paths)) in [
            ("\0SINGLE/\0DATA", &["a/x"][..]),
            ("\0RAID1/\0DATA",  &["a/x", "b"]),
            ("\0DUP/\0DATA",    &["a/x", "a/y"]),
            ("\0SINGLE/\0DATA", &["a/b/x"]),
            ("\0SINGLE/\0DATA", &["a/b/c/x"]),
            ("\0SINGLE",        &["\0UNUSED"]),
        ].into_iter().enumerate() {
            sample(&mut data, root, paths, number as u64, &[]);
        }
        assert_eq!(count_freed(&data, &[target("a", &[])]), 4);
        assert_eq!(count_freed(&data, &[target("a", &["a/b"])]), 2);
        assert_eq!(count_freed(&data, &[target("a", &["a/b"]), target("a/b/c", &[])]), 3);
        assert_eq!(count_freed(&data, &[target("b", &[])]), 0);
        assert_eq!(count_freed(&data, &[target("b", &[]), target("a/x", &[])]), 2);
    }

    #[test]
    fn special_items_are_not_deleted() {
        assert_eq!(targets(&[("\0SINGLE", true)]), Err("\0SINGLE".to_string()));
        assert_eq!(targets(&[("\0SINGLE/\0DATA", true)]), Err("\0DATA".to_string()));
        assert_eq!(targets(&[("\0SINGLE/\0DATA", true), ("\0SINGLE/\0DATA/a", false)]), Err("\0DATA".to_string()));
        let no_path = "\0SINGLE/\0DATA/\0NO_PATH";
        assert_eq!(targets(&[("\0SINGLE/\0DATA/a", true), (no_path, true)]), Err("\0NO_PATH".to_string()));
        // As an exception, it doesn't matter
        let special = "\0SINGLE/\0DATA/a/\0NO_PATH";
        assert_eq!(targets(&[("\0SINGLE/\0DATA/a", true), (special, false)]).unwrap(), ["a"]);
    }
}
