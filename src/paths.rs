//! Paths in the filesystem, which can lead through several subvolumes.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

use crate::arena::{Arena, Id};
use crate::names::{NameTree, NodeId, is_special, print_name};
use crate::rules::{PathRule, RuleKind};

pub type SubPathId<D> = NodeId<D, ()>;

/// A path in two parts, because snapshots contain the same paths in different places.
///
/// Two of these can be different although they consist of the same names. So this can't be ordered:
/// use [`Paths::compare`] for the order of the names, and [`GlobalPath::key`] for any order.
pub struct GlobalPath<D> {
    /// The path of the subvolume, or None for the top-level one.
    pub parent:   Option<Id<D, GlobalPath<D>>>,
    /// The path inside the subvolume.
    pub sub_path: SubPathId<D>,
}

impl<D> GlobalPath<D> {
    /// Something to sort by, so that equal paths come next to each other.
    pub fn key(self) -> (Option<Id<D, GlobalPath<D>>>, SubPathId<D>) {
        (self.parent, self.sub_path)
    }
}

// Deriving these would require them of D too
impl<D> Clone for GlobalPath<D> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<D> Copy for GlobalPath<D> {}

impl<D> PartialEq for GlobalPath<D> {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl<D> Eq for GlobalPath<D> {}

impl<D> Hash for GlobalPath<D> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

/// The names of files and subvolumes in one dataset.
pub struct Paths<D> {
    /// The paths inside of subvolumes.
    pub sub_paths:  NameTree<D, ()>,
    /// The paths of the subvolumes.
    pub subvolumes: Arena<D, GlobalPath<D>>,
}

impl<D> Paths<D> {
    pub fn new() -> Paths<D> {
        Paths { sub_paths: NameTree::new(()), subvolumes: Arena::new() }
    }

    /// The parts of the path, from the top-level subvolume inwards.
    fn parts(&self, path: GlobalPath<D>) -> Vec<SubPathId<D>> {
        let mut parts = vec![path.sub_path];
        let mut parent = path.parent;
        while let Some(subvolume) = parent {
            parts.push(self.subvolumes[subvolume].sub_path);
            parent = self.subvolumes[subvolume].parent;
        }
        parts.reverse();
        parts
    }

    /// The names that lead from the root of the filesystem to the path.
    pub fn names(&self, path: GlobalPath<D>) -> Vec<&[u8]> {
        self.parts(path).into_iter().flat_map(|part| self.sub_paths.path(part)).collect()
    }

    /// The path as the interface shows it.
    pub fn print(&self, path: GlobalPath<D>) -> Vec<u8> {
        let mut out = Vec::new();
        for name in self.names(path) {
            out.push(b'/');
            print_name(name, &mut out);
        }
        out
    }

    fn printed_length(&self, path: GlobalPath<D>) -> usize {
        self.parts(path).into_iter().map(|part| self.sub_paths.printed_length(part)).sum()
    }

    /// Compares two paths part by part, and each part name by name.
    pub fn compare(&self, a: GlobalPath<D>, b: GlobalPath<D>) -> Ordering {
        let a = self.parts(a);
        let b = self.parts(b);
        a.iter()
            .zip(&b)
            .map(|(&a, &b)| self.sub_paths.compare(a, b))
            .find(|&order| order != Ordering::Equal)
            .unwrap_or(a.len().cmp(&b.len()))
    }

