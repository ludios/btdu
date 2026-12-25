//! The samples of one filesystem, and the tree in which the interface shows them.
//!
//! All samples whose data the same paths use form a group. Groups are the truth. What the tree
//! says about its items is computed from them, and can be computed again under other rules.

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::BuildHasher;
use std::iter;
use std::mem;
use std::ops::Range;

use hashbrown::{DefaultHashBuilder, HashTable};

use crate::arena::{Arena, Id};
use crate::names::{NameTree, NodeId};
use crate::path_set::PathSet;
use crate::paths::{GlobalPath, Paths};
use crate::rules::PathRule;
use crate::samples::{HISTORY, History, Offset, SampleData, SampleType};

#[cfg(test)]
pub mod tests;

/// The dataset that btdu samples or imports.
pub struct Main;

/// The dataset that `--compare` compares with.
pub struct Baseline;

pub type TreeNodeId<D> = NodeId<D, TreeNode<D>>;
type GroupId<D> = Id<D, Group<D>>;

/// What the tree knows about a file, a directory, or something special such as unused space.
pub struct TreeNode<D> {
    /// The totals of everything in this directory. If this is None, they are computed when they
    /// are needed, which is quick for anything that isn't a directory with several items.
    totals: Option<Id<D, Totals>>,
    /// Leads to the groups whose data this file uses.
    first_link: Option<Id<D, Link<D>>>,
    mark: Mark,
    /// Whether anything below may have a mark of its own.
    has_marks_below: bool,
}

impl<D> Default for TreeNode<D> {
    fn default() -> Self {
        TreeNode { totals: None, first_link: None, mark: Mark::Inherited, has_marks_below: false }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    /// The same as that of the directory that contains it, or not marked at the root.
    Inherited,
    Marked,
    Unmarked,
}

/// One use of a group's data by a file. There are several for a file that uses it several times.
struct Link<D> {
    group: GroupId<D>,
    /// Another use by the same file. Those of the same group follow each other.
    next: Option<Id<D, Link<D>>>,
}

/// All samples of data that is used by the same paths.
pub struct Group<D> {
    /// The node that the paths are relative to.
    pub root: TreeNodeId<D>,
    /// Where the paths are in [`Dataset::group_paths`].
    first_path: usize,
    /// How many paths there are. A path is there as often as it uses the data.
    path_count: u32,
    /// Which of the paths the samples count for, unless --expert is used.
    pub representative: u32,
    /// The node of that path, or None if the group isn't linked.
    representative_node: Option<TreeNodeId<D>>,
    pub data: SampleData,
    /// When the samples in `data.offsets` were taken: see [`History`].
    pub seen: [u64; HISTORY],
}

impl<D> Group<D> {
    fn path_range(&self) -> Range<usize> {
        self.first_path..self.first_path + self.path_count as usize
    }

    fn history(&self) -> History {
        History { offsets: self.data.offsets, seen: self.seen }
    }
}

/// All metrics of an item.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Totals {
    data: [SampleData; 3],
    /// Like [`SampleType::Shared`], but each sample is divided by the number of its uses.
    pub distributed_samples: f64,
    /// In units of 100 nanoseconds.
    pub distributed_duration: f64,
}

impl Totals {
    pub fn get(&self, kind: SampleType) -> &SampleData {
        &self.data[kind as usize]
    }

    fn get_mut(&mut self, kind: SampleType) -> &mut SampleData {
        &mut self.data[kind as usize]
    }
}

/// A subvolume that samples can refer to by its id.
pub struct Subvolume<D> {
    pub path: Id<D, GlobalPath<D>>,
    /// Whether it was deleted, so that its path isn't known.
    pub is_orphan: bool,
}

/// Whether to add samples to the totals, or to take them out.
#[derive(Clone, Copy)]
enum Change {
    Add,
    Remove,
}

