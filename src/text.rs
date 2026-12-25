//! The exports that people read, and that programs which know du(1) can read.

use std::env;
use std::io::{self, Write};

use crate::comparison::{Datasets, Item};
use crate::dataset::{Dataset, Totals, TreeNodeId};
use crate::names::print_name;
use crate::samples::SampleType;
use crate::units::{human_size, human_size_aligned, human_size_difference_aligned};

/// Reads the size of the blocks in which du(1) counts from the environment, as du(1) does.
pub fn du_block_size() -> Result<u64, String> {
    if env::var_os("POSIXLY_CORRECT").is_some() {
        return Ok(512);
    }
    for name in ["BTDU_BLOCK_SIZE", "DU_BLOCK_SIZE", "BLOCK_SIZE", "BLOCKSIZE"] {
        if let Some(value) = env::var_os(name) {
            let size = value.to_str().and_then(|value| value.parse().ok()).filter(|&size| size > 0);
            return size.ok_or_else(|| format!("{name} isn't a number of bytes: '{}'", value.display()));
        }
    }
    Ok(1024)
}

/// Writes the estimated size of every item, as du(1) does.
///
/// `block_size` is the unit of the sizes, in bytes.
pub fn write_du<D>(data: &Dataset<D>, block_size: u64, out: &mut impl Write) -> io::Result<()> {
    /// Writes everything in an item, and then the item. `path` leads to it from the root, and `size`
    /// turns a number of samples into one of blocks.
    fn write_node<D>(
        out: &mut impl Write,
        data: &Dataset<D>,
        node: TreeNodeId<D>,
        path: &mut Vec<u8>,
        size: &impl Fn(u64) -> u128,
    ) -> io::Result<()> {
        for child in data.tree.children(node) {
            let length = path.len();
            path.push(b'/');
            print_name(data.tree.name(child), path);
            write_node(out, data, child, path, size)?;
            path.truncate(length);
        }
        write!(out, "{}\t", size(data.totals(node).get(SampleType::Represented).samples))?;
        out.write_all(&data.absolute_path(path))?;
        out.write_all(b"\n")
    }

    let total_samples = data.total_samples();
    if total_samples == 0 {
        return Ok(());
    }
    let size = |samples: u64| {
        let blocks = u128::from(samples) * u128::from(data.total_size);
        blocks.div_ceil(u128::from(total_samples) * u128::from(block_size))
    };
    write_node(out, data, data.tree.root(), &mut Vec::new(), &size)
}

/// The metric that this format shows.
fn represented(totals: &Totals) -> f64 {
    totals.get(SampleType::Represented).samples as f64
}

/// Whether an item with these totals has at least 1% of all samples, and at least one.
fn is_large<D>(data: &Dataset<D>, totals: &Totals) -> bool {
    totals.get(SampleType::Represented).samples >= (data.total_samples() / 100).max(1)
}