    /// Chooses which of `paths`, which all use the same data, the interface counts it for.
    ///
    /// Returns its position in `paths`, which can't be empty.
    pub fn choose_representative(&self, paths: &[GlobalPath<D>], rules: &[PathRule]) -> usize {
        assert!(!paths.is_empty(), "there is nothing to choose from");
        if paths.len() == 1 {
            return 0;
        }

        /// Drops the paths that aren't `wanted`, unless that would drop all.
        fn prefer<'a>(candidates: &mut Vec<(usize, Vec<&'a [u8]>)>, wanted: impl Fn(&[&'a [u8]]) -> bool) {
            if candidates.iter().any(|(_, names)| wanted(names)) {
                candidates.retain(|(_, names)| wanted(names));
            }
        }
        let mut candidates: Vec<_> = paths.iter().map(|&path| self.names(path)).enumerate().collect();
        for rule in rules {
            prefer(&mut candidates, |names| {
                let files: Vec<_> = names.iter().copied().filter(|name| !is_special(name)).collect();
                rule.matches(&files) == (rule.kind == RuleKind::Prefer)
            });
        }
        // The path of a deleted subvolume is unknown
        prefer(&mut candidates, |names| !names.iter().any(|name| name.starts_with(b"\0TREE_")));

        let positions = candidates.into_iter().map(|(position, _)| position);
        positions
            .min_by(|&a, &b| {
                let a = paths[a];
                let b = paths[b];
                self.printed_length(a).cmp(&self.printed_length(b)).then_with(|| self.compare(a, b))
            })
            .expect("the last candidate is never dropped")
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;

    use super::*;

    /// Adds a path whose parts are separated by `:`.
    fn add(paths: &mut Paths<()>, text: &str) -> GlobalPath<()> {
        let mut parent = None;
        let mut path = None;
        for part in text.split(':') {
            if let Some(path) = path {
                parent = Some(paths.subvolumes.push(path));
            }
            let names = part.split('/').filter(|name| !name.is_empty()).map(str::as_bytes);
            let sub_path = paths.sub_paths.find_or_add_path(paths.sub_paths.root(), names);
            path = Some(GlobalPath { parent, sub_path });
        }
        path.unwrap()
    }

    #[test]
    fn paths_are_compared_part_by_part() {
        let mut paths = Paths::new();
        let sorted = ["", "a", "a:", "a:b", "a:b/c", "a/b", "a/b:", "a/b:c", "a-b"];
        let ids = sorted.map(|text| add(&mut paths, text));
        for (i, &a) in ids.iter().enumerate() {
            for (j, &b) in ids.iter().enumerate() {
                assert_eq!(paths.compare(a, b), i.cmp(&j), "{} and {}", sorted[i], sorted[j]);
            }
        }
        assert_eq!(paths.print(ids[7]), b"/a/b/c");
        assert_eq!(paths.print(ids[0]), b"");
    }

    /// Checks that the first of `texts` is chosen, whatever the order.
    fn check(rules: &[(RuleKind, &str)], texts: &[&str]) {
        let rules: Vec<_> = rules
            .iter()
            .map(|(kind, pattern)| PathRule::parse(*kind, OsStr::new(pattern), Path::new("/")).unwrap())
            .collect();
        let mut paths = Paths::new();
        let mut candidates: Vec<_> = texts.iter().map(|text| add(&mut paths, text)).collect();
        let expected = candidates[0];
        for _ in 0..candidates.len() {
            let chosen = candidates[paths.choose_representative(&candidates, &rules)];
            assert!(chosen == expected, "{texts:?}");
            candidates.rotate_left(1);
        }
    }

    #[test]
    fn the_shortest_path_represents_a_group_and_rules_come_first() {
        use RuleKind::*;
        check(&[], &["b/b", "a/b/c"]);
        check(&[], &["a/b", "a/c", "b/a"]);
        check(&[], &["abcdefgh", "\0TREE_5"]);
        check(&[], &["\0TREE_5", "\0TREE_10"]);
        check(&[], &["abcdefgh", "\0NO_PATH"]);
        check(&[], &["abcdefghi", "\0NO_PATHS"]);
        check(&[(Prefer, "/long")], &["long/a", "b"]);
        check(&[(Ignore, "/b")], &["long/a", "b"]);
        check(&[(Ignore, "/**")], &["b", "long/a"]);
        check(&[(Prefer, "/c"), (Ignore, "/b"), (Prefer, "/b")], &["long/a", "b", "b/c"]);
        check(&[(Prefer, "/a/b")], &["a:\0TREE_7:b/c", "a"]);
    }
}