pub struct Dataset<D> {
    /// The path at which the filesystem was mounted, as the user wrote it.
    pub fs_path: Vec<u8>,
    /// The UUID of the filesystem. All zero if it isn't known.
    pub fs_id: [u8; 16],
    /// How many bytes the samples were chosen from. 0 until that is known.
    pub total_size: u64,
    /// Whether the bytes are those of the devices, instead of those that btrfs makes from them.
    pub physical: bool,
    /// Whether to show each file that uses some data, instead of only one that represents them all.
    pub expert: bool,

    pub tree: NameTree<D, TreeNode<D>>,
    totals: Arena<D, Totals>,
    links: Arena<D, Link<D>>,

    pub paths: Paths<D>,
    /// The subvolumes by their ids.
    pub subvolumes: BTreeMap<u64, Subvolume<D>>,

    groups: Arena<D, Group<D>>,
    /// The nodes that paths of groups are relative to, also those of groups before a restart.
    roots: HashSet<TreeNodeId<D>>,
    /// The paths of all groups, one group after another, and sorted by [`GlobalPath::key`] in each.
    group_paths: Vec<GlobalPath<D>>,
    /// With --expert, the node of each path in `group_paths`, or None if its group isn't linked.
    group_nodes: Vec<Option<TreeNodeId<D>>>,
    /// Finds groups by their root and paths. Has only groups that new samples can belong to.
    known_groups: HashTable<GroupId<D>>,
    hasher: DefaultHashBuilder,
    /// How many samples all groups have.
    samples: u64,
    /// How many groups have exactly one sample.
    single_sample_groups: usize,

    /// The samples of data that only marked files use, once that was asked for.
    marked_exclusive: OnceCell<SampleData>,
    /// How many groups were linked again, while the tree is being computed again.
    rebuilt_groups: Option<usize>,
}

// There can be millions of these
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<TreeNode<Main>>() == 12);
    assert!(size_of::<Link<Main>>() == 8);
    assert!(size_of::<Group<Main>>() == 136);
    assert!(size_of::<GlobalPath<Main>>() == 8);
};

impl<D> Dataset<D> {
    pub fn new() -> Dataset<D> {
        Dataset {
            fs_path: Vec::new(),
            fs_id: [0; 16],
            total_size: 0,
            physical: false,
            expert: false,
            tree: NameTree::new(TreeNode::default()),
            totals: Arena::new(),
            links: Arena::new(),
            paths: Paths::new(),
            subvolumes: BTreeMap::new(),
            groups: Arena::new(),
            roots: HashSet::new(),
            group_paths: Vec::new(),
            group_nodes: Vec::new(),
            known_groups: HashTable::new(),
            hasher: DefaultHashBuilder::default(),
            samples: 0,
            single_sample_groups: 0,
            marked_exclusive: OnceCell::new(),
            rebuilt_groups: None,
        }
    }

    /// Where other programs find a file. `path` leads to it from the root of the filesystem: a slash
    /// before each name. The result is relative if the user gave btdu a relative path to sample.
    pub fn absolute_path(&self, path: &[u8]) -> Vec<u8> {
        if path.is_empty() {
            return self.fs_path.clone();
        }
        // The filesystem can be mounted at `/`
        [self.fs_path.strip_suffix(b"/").unwrap_or(&self.fs_path), path].concat()
    }

    // Totals

    /// The groups whose data `node` uses, each with how often it uses it.
    ///
    /// Without --expert, only the representative of a group is known to use it, once. Groups that
    /// became part of another one are still there, with 0 samples.
    fn groups_at(&self, node: TreeNodeId<D>) -> impl Iterator<Item = (&Group<D>, u32)> {
        let mut next = self.tree.data(node).first_link;
        iter::from_fn(move || {
            let group = self.links[next?].group;
            let mut uses = 0;
            while let Some(link) = next.filter(|&link| self.links[link].group == group) {
                uses += 1;
                next = self.links[link].next;
            }
            Some((&self.groups[group], uses))
        })
    }

