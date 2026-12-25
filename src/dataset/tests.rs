use std::ffi::OsStr;
use std::path::Path;

use super::*;
use crate::names::is_special;
use crate::random::Random;
use crate::rules::RuleKind;

fn names(path: &str) -> impl Iterator<Item = &[u8]> {
    path.split('/').filter(|name| !name.is_empty()).map(str::as_bytes)
}

fn offset(number: u64) -> Offset {
    Offset { logical: number, device: 0, physical: 0 }
}

fn prefer(path: &str) -> Vec<PathRule> {
    vec![PathRule::parse(RuleKind::Prefer, OsStr::new(path), Path::new("/")).unwrap()]
}

fn global_paths<D>(data: &mut Dataset<D>, paths: &[&str]) -> Vec<GlobalPath<D>> {
    let sub_paths = &mut data.paths.sub_paths;
    let top = sub_paths.root();
    paths.iter().map(|path| GlobalPath { parent: None, sub_path: sub_paths.find_or_add_path(top, names(path)) }).collect()
}

/// Adds a sample of data that `paths`, relative to `root`, use.
pub fn sample<D>(data: &mut Dataset<D>, root: &str, paths: &[&str], number: u64, rules: &[PathRule]) -> bool {
    let root = data.tree.find_or_add_path(data.tree.root(), names(root));
    let mut paths = global_paths(data, paths);
    data.add_sample(root, &mut paths, offset(number), 7, rules)
}

fn find(data: &Dataset<Main>, path: &str) -> Option<TreeNodeId<Main>> {
    names(path).try_fold(data.tree.root(), |node, name| data.tree.find(node, name))
}

/// The samples of an item: represented, exclusive, shared and distributed.
fn counts(data: &Dataset<Main>, path: &str) -> (u64, u64, u64, f64) {
    let totals = data.totals(find(data, path).unwrap());
    let [represented, exclusive, shared] = SampleType::ALL.map(|kind| totals.get(kind).samples);
    (represented, exclusive, shared, totals.distributed_samples)
}

#[test]
fn samples_are_counted_and_forgotten() {
    let mut data = Dataset::new();
    data.expert = true;
    data.set_mark(data.tree.root(), true);
    assert!(sample(&mut data, "", &["a", "b"], 1, &[]));
    assert_eq!(data.single_sample_group_count(), 1);
    assert!(!sample(&mut data, "", &["b", "a"], 2, &[]));
    assert_eq!((data.group_count(), data.single_sample_group_count()), (1, 0));
    assert_eq!(counts(&data, ""), (2, 2, 4, 2.0));
    assert_eq!(counts(&data, "a"), (2, 0, 2, 1.0));
    assert_eq!(data.marked_totals().get(SampleType::Exclusive).samples, 2);
    assert_eq!(data.mark_samples(), 2);

    let a = find(&data, "a");
    data.total_size = 100;
    data.fs_id = [1; 16];
    data.reset();
    assert_eq!((data.total_size, data.fs_id), (0, [0; 16]));
    assert!(a == find(&data, "a") && data.is_marked(data.tree.root()));
    assert_eq!(counts(&data, ""), (0, 0, 0, 0.0));
    assert_eq!(counts(&data, "a"), (0, 0, 0, 0.0));
    assert_eq!((data.group_count(), data.single_sample_group_count(), data.mark_samples()), (0, 0, 0));
    assert_eq!(data.marked_totals(), Totals::default());

    assert!(sample(&mut data, "", &["a", "b"], 3, &[]));
    assert_eq!(counts(&data, ""), (1, 1, 2, 1.0));
    data.start_rebuild();
    while data.rebuild_progress().is_some() {
        data.continue_rebuild(&prefer("/b"));
    }
    assert_eq!(counts(&data, ""), (1, 1, 2, 1.0));
    assert_eq!(counts(&data, "b"), (1, 0, 1, 0.5));
}

