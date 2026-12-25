//! Sets of paths.

use std::collections::HashMap;

/// A set of paths. A directory is in it together with everything that it contains.
#[derive(Default)]
pub struct PathSet {
    /// Whether the directory that this is about is in the set itself.
    is_all: bool,
    /// The parts of the set that are below it, by name. Empty if `is_all`.
    below: HashMap<Vec<u8>, PathSet>,
}

impl PathSet {
    /// Adds this directory.
    pub fn insert_all(&mut self) {
        *self = PathSet { is_all: true, below: HashMap::new() };
    }

    /// Adds the path that `names` lead to from here.
    pub fn insert<'a>(&mut self, names: impl IntoIterator<Item = &'a [u8]>) {
        let mut part = self;
        for name in names {
            if part.is_all {
                return;
            }
            part = part.part_mut(name);
        }
        part.insert_all();
    }

    /// Whether this directory is in the set, and with it everything below.
    pub fn is_all(&self) -> bool {
        self.is_all
    }

    /// Whether nothing is in the set.
    pub fn is_empty(&self) -> bool {
        !self.is_all && self.below.values().all(PathSet::is_empty)
    }

    /// The part of the set below a name in this directory, or None if nothing there is in the set.
    /// `is_all` must be false.
    pub fn part(&self, name: &[u8]) -> Option<&PathSet> {
        assert!(!self.is_all, "everything here is in the set");
        self.below.get(name)
    }

    /// Like [`Self::part`], but adds an empty part if there isn't any.
    pub fn part_mut(&mut self, name: &[u8]) -> &mut PathSet {
        assert!(!self.is_all, "everything here is in the set");
        self.below.entry(name.to_vec()).or_default()
    }

    /// Whether the path that `names` lead to is in the set.
    pub fn contains(&self, names: &[&[u8]]) -> bool {
        let mut part = self;
        for name in names {
            if part.is_all {
                return true;
            }
            let Some(below) = part.below.get(*name) else {
                return false;
            };
            part = below;
        }
        part.is_all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_are_in_a_set_with_what_they_contain() {
        fn names(path: &str) -> Vec<&[u8]> {
            path.split('/').map(str::as_bytes).collect()
        }
        let mut set = PathSet::default();
        set.part_mut(b"b").part_mut(b"empty");
        assert!(set.is_empty());
        for path in ["a/b/c", "a/b/c/d", "x/y", "x"] {
            set.insert(names(path));
        }
        let is_in = |path| set.contains(&names(path));
        assert!(["a/b/c", "a/b/c/d", "a/b/c/e", "x", "x/y", "x/z"].into_iter().all(is_in));
        assert!(!["a", "a/b", "a/b/d", "b", "a/b/cc"].into_iter().any(is_in));
        assert!(!set.contains(&[]) && !set.is_all() && !set.is_empty());
        assert!(set.part(b"x").unwrap().is_all() && set.part(b"c").is_none());
        set.insert([]);
        assert!(set.contains(&[]) && set.contains(&names("b")));
    }
}