    pub fn totals(&self, node: TreeNodeId<D>) -> Totals {
        if let Some(totals) = self.tree.data(node).totals {
            return self.totals[totals];
        }

        let mut totals = Totals::default();
        let mut histories = [History::default(); 3];
        for (group, uses) in self.groups_at(node) {
            let counted = |kind| match kind {
                SampleType::Represented => u32::from(group.representative_node == Some(node)),
                SampleType::Exclusive   => u32::from(uses == group.path_count),
                SampleType::Shared      => uses,
            };
            for kind in SampleType::ALL {
                let times = u64::from(counted(kind));
                let data = totals.get_mut(kind);
                data.samples  += group.data.samples * times;
                data.duration += group.data.duration * times;
                if times > 0 {
                    histories[kind as usize].merge(&group.history());
                }
            }
            let share = |amount| amount as f64 * f64::from(uses) / f64::from(group.path_count);
            totals.distributed_samples  += share(group.data.samples);
            totals.distributed_duration += share(group.data.duration);
        }
        for kind in SampleType::ALL {
            totals.get_mut(kind).offsets = histories[kind as usize].offsets;
        }

        for child in self.tree.children(node) {
            let below = self.totals(child);
            for kind in SampleType::ALL {
                let data = totals.get_mut(kind);
                data.samples  += below.get(kind).samples;
                data.duration += below.get(kind).duration;
                for (offset, below) in data.offsets.iter_mut().zip(below.get(kind).offsets) {
                    if *offset == Offset::NONE {
                        *offset = below;
                    }
                }
            }
            totals.distributed_samples  += below.distributed_samples;
            totals.distributed_duration += below.distributed_duration;
        }
        totals
    }

    /// How many samples there are.
    pub fn total_samples(&self) -> u64 {
        self.samples
    }

    /// How many samples the tree has now: all of them, unless it is being computed again.
    pub fn samples_in_tree(&self) -> u64 {
        self.totals(self.tree.root()).get(SampleType::Represented).samples
    }

    /// About how many bytes a number of samples in the tree stands for.
    pub fn size(&self, samples: f64) -> f64 {
        let all_samples = self.samples_in_tree();
        if all_samples == 0 {
            return 0.0;
        }
        samples * self.total_size as f64 / all_samples as f64
    }

    /// Makes `node`, and each directory that contains it, store its totals if computing them would
    /// mean adding up several things.
    fn store_totals(&mut self, node: TreeNodeId<D>) {
        let mut next = Some(node);
        while let Some(node) = next {
            next = self.tree.parent(node);
            let parts = self.tree.children(node).take(2).count() + usize::from(self.tree.data(node).first_link.is_some());
            if parts > 1 && self.tree.data(node).totals.is_none() {
                let totals = self.totals.push(self.totals(node));
                self.tree.data_mut(node).totals = Some(totals);
            }
        }
    }

    /// Changes one metric of `node` and of each directory that contains it, where it is stored.
    fn change_metric(&mut self, node: TreeNodeId<D>, kind: SampleType, data: &SampleData, change: Change) {
        for node in self.tree.ancestors(node) {
            if let Some(totals) = self.tree.data(node).totals {
                let metric = self.totals[totals].get_mut(kind);
                match change {
                    Change::Add    => metric.add(data),
                    Change::Remove => metric.remove(data),
                }
            }
        }
    }