#[test]
fn sizes_are_right_while_the_tree_is_computed_again() {
    let mut data = Dataset::<Main>::new();
    data.total_size = 300;
    for (path, offset) in [("a", 1), ("b", 2), ("c", 3)] {
        sample(&mut data, "", &[path], offset, &[]);
    }
    data.start_rebuild();
    assert_eq!(data.size(counts(&data, "a").0 as f64), 0.0);
    for (progress, size) in [(Some(33), 300.0), (Some(66), 150.0), (None, 100.0)] {
        data.continue_rebuild(&[]);
        assert_eq!((data.rebuild_progress(), data.size(counts(&data, "a").0 as f64)), (progress, size));
        assert_eq!((data.total_samples(), data.size(counts(&data, "").0 as f64)), (3, 300.0));
    }
}

#[test]
fn data_can_be_used_several_times_by_a_file() {
    let mut data = Dataset::new();
    data.expert = true;
    sample(&mut data, "\0UNREACHABLE", &["a", "a", "s-1", "s-1", "s-2", "s-2"], 1, &[]);
    assert_eq!(counts(&data, "\0UNREACHABLE/a"), (1, 0, 2, 2.0 / 6.0));
    assert_eq!(counts(&data, "\0UNREACHABLE").0, 1);
    let mut seen_as = data.seen_as(find(&data, "\0UNREACHABLE/a").unwrap());
    seen_as.sort_by_key(|(path, _)| data.paths.print(*path));
    let seen_as: Vec<_> = seen_as.into_iter().map(|(path, samples)| (data.paths.print(path), samples)).collect();
    assert_eq!(seen_as, [(b"/a".to_vec(), 1), (b"/s-1".to_vec(), 1), (b"/s-2".to_vec(), 1)]);

    sample(&mut data, "", &["b", "b"], 2, &[]);
    assert_eq!(counts(&data, "b"), (1, 1, 2, 1.0));
}

/// A file can be replaced by a directory while btdu runs.
#[test]
fn a_file_can_also_be_a_directory() {
    for expert in [false, true] {
        let mut data = Dataset::new();
        data.expert = expert;
        sample(&mut data, "", &["a"], 1, &[]);
        sample(&mut data, "", &["a/b"], 2, &[]);
        sample(&mut data, "", &["a"], 3, &[]);
        assert_eq!(counts(&data, "a").0, 3);
        assert_eq!(counts(&data, "").0, 3);
        assert_eq!(counts(&data, "a/b").0, 1);
    }
}

/// What the tree should say, computed without a tree.
#[derive(Default)]
struct Model {
    groups: Vec<ModelGroup>,
    /// What was marked or unmarked, in order.
    marks: Vec<(String, bool)>,
    /// The samples since the last of these, each with the paths in its group at the time.
    since_mark: Vec<(String, Vec<String>)>,
    /// Whether anything was deleted.
    has_deleted: bool,
}

struct ModelGroup {
    /// Whether others with the same paths become part of it. False for imported ones until their
    /// paths change.
    is_known: bool,
    root:  String,
    /// Sorted.
    paths: Vec<String>,
    representative: String,
    /// The number, the duration, and how many samples there were after it.
    samples: Vec<(u64, u64, u64)>,
}

fn is_below(path: &str, directory: &str) -> bool {
    directory.is_empty() || path == directory || path.strip_prefix(directory).is_some_and(|rest| rest.starts_with('/'))
}

impl Model {
    /// Whether a path from the root of the tree is marked.
    fn is_marked(&self, path: &str) -> bool {
        self.marks.iter().rev().find(|(marked, _)| is_below(path, marked)).is_some_and(|(_, marked)| *marked)
    }

