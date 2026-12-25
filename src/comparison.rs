//! The dataset that the user looks at, together with the baseline that `--compare` compares it with.

use std::collections::HashMap;

use crate::dataset::{Baseline, Dataset, Main, Totals, TreeNodeId};
use crate::disk_map::DiskMap;
use crate::rules::PathRule;

pub struct Datasets {
    pub main:     Dataset<Main>,
    pub baseline: Option<Dataset<Baseline>>,
    /// None if the main dataset was imported.
    pub live: Option<Live>,
}

/// What is known about the main dataset while btdu samples it.
pub struct Live {
    pub is_paused: bool,
    /// Whether btdu mounted the filesystem itself, so that no other program finds files at
    /// [`Dataset::fs_path`].
    pub is_auto_mounted: bool,
    pub disk_map: DiskMap,
}

/// A file, a directory, or something special. It is only valid until the trees change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Item {
    MainOnly(TreeNodeId<Main>),
    Both(TreeNodeId<Main>, TreeNodeId<Baseline>),
    /// This doesn't mean that it was deleted: maybe it has no samples yet, or, without --expert,
    /// something else represents its data now.
    BaselineOnly(TreeNodeId<Baseline>),
}

impl Item {
    pub fn main(self) -> Option<TreeNodeId<Main>> {
        match self {
            Item::MainOnly(node) | Item::Both(node, _) => Some(node),
            Item::BaselineOnly(_)                      => None,
        }
    }

    pub fn baseline(self) -> Option<TreeNodeId<Baseline>> {
        match self {
            Item::BaselineOnly(node) | Item::Both(_, node) => Some(node),
            Item::MainOnly(_)                              => None,
        }
    }
}

/// How many bytes `new_size` is more than `old_size`, which is None if there wasn't anything.
///
/// The result is a whole number, because a tiny error in what should be 0 would be large in percent.
pub fn size_change(new_size: f64, old_size: Option<f64>) -> f64 {
    // Adding 0 turns -0 into 0
    (new_size - old_size.unwrap_or(0.0)).round() + 0.0
}

impl Datasets {
    pub fn root(&self) -> Item {
        let main = self.main.tree.root();
        match &self.baseline {
            Some(baseline) => Item::Both(main, baseline.tree.root()),
            None           => Item::MainOnly(main),
        }
    }

    pub fn name(&self, item: Item) -> &[u8] {
        if let Some(node) = item.main() {
            return self.main.tree.name(node);
        }
        let baseline = self.baseline.as_ref().expect("the item is from there");
        baseline.tree.name(item.baseline().expect("it isn't in the main dataset"))
    }

    /// The items that a directory has in either dataset: first those of the main one.
    pub fn list(&self, directory: Item) -> Vec<Item> {
        let main = directory.main().into_iter().flat_map(|node| self.main.tree.children(node));
        let Some((baseline, node)) = self.baseline.as_ref().zip(directory.baseline()) else {
            return main.map(Item::MainOnly).collect();
        };
        let name = |child| baseline.tree.name(child);
        let mut baseline_only: HashMap<_, _> = baseline.tree.children(node).map(|child| (name(child), child)).collect();
        let mut items: Vec<_> = main
            .map(|child| match baseline_only.remove(self.main.tree.name(child)) {
                Some(same) => Item::Both(child, same),
                None       => Item::MainOnly(child),
            })
            .collect();
        let rest = baseline.tree.children(node).filter(|&child| baseline_only.contains_key(name(child)));
        items.extend(rest.map(Item::BaselineOnly));
        items
    }

    /// Finds the item that `names` lead to from the root.
    pub fn find(&self, names: &[impl AsRef<[u8]>]) -> Option<Item> {
        fn find_in<D>(data: &Dataset<D>, names: &[impl AsRef<[u8]>]) -> Option<TreeNodeId<D>> {
            names.iter().try_fold(data.tree.root(), |node, name| data.tree.find(node, name.as_ref()))
        }
        let main = find_in(&self.main, names);
        let baseline = self.baseline.as_ref().and_then(|baseline| find_in(baseline, names));
        match (main, baseline) {
            (Some(main), Some(baseline)) => Some(Item::Both(main, baseline)),
            (Some(main), None)           => Some(Item::MainOnly(main)),
            (None, Some(baseline))       => Some(Item::BaselineOnly(baseline)),
            (None, None)                 => None,
        }
    }