    /// Changes the totals of all items that use the data of a linked group.
    ///
    /// `data` is what to add or to remove. The group's own data stays as it is.
    fn change_totals(&mut self, group: GroupId<D>, data: &SampleData, change: Change) {
        let Group { representative_node, path_count, .. } = self.groups[group];
        let range = self.groups[group].path_range();
        let representative = representative_node.expect("the group is linked");
        self.change_metric(representative, SampleType::Represented, data, change);
        if !self.expert {
            return;
        }

        let sign = match change {
            Change::Add    => 1.0,
            Change::Remove => -1.0,
        };
        let samples  = sign * data.samples as f64 / f64::from(path_count);
        let duration = sign * data.duration as f64 / f64::from(path_count);
        let mut common = representative;
        for index in range {
            let node = self.group_nodes[index].expect("the group is linked");
            self.change_metric(node, SampleType::Shared, data, change);
            for node in self.tree.ancestors(node) {
                if let Some(totals) = self.tree.data(node).totals {
                    self.totals[totals].distributed_samples  += samples;
                    self.totals[totals].distributed_duration += duration;
                }
            }
            common = self.tree.common_ancestor(common, node);
        }
        self.change_metric(common, SampleType::Exclusive, data, change);
    }

    // Groups

    fn group_hash(&self, root: TreeNodeId<D>, paths: &[GlobalPath<D>]) -> u64 {
        self.hasher.hash_one((root, paths))
    }

    /// Finds a group that new samples can belong to. `paths` are sorted by [`GlobalPath::key`].
    fn find_group(&self, root: TreeNodeId<D>, paths: &[GlobalPath<D>]) -> Option<GroupId<D>> {
        let is_same = |&id: &GroupId<D>| {
            let group = &self.groups[id];
            group.root == root && self.group_paths[group.path_range()] == *paths
        };
        self.known_groups.find(self.group_hash(root, paths), is_same).copied()
    }

    /// Lets [`Self::find_group`] find a group.
    fn remember_group(&mut self, id: GroupId<D>) {
        let hash = |&id: &GroupId<D>| {
            let group = &self.groups[id];
            self.hasher.hash_one((group.root, &self.group_paths[group.path_range()]))
        };
        self.known_groups.insert_unique(hash(&id), id, hash);
    }

    /// Makes [`Self::find_group`] no longer find a group, for example because its paths change.
    fn forget_group(&mut self, id: GroupId<D>) {
        let group = &self.groups[id];
        let hash = self.group_hash(group.root, &self.group_paths[group.path_range()]);
        if let Ok(entry) = self.known_groups.find_entry(hash, |&other| other == id) {
            entry.remove();
        }
    }

    /// Changes the samples of a group, but not the totals of the items that use its data.
    fn change_group<R>(&mut self, id: GroupId<D>, change: impl FnOnce(&mut Group<D>) -> R) -> R {
        let group = &mut self.groups[id];
        self.samples -= group.data.samples;
        self.single_sample_groups -= usize::from(group.data.samples == 1);
        let result = change(group);
        self.samples += group.data.samples;
        self.single_sample_groups += usize::from(group.data.samples == 1);
        result
    }

    /// Adds a group without samples. `paths` are sorted by [`GlobalPath::key`].
    fn add_group(&mut self, root: TreeNodeId<D>, paths: &[GlobalPath<D>], representative: usize) -> GroupId<D> {
        assert!(representative < paths.len(), "a group has a representative");
        self.roots.insert(root);
        let first_path = self.group_paths.len();
        self.group_paths.extend_from_slice(paths);
        if self.expert {
            self.group_nodes.resize(self.group_paths.len(), None);
        }
        self.groups.push(Group {
            root,
            first_path,
            path_count: u32::try_from(paths.len()).expect("a group has less than 2^32 paths"),
            representative: representative as u32,
            representative_node: None,
            data: SampleData::default(),
            seen: [0; HISTORY],
        })
    }

    /// Links a group to the nodes of its paths, and makes nodes that don't exist yet.
    fn link(&mut self, id: GroupId<D>) {
        let group = &self.groups[id];
        assert!(group.data.samples == 0, "samples would be counted twice if totals are stored now");
        let root = group.root;
        let range = group.path_range();
        let representative = group.first_path + group.representative as usize;
        for index in if self.expert { range } else { representative..representative + 1 } {
            let node = self.tree.find_or_add_path(root, self.paths.names(self.group_paths[index]));
            if self.expert {
                self.group_nodes[index] = Some(node);
            }
            if index == representative {
                self.groups[id].representative_node = Some(node);
            }
            let next = self.tree.data(node).first_link;
            self.tree.data_mut(node).first_link = Some(self.links.push(Link { group: id, next }));
            self.store_totals(node);
        }
    }