    /// Checks everything that `data` says about the items in `node`.
    fn check(&self, data: &Dataset<Main>, node: TreeNodeId<Main>, path: &str, context: &str) {
        let context = &format!("{context}, item {path:?}");
        let totals = data.totals(node);
        let mut expected = [(0, 0); 3];
        let mut histories = [const { Vec::<(u64, u64, u64)>::new() }; 3];
        let mut distributed = (0.0, 0.0);
        for group in &self.groups {
            let is_inside = |file: &String| is_below(&format!("{}{file}", group.root), path);
            let uses = group.paths.iter().filter(|file| is_inside(file)).count();
            let samples = group.samples.len() as u64;
            let duration: u64 = group.samples.iter().map(|sample| sample.1).sum();
            let times = [usize::from(is_inside(&group.representative)), usize::from(uses == group.paths.len()), uses];
            for kind in 0..3 {
                expected[kind].0 += samples * times[kind] as u64;
                expected[kind].1 += duration * times[kind] as u64;
                if times[kind] > 0 {
                    histories[kind].extend(&group.samples);
                }
            }
            let share = uses as f64 / group.paths.len() as f64;
            distributed = (distributed.0 + samples as f64 * share, distributed.1 + duration as f64 * share);
        }
        let is_file = data.tree.children(node).next().is_none();
        for kind in SampleType::ALL {
            if !data.expert && kind != SampleType::Represented {
                continue;
            }
            let actual = totals.get(kind);
            assert_eq!((actual.samples, actual.duration), expected[kind as usize], "{kind:?} {context}");
            let history = &mut histories[kind as usize];
            history.sort_by_key(|sample| sample.2);
            if is_file {
                let mut offsets = [Offset::NONE; HISTORY];
                for (offset, sample) in offsets.iter_mut().rev().zip(history.iter().rev()) {
                    *offset = self::offset(sample.0);
                }
                assert_eq!(actual.offsets, offsets, "{kind:?} {context}");
            } else {
                // Which of them a directory remembers isn't exact. It can even remember samples of
                // files that were deleted
                let is_known = |offset: &Offset| history.iter().any(|sample| self::offset(sample.0) == *offset);
                let is_right = |offset: &Offset| *offset == Offset::NONE || self.has_deleted || is_known(offset);
                assert!(actual.offsets.iter().all(is_right), "{context}");
            }
        }
        if data.expert {
            assert!((totals.distributed_samples - distributed.0).abs() < 1e-6, "{context}");
            assert!((totals.distributed_duration - distributed.1).abs() < 1e-3, "{context}");
        }
        assert_eq!(data.is_marked(node), self.is_marked(path), "{context}");

        for child in data.tree.children(node) {
            let name = std::str::from_utf8(data.tree.name(child)).unwrap();
            self.check(data, child, &format!("{path}{}{name}", if path.is_empty() { "" } else { "/" }), context);
        }
    }

    fn check_marks(&self, data: &Dataset<Main>, context: &str) {
        let samples: usize = self.groups.iter().map(|group| group.samples.len()).sum();
        assert_eq!(data.total_samples(), samples as u64, "{context}");
        let totals = data.marked_totals();
        let marked: usize = self
            .groups
            .iter()
            .filter(|group| self.is_marked(&format!("{}{}", group.root, group.representative)))
            .map(|group| group.samples.len())
            .sum();
        assert_eq!(totals.get(SampleType::Represented).samples, marked as u64, "{context}");
        assert_eq!(data.mark_samples(), self.since_mark.len() as u64, "{context}");
        if data.expert {
            let exclusive = self
                .since_mark
                .iter()
                .filter(|(root, paths)| paths.iter().all(|path| self.is_marked(&format!("{root}{path}"))))
                .count();
            assert_eq!(totals.get(SampleType::Exclusive).samples, exclusive as u64, "{context}");
        }
    }
}

/// The path that represents a group. `rules` have at most one rule, which prefers paths.
fn choose(paths: &[String], rules: &[PathRule]) -> String {
    let is_preferred = |path: &str| {
        let files: Vec<_> = names(path).filter(|name| !is_special(name)).collect();
        rules.iter().any(|rule| rule.matches(&files))
    };
    let order = |path: &&String| {
        let is_orphan = path.starts_with("\0TREE_");
        (!is_preferred(path), is_orphan, path.len(), path.split('/').map(str::to_string).collect::<Vec<_>>())
    };
    paths.iter().min_by_key(order).unwrap().clone()
}