    /// The names that lead from the root to the item.
    pub fn path(&self, item: Item) -> Vec<&[u8]> {
        if let Some(node) = item.main() {
            return self.main.tree.path(node);
        }
        let baseline = self.baseline.as_ref().expect("the item is from there");
        baseline.tree.path(item.baseline().expect("it isn't in the main dataset"))
    }

    /// Whether there is anything in the item, in either dataset.
    pub fn has_children(&self, item: Item) -> bool {
        let in_main     = item.main().is_some_and(|node| self.main.tree.children(node).next().is_some());
        let in_baseline = self.baseline.as_ref().zip(item.baseline());
        in_main || in_baseline.is_some_and(|(baseline, node)| baseline.tree.children(node).next().is_some())
    }

    /// Whether an item is marked, itself or because a directory that contains it is.
    pub fn is_marked(&self, item: Item) -> bool {
        // Only the main dataset has marks
        let mut path = self.path(item);
        loop {
            if let Some(node) = self.find(&path).and_then(Item::main) {
                return self.main.is_marked(node);
            }
            path.pop();
        }
    }

    /// The totals in the main dataset. All zero for an item that only the baseline has.
    pub fn totals(&self, item: Item) -> Totals {
        item.main().map_or_else(Totals::default, |node| self.main.totals(node))
    }

    /// How many bytes an item had in the baseline, or None if it wasn't there. `samples` chooses
    /// the metric.
    pub fn baseline_size(&self, item: Item, samples: impl Fn(&Totals) -> f64) -> Option<f64> {
        let baseline = self.baseline.as_ref()?;
        Some(baseline.size(samples(&baseline.totals(item.baseline()?))))
    }

    /// How many bytes an item has more than in the baseline. Negative if it has less. `samples`
    /// chooses the metric.
    pub fn size_change(&self, item: Item, samples: impl Fn(&Totals) -> f64) -> f64 {
        size_change(self.main.size(samples(&self.totals(item))), self.baseline_size(item, samples))
    }

    /// Whether samples can be added now.
    pub fn takes_samples(&self) -> bool {
        self.live.as_ref().is_some_and(|live| !live.is_paused) && self.rebuild_progress().is_none()
    }

    // Computing the trees again

    /// Starts to compute both trees again, because the rules have changed.
    pub fn start_rebuild(&mut self) {
        self.main.start_rebuild();
        if let Some(baseline) = &mut self.baseline {
            baseline.start_rebuild();
        }
    }

    /// What is being computed again and how far that is, or None if it is done.
    pub fn rebuild_progress(&self) -> Option<String> {
        if let Some(percent) = self.main.rebuild_progress() {
            return Some(format!("Rebuilding... {percent}%"));
        }
        let percent = self.baseline.as_ref()?.rebuild_progress()?;
        Some(format!("Rebuilding baseline... {percent}%"))
    }

    /// Does a small part of computing the trees again.
    pub fn continue_rebuild(&mut self, rules: &[PathRule]) {
        if self.main.rebuild_progress().is_some() {
            self.main.continue_rebuild(rules);
        } else if let Some(baseline) = &mut self.baseline {
            baseline.continue_rebuild(rules);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_have_the_items_of_both() {
        let mut main = Dataset::new();
        let mut baseline = Dataset::new();
        for names in [[&b"d"[..], b"new"], [b"d", b"same"]] {
            main.tree.find_or_add_path(main.tree.root(), names);
        }
        for names in [[&b"d"[..], b"old 1"], [b"d", b"same"], [b"d", b"old 2"]] {
            baseline.tree.find_or_add_path(baseline.tree.root(), names);
        }
        let data = Datasets { main, baseline: Some(baseline), live: None };
        let directory = data.list(data.root())[0];
        let items: Vec<_> = data
            .list(directory)
            .into_iter()
            .map(|item| (data.name(item), item.main().is_some(), item.baseline().is_some()))
            .collect();
        let expected: [(&[u8], bool, bool); 4] =
            [(b"new", true, false), (b"same", true, true), (b"old 1", false, true), (b"old 2", false, true)];
        assert_eq!(items, expected);
        for item in data.list(directory) {
            assert_eq!(data.find(&data.path(item)), Some(item));
            assert!(!data.has_children(item));
        }
        assert_eq!(data.find(&[b"d"]), Some(directory));
        assert!(data.has_children(directory));
        assert_eq!(data.find(&[&b"d"[..], b"other"]), None);
    }
}