    /// Whether an item is marked, or None if that depends only on the directory that contains it.
    pub fn own_mark(&self, node: TreeNodeId<D>) -> Option<bool> {
        match self.tree.data(node).mark {
            Mark::Inherited => None,
            Mark::Marked    => Some(true),
            Mark::Unmarked  => Some(false),
        }
    }

    /// Whether an item is marked, itself or because a directory that contains it is.
    pub fn is_marked(&self, node: TreeNodeId<D>) -> bool {
        self.tree.ancestors(node).find_map(|node| self.own_mark(node)) == Some(true)
    }

    /// Whether only marked files use the data of a linked group. Works only with --expert.
    fn is_marked_exclusive(&self, group: &Group<D>) -> bool {
        self.group_nodes[group.path_range()].iter().all(|node| self.is_marked(node.expect("the group is linked")))
    }

    /// Adds new samples of a linked group to those of the marked items, if these were asked for.
    fn count_marked(&mut self, id: GroupId<D>, data: &SampleData) {
        if let Some(mut sum) = self.marked_exclusive.take() {
            if self.is_marked_exclusive(&self.groups[id]) {
                sum.add(data);
            }
            self.marked_exclusive = sum.into();
        }
    }

    /// Adds a sample, and returns whether it is the first one of its group.
    ///
    /// `root` is the node that `paths` are relative to. `paths` are all paths that use the data,
    /// each as often as it uses it; this sorts them. `offset` is where the sample is, and
    /// `duration` how long btdu took to find `paths`, in units of 100 nanoseconds. `rules` choose
    /// the representative of a new group.
    pub fn add_sample(
        &mut self,
        root: TreeNodeId<D>,
        paths: &mut [GlobalPath<D>],
        offset: Offset,
        duration: u64,
        rules: &[PathRule],
    ) -> bool {
        assert!(self.rebuilt_groups.is_none(), "the tree is being computed again");
        paths.sort_unstable_by_key(|path| path.key());
        let known = self.find_group(root, paths);
        let group = known.unwrap_or_else(|| {
            let group = self.add_group(root, paths, self.paths.choose_representative(paths, rules));
            self.remember_group(group);
            self.link(group);
            group
        });
        let sample = SampleData::one(offset, duration);
        self.change_totals(group, &sample, Change::Add);
        self.count_marked(group, &sample);
        self.change_group(group, |group| group.data.add(&sample));
        let total = self.total_samples();
        let seen = &mut self.groups[group].seen;
        seen.rotate_left(1);
        seen[HISTORY - 1] = total;
        known.is_none()
    }

    /// Adds a group from a file.
    ///
    /// `root` is the node that `paths` are relative to, and `representative` the position of the
    /// path that represents the group. `data` are its samples. `seen` has a number for each of
    /// `data.offsets`: how many samples there were once that one was taken, or 0 if there is none.
    /// New samples never become part of the group.
    pub fn import_group(
        &mut self,
        root: TreeNodeId<D>,
        mut paths: Vec<GlobalPath<D>>,
        representative: usize,
        data: SampleData,
        seen: [u64; HISTORY],
    ) {
        assert!(self.rebuilt_groups.is_none(), "the tree is being computed again");
        let representative = paths[representative];
        paths.sort_unstable_by_key(|path| path.key());
        let position = paths.iter().position(|&path| path == representative);
        let group = self.add_group(root, &paths, position.expect("sorting doesn't lose any"));
        self.groups[group].seen = seen;
        self.link(group);
        self.change_group(group, |group| group.data = data);
        self.change_totals(group, &data, Change::Add);
        self.count_marked(group, &data);
    }