/// Runs random operations on a dataset and on a [`Model`], and compares them after each.
fn run(seed: u32) -> [usize; 5] {
    const ROOTS: [&str; 2] = ["", "\0DATA/\0SINGLE/"];
    const FILES: [&str; 10] =
        ["a", "b", "d/a", "d/b", "d/c", "d/e/a", "d/e/b", "s1/d/a", "s2/d/a", "\0TREE_9/d/a"];
    const DELETABLE: [&str; 13] =
        ["a", "b", "d", "d/a", "d/b", "d/c", "d/e", "d/e/a", "d/e/b", "s1", "s1/d", "s2/d/a", "none"];
    const PREFERRED: [&str; 5] = ["/", "/d", "/d/e/a", "/s2", "/b"];
    let mut random = Random::new(seed);
    let mut pick = |limit: usize| random.below(limit as u64) as usize;
    let mut data = Dataset::new();
    data.expert = seed % 2 == 0;
    let mut model = Model::default();
    let mut rules = Vec::new();
    let mut number = 0;
    let mut operations = [0; 5];
    let mut history = String::new();

    // Importing is only possible at the start, and nothing is sampled after it
    let is_import = seed % 4 < 2;
    for _ in 0..if is_import { pick(12) } else { 0 } {
        let root = ROOTS[pick(2)];
        let paths: Vec<_> = (0..1 + pick(4)).map(|_| FILES[pick(FILES.len())]).collect();
        let representative = pick(paths.len());
        let mut sorted: Vec<_> = paths.iter().map(ToString::to_string).collect();
        sorted.sort();
        if model.groups.iter().any(|group| group.root == root && group.paths == sorted) {
            continue;
        }
        let mut samples = Vec::new();
        let mut data_of_group = SampleData::default();
        for _ in 0..1 + pick(5) {
            number += 1;
            samples.push((number, 7, number));
            data_of_group.add(&SampleData::one(offset(number), 7));
            model.since_mark.push((root.to_string(), sorted.clone()));
        }
        history += &format!("import {root:?} {paths:?} {representative} {}; ", samples.len());
        let node = data.tree.find_or_add_path(data.tree.root(), names(root));
        let seen = data_of_group.offsets.map(|offset| if offset == Offset::NONE { 0 } else { offset.logical });
        let global = global_paths(&mut data, &paths);
        data.import_group(node, global, representative, data_of_group, seen);
        let representative = paths[representative].to_string();
        model.groups.push(ModelGroup { root: root.to_string(), paths: sorted, representative, samples, is_known: false });
    }

    for _ in 0..pick(60) {
        let operation = [0, 0, 0, 0, 0, 0, 1, 2, 2, 3, 3, 4][pick(12)];
        if is_import && matches!(operation, 0 | 4) {
            continue;
        }
        // Restarting makes the rest of the run boring
        let operation = if operation == 4 && pick(4) > 0 { 0 } else { operation };
        operations[operation] += 1;
        match operation {
            0 => {
                let root = ROOTS[pick(2)];
                let mut paths: Vec<_> = (0..1 + pick(4)).map(|_| FILES[pick(FILES.len())]).collect();
                history += &format!("sample {root:?} {paths:?}; ");
                number += 1;
                sample(&mut data, root, &paths, number, &rules);

                paths.sort();
                let paths: Vec<_> = paths.into_iter().map(str::to_string).collect();
                let total = model.groups.iter().map(|group| group.samples.len()).sum::<usize>() as u64;
                let sample = (number, 7, total + 1);
                model.since_mark.push((root.to_string(), paths.clone()));
                match model.groups.iter_mut().find(|group| group.root == root && group.paths == paths) {
                    Some(group) => group.samples.push(sample),
                    None => {
                        let representative = choose(&paths, &rules);
                        model.groups.push(ModelGroup {
                            root: root.to_string(), paths, representative, samples: vec![sample], is_known: true,
                        });
                    }
                }
            }
            1 => {
                rules = prefer(PREFERRED[pick(PREFERRED.len())]);
                history += &format!("rebuild {rules:?}; ");
                data.start_rebuild();
                while data.rebuild_progress().is_some() {
                    data.continue_rebuild(&rules);
                }
                let samples_of = |group: &ModelGroup| vec![(group.root.clone(), group.paths.clone()); group.samples.len()];
                model.since_mark = model.groups.iter().flat_map(samples_of).collect();
                for group in &mut model.groups {
                    group.representative = choose(&group.paths, &rules);
                }
            }
            2 => {
                let mut deleted = PathSet::default();
                let paths: Vec<_> = (0..1 + pick(3)).map(|_| DELETABLE[pick(DELETABLE.len())]).collect();
                history += &format!("delete {paths:?}; ");
                for path in &paths {
                    deleted.insert(names(path));
                }
                // An import doesn't say which rules chose the representatives
                let rules = if pick(4) == 0 { &[] } else { &rules[..] };
                history += &format!("with {} rules; ", rules.len());
                data.evict(&deleted, rules);
                model.has_deleted = true;
                model.since_mark.clear();

                let is_deleted = |file: &String| paths.iter().any(|path| is_below(file, path));
                // If a deleted file appears again, it is another one
                model.marks.retain(|(marked, _)| {
                    !ROOTS.iter().any(|root| paths.iter().any(|path| is_below(marked, &format!("{root}{path}"))))
                });
                let (changed, kept): (Vec<_>, Vec<_>) =
                    mem::take(&mut model.groups).into_iter().partition(|group| group.paths.iter().any(is_deleted));
                model.groups = kept;
                for mut group in changed {
                    group.paths.retain(|path| !is_deleted(path));
                    if group.paths.is_empty() {
                        group.paths.push("\0DELETED".to_string());
                    }
                    if is_deleted(&group.representative) {
                        group.representative = choose(&group.paths, rules);
                    }
                    group.is_known = true;
                    let same = |other: &&mut ModelGroup| {
                        other.is_known && other.root == group.root && other.paths == group.paths
                    };
                    match model.groups.iter_mut().find(same) {
                        Some(same) => same.samples.extend(group.samples),
                        None       => model.groups.push(group),
                    }
                }
                // Of several that become equal, the one that was added first stays
                model.groups.sort_by_key(|group| group.samples[0].0);
            }
            3 => {
                let path = [ROOTS[pick(2)], DELETABLE[pick(DELETABLE.len())]].concat();
                if let Some(node) = find(&data, &path) {
                    let marked = pick(2) == 0;
                    history += &format!("mark {path:?} {marked}; ");
                    data.set_mark(node, marked);
                    data.forget_marked();
                    model.marks.push((path, marked));
                    model.since_mark.clear();
                }
            }
            _ => {
                history += "restart; ";
                data.reset();
                model.groups.clear();
                model.since_mark.clear();
            }
        }
        let context = format!("seed {seed}: {history}");
        model.check(&data, data.tree.root(), "", &context);
        model.check_marks(&data, &context);
        let single = model.groups.iter().filter(|group| group.samples.len() == 1).count();
        assert_eq!(data.single_sample_group_count(), single, "{context}");
    }
    operations
}

#[test]
fn random_operations_give_the_same_tree_as_computing_it_from_the_samples() {
    let mut operations = [0; 5];
    let number = |name: &str, default| std::env::var(name).map_or(default, |value| value.parse().unwrap());
    let first = number("FIRST", 0);
    let runs = number("RUNS", 1000);
    for seed in first..first + runs {
        for (sum, count) in operations.iter_mut().zip(run(seed)) {
            *sum += count;
        }
    }
    assert!(runs < 1000 || operations.iter().all(|&count| count > 100), "{operations:?}");
}
