//! The dataset that the user looks at, together with the baseline that `--compare` compares it with.

use std::collections::HashMap;

use crate::dataset::{Baseline, Dataset, Main, TreeNodeId};
use crate::samples::SampleType;

pub struct Datasets {
    pub main:     Dataset<Main>,
    pub baseline: Option<Dataset<Baseline>>,
}

/// A file, a directory, or something special. It is only valid until the trees change.
#[derive(Clone, Copy)]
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

    /// How many bytes an item has more than in the baseline. Negative if it has less.
    pub fn size_change(&self, item: Item, kind: SampleType) -> f64 {
        let size = item.main().map_or(0.0, |node| self.main.size(self.main.totals(node).get(kind).samples as f64));
        let baseline_size = self.baseline.as_ref().zip(item.baseline()).map_or(0.0, |(baseline, node)| {
            baseline.size(baseline.totals(node).get(kind).samples as f64)
        });
        size - baseline_size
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
        let data = Datasets { main, baseline: Some(baseline) };
        let directory = data.list(data.root())[0];
        let items: Vec<_> = data
            .list(directory)
            .into_iter()
            .map(|item| (data.name(item), item.main().is_some(), item.baseline().is_some()))
            .collect();
        let expected: [(&[u8], bool, bool); 4] =
            [(b"new", true, false), (b"same", true, true), (b"old 1", false, true), (b"old 2", false, true)];
        assert_eq!(items, expected);
    }
}