    /// All groups, in the order in which they were added.
    pub fn groups(&self) -> impl ExactSizeIterator<Item = &Group<D>> {
        self.groups.iter()
    }

    /// The paths of a group. A path is there as often as it uses the data.
    pub fn group_paths(&self, group: &Group<D>) -> &[GlobalPath<D>] {
        &self.group_paths[group.path_range()]
    }

    /// How many samples are of data that only files use for which `is_chosen` is true. It gets the
    /// names that lead to a file from the root of the filesystem.
    pub fn count_exclusive(&self, is_chosen: impl Fn(&[&[u8]]) -> bool) -> u64 {
        let are_chosen =
            |group: &&Group<D>| self.group_paths(group).iter().all(|&path| is_chosen(&self.paths.names(path)));
        self.groups.iter().filter(are_chosen).map(|group| group.data.samples).sum()
    }

    /// How many groups have a file, and how many samples they have in total. Without --expert, only
    /// the groups that it represents count.
    pub fn groups_and_samples_at(&self, node: TreeNodeId<D>) -> (usize, u64) {
        self.groups_at(node).fold((0, 0), |(count, samples), (group, _)| (count + 1, samples + group.data.samples))
    }

    /// Estimates the part of the data that belongs to a group that was already found, from 0 to 1.
    ///
    /// This is the [Good–Turing estimate](https://en.wikipedia.org/wiki/Good%E2%80%93Turing_frequency_estimation).
    pub fn coverage(&self) -> f64 {
        let samples = self.total_samples();
        if samples == 0 {
            return 0.0;
        }
        1.0 - self.single_sample_groups as f64 / samples as f64
    }

    pub fn group_count(&self) -> usize {
        self.groups.len()
    }

    /// Where else the data of a file is: paths, each with the number of samples in which it was
    /// seen, in an unspecified order.
    pub fn seen_as(&self, node: TreeNodeId<D>) -> Vec<(GlobalPath<D>, u64)> {
        let mut counts = HashMap::<_, u64>::new();
        for (group, _) in self.groups_at(node) {
            for same in self.group_paths[group.path_range()].chunk_by(|a, b| a == b) {
                *counts.entry(same[0]).or_default() += group.data.samples;
            }
        }
        counts.into_iter().collect()
    }

    // Computing the tree again

    /// Forgets all totals and links. The nodes stay.
    fn clear_tree(&mut self) {
        self.links = Arena::new();
        for node in self.tree.ids() {
            self.tree.data_mut(node).first_link = None;
        }
        for totals in self.totals.iter_mut() {
            *totals = Totals::default();
        }
        self.marked_exclusive.take();
    }

    /// Starts to compute the tree again, because the rules have changed.
    pub fn start_rebuild(&mut self) {
        self.clear_tree();
        self.rebuilt_groups = (self.groups.len() > 0).then_some(0);
    }

    /// How far computing the tree again is, in percent, or None if it is done.
    pub fn rebuild_progress(&self) -> Option<usize> {
        self.rebuilt_groups.map(|done| done * 100 / self.groups.len())
    }

    /// Does about 1% of computing the tree again. Until all is done, don't add samples or evict.
    pub fn continue_rebuild(&mut self, rules: &[PathRule]) {
        let Some(done) = self.rebuilt_groups else {
            return;
        };
        let step = (self.groups.len() / 100).max(1);
        for id in self.groups.ids().skip(done).take(step) {
            let paths = &self.group_paths[self.groups[id].path_range()];
            let representative = self.paths.choose_representative(paths, rules) as u32;
            let data = mem::take(&mut self.groups[id].data);
            self.groups[id].representative = representative;
            self.link(id);
            self.groups[id].data = data;
            self.change_totals(id, &data, Change::Add);
        }
        self.marked_exclusive.take();
        self.rebuilt_groups = Some(done + step).filter(|&done| done < self.groups.len());
    }