/// Writes a tree of the largest items: those that have at least 1% of all samples.
///
/// If there is a baseline, it shows by how much each of them grew or shrank instead of its size.
/// Then it includes those that were large in the baseline.
pub fn write_tree(data: &Datasets, out: &mut impl Write) -> io::Result<()> {
    struct Tree<'a, W> {
        data: &'a Datasets,
        out:  &'a mut W,
    }

    impl<W: Write> Tree<'_, W> {
        /// Writes the line of an item. `branch` is the part of the tree before its `label`.
        fn write_item(&mut self, item: Item, branch: &str, label: &[u8]) -> io::Result<()> {
            // Whoever chose the name of a file must not control the terminal
            let label = String::from_utf8_lossy(label).replace(char::is_control, "?");
            let main = &self.data.main;
            let totals = self.data.totals(item);
            let size = |kind| main.size(totals.get(kind).samples as f64);
            if self.data.baseline.is_some() {
                let change = self.data.size_change(item, represented);
                write!(self.out, " {}   {branch}{label}", human_size_difference_aligned(change))?;
            } else if main.expert {
                let sizes = [
                    size(SampleType::Represented),
                    main.size(totals.distributed_samples),
                    size(SampleType::Exclusive),
                    size(SampleType::Shared),
                ];
                for size in sizes {
                    write!(self.out, " ~{}  ", human_size_aligned(size))?;
                }
                write!(self.out, " {branch}{label}")?;
            } else {
                write!(self.out, "{branch}{label} (~{})", human_size(size(SampleType::Represented)))?;
            }
            self.out.write_all(b"\n")
        }

        /// Writes what is in a directory. `indent` is the part of the tree before their branches.
        fn write_children(&mut self, directory: Item, indent: &str) -> io::Result<()> {
            let mut children = Vec::new();
            for item in self.data.list(directory) {
                let totals = self.data.totals(item);
                let mut order = represented(&totals);
                let mut is_shown = is_large(&self.data.main, &totals);
                if let Some(baseline) = &self.data.baseline {
                    order = self.data.size_change(item, represented).abs();
                    is_shown |= item.baseline().is_some_and(|node| is_large(baseline, &baseline.totals(node)));
                }
                if is_shown {
                    children.push((order, item));
                }
            }
            children.sort_by(|(a, a_item), (b, b_item)| {
                b.total_cmp(a).then_with(|| self.data.name(*a_item).cmp(self.data.name(*b_item)))
            });
            for (index, &(_, item)) in children.iter().enumerate() {
                let is_last = index + 1 == children.len();
                let (branch, indent_below) = if is_last { ("└── ", "    ") } else { ("├── ", "│   ") };
                let mut label = Vec::new();
                print_name(self.data.name(item), &mut label);
                self.write_item(item, &format!("{indent}{branch}"), &label)?;
                self.write_children(item, &format!("{indent}{indent_below}"))?;
            }
            Ok(())
        }
    }

    if data.main.total_samples() == 0 {
        return Ok(());
    }
    if data.baseline.is_some() {
        writeln!(out, "     Delta     Path")?;
    } else if data.main.expert {
        writeln!(out, " Represented  Distributed   Exclusive     Shared     Path")?;
    }
    let mut tree = Tree { data, out };
    tree.write_item(data.root(), "", &data.main.fs_path)?;
    tree.write_children(data.root(), "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::tests::sample;
    use crate::dataset::{Baseline, Main};

    /// Makes a dataset with one sample for each file, which stands for 1000 bytes.
    fn dataset<D>(files: &[&str]) -> Dataset<D> {
        let mut data = Dataset::new();
        data.fs_path = b"/mnt".to_vec();
        data.total_size = files.len() as u64 * 1000;
        for (number, file) in files.iter().enumerate() {
            sample(&mut data, "", &[file], number as u64, &[]);
        }
        data
    }

    fn tree(main: Dataset<Main>, baseline: Option<Dataset<Baseline>>) -> String {
        let mut out = Vec::new();
        write_tree(&Datasets { main, baseline, live: None }, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn large_items_come_first_and_equal_ones_by_name() {
        let main = dataset(&["b", "d/x", "d/y", "d/x", "a", "\0DATA/f"]);
        assert_eq!(tree(main, None), "\
/mnt (~6.000 KB)
├── d (~3.000 KB)
│   ├── x (~2.000 KB)
│   └── y (~1.000 KB)
├── <DATA> (~1.000 KB)
│   └── f (~1.000 KB)
├── a (~1.000 KB)
└── b (~1.000 KB)
");
        let mut files = vec!["a"; 299];
        files.push("too small");
        assert_eq!(tree(dataset(&files), None), "/mnt (~300.0 KB)\n└── a (~299.0 KB)\n");
        assert_eq!(tree(dataset(&[]), None), "");
    }

    #[test]
    fn all_metrics_are_shown_with_expert() {
        let mut main = dataset(&[]);
        main.expert = true;
        main.total_size = 2000;
        sample(&mut main, "", &["a", "b"], 1, &[]);
        assert_eq!(tree(main, None), "
 Represented  Distributed   Exclusive     Shared     Path
 ~2.000 KB   ~2.000 KB   ~2.000 KB   ~4.000 KB   /mnt
 ~2.000 KB   ~1.000 KB   ~  0.0   B   ~2.000 KB   └── a
"[1..]);
    }

    #[test]
    fn changes_are_shown_if_there_is_a_baseline() {
        let main = dataset(&["a", "b", "b", "b"]);
        let baseline = dataset(&["a", "a", "a", "b", "gone/c", "gone/c", "gone/c"]);
        assert_eq!(tree(main, Some(baseline)), "
     Delta     Path
 -3.000 KB   /mnt
 -3.000 KB   ├── gone
 -3.000 KB   │   └── c
 -2.000 KB   ├── a
 +2.000 KB   └── b
"[1..]);
        // What is small now is shown if it was large
        let mut files = vec!["a"; 299];
        files.push("b");
        files.push("c");
        assert_eq!(tree(dataset(&files), Some(dataset(&["a", "b"]))), "
     Delta     Path
 +299.0 KB   /mnt
 +298.0 KB   ├── a
   +0.0   B   └── b
"[1..]);
    }

    #[test]
    fn du_has_every_item_after_what_is_in_it() {
        let mut main: Dataset<Main> = dataset(&["d/x", "d/y", "a\nb"]);
        main.total_size = 3001;
        let mut out = Vec::new();
        write_du(&main, 1000, &mut out).unwrap();
        let expected = "2\t/mnt/d/x\n2\t/mnt/d/y\n3\t/mnt/d\n2\t/mnt/a\nb\n4\t/mnt\n";
        assert_eq!(String::from_utf8(out).unwrap(), expected);

        main.fs_path = b"/".to_vec();
        let mut out = Vec::new();
        write_du(&main, 1000, &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), expected.replace("/mnt/", "/").replace("/mnt", "/"));
    }
}