    /// Forgets all samples. The nodes stay, with their marks.
    pub fn reset(&mut self) {
        self.clear_tree();
        self.rebuilt_groups = None;
        self.groups = Arena::new();
        self.group_paths = Vec::new();
        self.group_nodes = Vec::new();
        self.known_groups = HashTable::new();
        self.samples = 0;
        self.single_sample_groups = 0;
        self.paths = Paths::new();
        self.subvolumes = BTreeMap::new();
        self.total_size = 0;
        self.fs_id = [0; 16];
    }

    /// Drops the paths of a group for which `is_kept` is false. If none is left, the data now
    /// belongs to `<DELETED>`.
    fn drop_paths(&mut self, id: GroupId<D>, is_kept: &[bool], rules: &[PathRule]) {
        let Group { first_path, representative, .. } = self.groups[id];
        let mut kept = 0;
        let mut new_representative = None;
        for (index, _) in is_kept.iter().enumerate().filter(|(_, kept)| **kept) {
            if index == representative as usize {
                new_representative = Some(kept);
            }
            self.group_paths[first_path + kept] = self.group_paths[first_path + index];
            if self.expert {
                self.group_nodes[first_path + kept] = self.group_nodes[first_path + index];
            }
            kept += 1;
        }
        if kept == 0 {
            let sub_path = self.paths.sub_paths.find_or_add(self.paths.sub_paths.root(), b"\0DELETED");
            self.group_paths[first_path] = GlobalPath { parent: None, sub_path };
            if self.expert {
                self.group_nodes[first_path] = None;
            }
            kept = 1;
        }
        self.groups[id].path_count = kept as u32;
        if new_representative.is_none() {
            let paths = &self.group_paths[first_path..first_path + kept];
            let chosen = self.paths.choose_representative(paths, rules);
            new_representative = Some(chosen);
            self.groups[id].representative_node =
                if self.expert { self.group_nodes[first_path + chosen] } else { None };
        }
        self.groups[id].representative = new_representative.expect("it was chosen above") as u32;
    }

    /// Takes deleted items below `node` out of the tree. `deleted` is relative to `node`.
    fn unlink_deleted(&mut self, node: TreeNodeId<D>, deleted: &PathSet) {
        let mut partly_deleted = Vec::new();
        self.tree.retain_children(node, |tree, child| {
            let Some(below) = deleted.part(tree.name(child)) else {
                return true;
            };
            if !below.is_all() {
                partly_deleted.push((child, below));
            }
            !below.is_all()
        });
        for (child, below) in partly_deleted {
            self.unlink_deleted(child, below);
        }
    }

    /// Takes paths that were deleted from the filesystem out of the tree. Data that is still used by
    /// others now counts for them.
    ///
    /// `rules` choose a new representative of a group if the old one was deleted. The caller must
    /// not use the ids of deleted nodes any more.
    pub fn evict(&mut self, deleted: &PathSet, rules: &[PathRule]) {
        assert!(self.rebuilt_groups.is_none(), "the tree is being computed again");
        assert!(!deleted.is_all(), "the root can't be deleted");
        self.marked_exclusive.take();
        // If a sample still refers to a deleted subvolume, its path isn't known
        self.subvolumes.retain(|_, subvolume| {
            !deleted.contains(&self.paths.names(self.paths.subvolumes[subvolume.path]))
        });

        // Take all groups with deleted paths out before putting any back. Until then, the totals
        // are wrong, and putting a group back can store totals
        let mut evicted = Vec::new();
        for id in self.groups.ids() {
            let range = self.groups[id].path_range();
            let is_kept: Vec<_> =
                self.group_paths[range.clone()].iter().map(|&path| !deleted.contains(&self.paths.names(path))).collect();
            if is_kept.iter().all(|&kept| kept) {
                continue;
            }
            if self.groups[id].data.samples > 0 {
                self.forget_group(id);
                let data = self.change_group(id, |group| mem::take(&mut group.data));
                self.change_totals(id, &data, Change::Remove);
                evicted.push((id, data));
            }
            self.drop_paths(id, &is_kept, rules);
        }
        let roots = mem::take(&mut self.roots);
        for &root in &roots {
            self.unlink_deleted(root, deleted);
        }
        self.roots = roots;

        for (id, data) in evicted {
            let range = self.groups[id].path_range();
            if let Some(same) = self.find_group(self.groups[id].root, &self.group_paths[range]) {
                let seen = self.groups[id].seen;
                self.change_group(same, |group| {
                    let mut history = group.history();
                    history.merge(&History { offsets: data.offsets, seen });
                    group.seen = history.seen;
                    group.data.offsets = history.offsets;
                    group.data.samples  += data.samples;
                    group.data.duration += data.duration;
                });
                self.change_totals(same, &data, Change::Add);
                continue;
            }
            self.remember_group(id);
            if self.groups[id].representative_node.is_none() {
                self.link(id);
            }
            self.change_group(id, |group| group.data = data);
            self.change_totals(id, &data, Change::Add);
        }
    }

    // Marks

    /// Marks an item and everything below it, or removes their marks.
    pub fn set_mark(&mut self, node: TreeNodeId<D>, marked: bool) {
        self.marked_exclusive.take();
        let mut below = vec![node];
        while let Some(node) = below.pop() {
            let data = self.tree.data_mut(node);
            data.mark = Mark::Inherited;
            if mem::take(&mut data.has_marks_below) {
                below.extend(self.tree.children(node));
            }
        }
        if self.is_marked(node) == marked {
            return;
        }
        self.tree.data_mut(node).mark = if marked { Mark::Marked } else { Mark::Unmarked };
        let mut next = self.tree.parent(node);
        while let Some(node) = next {
            self.tree.data_mut(node).has_marks_below = true;
            next = self.tree.parent(node);
        }
    }

    /// Items that are marked although the directory that contains them isn't, and the other way
    /// around, each with whether it is marked. Directories come before what they contain.
    pub fn marks(&self) -> Vec<(TreeNodeId<D>, bool)> {
        let mut marks = Vec::new();
        let mut rest = vec![self.tree.root()];
        while let Some(node) = rest.pop() {
            if let Some(marked) = self.own_mark(node) {
                marks.push((node, marked));
            }
            if self.tree.data(node).has_marks_below {
                let first = rest.len();
                rest.extend(self.tree.children(node));
                rest[first..].reverse();
            }
        }
        marks
    }

    /// Counts the samples of data that only marked files use.
    fn count_marked_exclusive(&self) -> SampleData {
        let mut sum = SampleData::default();
        let mut history = History::default();
        let linked = self.rebuilt_groups.unwrap_or(self.groups.len());
        for group in self.groups.iter().take(linked) {
            if group.data.samples > 0 && self.is_marked_exclusive(group) {
                sum.samples  += group.data.samples;
                sum.duration += group.data.duration;
                history.merge(&group.history());
            }
        }
        SampleData { offsets: history.offsets, ..sum }
    }

    /// The totals of all marked items together.
    pub fn marked_totals(&self) -> Totals {
        // Without --expert, directories know only their represented samples
        let kinds: &[_] =
            if self.expert { &[SampleType::Represented, SampleType::Shared] } else { &[SampleType::Represented] };
        let mut sum = Totals::default();
        for (node, marked) in self.marks() {
            let totals = self.totals(node);
            for &kind in kinds {
                if marked {
                    sum.get_mut(kind).add(totals.get(kind));
                } else {
                    sum.get_mut(kind).remove(totals.get(kind));
                }
            }
            let sign = if marked { 1.0 } else { -1.0 };
            sum.distributed_samples  += sign * totals.distributed_samples;
            sum.distributed_duration += sign * totals.distributed_duration;
        }
        if self.expert {
            *sum.get_mut(SampleType::Exclusive) = *self.marked_exclusive.get_or_init(|| self.count_marked_exclusive());
        }
        sum
    }
}
