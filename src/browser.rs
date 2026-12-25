//! The interactive interface: where the user is, and what each key does.
//!
//! What is remembered here are paths, not nodes of the tree, because the trees can change.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::mem;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::comparison::{Datasets, Item};
use crate::dataset::{Main, Totals, TreeNodeId};
use crate::deletion::{Deletion, Plan, Target};
use crate::estimate::Estimate;
use crate::mount::open_top_level;
use crate::names::{is_special, print_name};
use crate::options::ExportFormat;
use crate::rules::{PathRule, RuleKind};
use crate::samples::SampleType;
use crate::terminal::Key;
use crate::worker;

use targets::{count_freed, marked_targets, selected_target};

mod draw;
mod explain;
mod targets;
#[cfg(test)]
pub mod tests;

/// The names that lead from the root to an item.
type ItemPath = Vec<Vec<u8>>;

#[derive(Clone, Debug, PartialEq)]
enum Place {
    /// What a directory contains. It can also be a file, or something special.
    Directory(ItemPath),
    /// The marked items.
    Marks {
        /// The directory to go back to.
        opened_from: ItemPath,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    /// Shows a list of items.
    List,
    /// Shows details about the directory.
    Info,
    Help,
}

/// Something that covers everything else until the user answers, or it is done.
enum Popup {
    /// Asks for the format of an export.
    ExportFormat,
    /// Asks whether to replace the samples by new ones.
    Restart,
    /// Asks whether to delete files.
    Delete {
        plan: Plan,
        /// How many bytes this frees, if that is known.
        freed: Option<Estimate>,
        /// What to say after it.
        success: String,
    },
    /// Shows which files are being deleted, and asks about subvolumes.
    Deletion {
        deletion: Deletion,
        /// What to say after it.
        success: String,
    },
    /// Shows why files couldn't be deleted: where that happened, and what is the matter.
    DeletionError(Vec<u8>, String),
}

/// How far text or a list is scrolled in one direction, in lines or columns.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ScrollAxis {
    offset: i32,
    content_size: i32,
    /// How much of the content is visible at once.
    visible_size: i32,
}

impl ScrollAxis {
    /// Moves so that there isn't empty space, and that `cursor` is visible. Returns whether that
    /// changed anything.
    fn normalize(&mut self, cursor: Option<i32>) -> bool {
        let old = self.offset;
        self.offset = self.offset.min(self.content_size - self.visible_size).max(0);
        if let Some(cursor) = cursor {
            // The first and the last line can be covered by markers that there is more
            let more_below = self.content_size > self.offset + self.visible_size;
            let more_above = self.offset > 0;
            let first = cursor - self.visible_size + 1 + i32::from(more_below);
            let last  = cursor - i32::from(more_above);
            self.offset = self.offset.max(first).min(last);
        }
        self.offset != old
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Scroll {
    x: ScrollAxis,
    y: ScrollAxis,
}

/// What to remember about a list of items while the user is elsewhere.
#[derive(Default)]
struct ListState {
    selection: Option<ItemPath>,
    scroll: Scroll,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SortKey {
    Name,
    Size,
    /// How much an item grew since the baseline.
    Change,
    /// The average duration of a sample.
    Time,
}

/// Which samples to show for an item.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Metric {
    Represented,
    Distributed,
    Exclusive,
    Shared,
}

impl Metric {
    const ALL: [Metric; 4] = [Metric::Represented, Metric::Distributed, Metric::Exclusive, Metric::Shared];

    fn name(self) -> &'static str {
        match self {
            Metric::Represented => "represented",
            Metric::Distributed => "distributed",
            Metric::Exclusive   => "exclusive",
            Metric::Shared      => "shared",
        }
    }

    /// The type of the samples, or None if they are parts of samples.
    fn sample_type(self) -> Option<SampleType> {
        match self {
            Metric::Represented => Some(SampleType::Represented),
            Metric::Distributed => None,
            Metric::Exclusive   => Some(SampleType::Exclusive),
            Metric::Shared      => Some(SampleType::Shared),
        }
    }

    fn samples(self, totals: &Totals) -> f64 {
        self.sample_type().map_or(totals.distributed_samples, |kind| totals.get(kind).samples as f64)
    }

    /// The average duration of a sample in units of 100 nanoseconds, or None if there are none.
    fn average_duration(self, totals: &Totals) -> Option<f64> {
        let samples = self.samples(totals);
        let duration = self.sample_type().map_or(totals.distributed_duration, |kind| totals.get(kind).duration as f64);
        (samples != 0.0).then_some(duration / samples)
    }
}

/// How to show the size of an item in relation to others.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ratio {
    None,
    Graph,
    Percentage,
    Both,
}

/// Something that the caller of [`Browser::handle_key`] must do, because it needs more than the
/// data.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Quit,
    /// Leave everything as it is, and exit.
    Abort,
    /// Let the shell take over until the user comes back.
    Suspend,
    /// Draw the whole screen again.
    Redraw,
    /// Stop to take samples, or go on.
    TogglePause,
    /// Replace the samples by new ones.
    Restart,
    /// Copy this path.
    Copy(Vec<u8>),
    /// Ask for the name of a file, and write the data to it.
    Export(ExportFormat),
}

pub struct Browser {
    place: Place,
    mode: Mode,
    popup: Option<Popup>,
    /// Whether the user has seen all of the popup since the last key.
    is_popup_shown: bool,

    /// By the path of the directory.
    lists: HashMap<ItemPath, ListState>,
    list_of_marks: ListState,
    /// The scroll position of the information and of the help.
    text_scroll: Scroll,

    /// What [`Self::refresh`] found in the current place, in the order in which it is shown.
    items: Vec<Item>,
    /// The position of the selected item in `items`. None only if there are none.
    cursor: Option<usize>,

    sort_key: SortKey,
    is_reversed: bool,
    directories_first: bool,
    metric: Metric,
    ratio: Ratio,
    shows_panels: bool,

    /// Rules for choosing the representative of a group. The first ones come first.
    rules: Vec<PathRule>,
    /// Something to tell the user, and until when.
    message: Option<(String, Instant)>,
}

/// Whether the files of the filesystem are below something special with this name.
fn contains_files(name: &[u8]) -> bool {
    matches!(name, b"\0DATA" | b"\0UNREACHABLE")
}

/// The part of a path that is below the root of the filesystem, or None if it doesn't lead to a
/// file.
///
/// `names` lead to an item from the root of the tree, so the first ones are special.
fn file_names<'a, 'b>(names: &'a [&'b [u8]]) -> Option<&'a [&'b [u8]]> {
    let Some(last_special) = names.iter().rposition(|name| is_special(name)) else {
        return Some(names);
    };
    contains_files(names[last_special]).then(|| &names[last_special + 1..])
}

/// The path at which a program finds a file, or None if the item isn't one.
///
/// `names` are as for [`file_names`].
fn full_path(data: &Datasets, names: &[&[u8]]) -> Option<Vec<u8>> {
    let path: Vec<_> = file_names(names)?.iter().flat_map(|name| [b"/", *name]).collect();
    Some(data.main.absolute_path(&path.concat()))
}

/// The name of an item as the interface shows it.
fn printed_name(name: &[u8]) -> String {
    let mut out = Vec::new();
    print_name(name, &mut out);
    String::from_utf8_lossy(&out).into_owned()
}

impl Browser {
    /// `rules` choose the representative of a group, and the first ones come first.
    pub fn new(rules: Vec<PathRule>) -> Browser {
        Browser {
            place: Place::Directory(Vec::new()),
            mode: Mode::List,
            popup: None,
            is_popup_shown: false,
            lists: HashMap::new(),
            list_of_marks: ListState::default(),
            text_scroll: Scroll::default(),
            items: Vec::new(),
            cursor: None,
            sort_key: SortKey::Name,
            is_reversed: false,
            directories_first: false,
            metric: Metric::Represented,
            ratio: Ratio::Graph,
            shows_panels: true,
            rules,
            message: None,
        }
    }

    pub fn rules(&self) -> &[PathRule] {
        &self.rules
    }

    /// Shows a message until it was probably read, or a key is pressed.
    pub fn show_message(&mut self, text: impl Into<String>) {
        let text = text.into();
        let time = Duration::from_millis(100) * text.len() as u32;
        self.message = Some((text, Instant::now() + time));
    }

    /// When the message that is shown now disappears.
    pub fn message_end(&self) -> Option<Instant> {
        self.message.as_ref().map(|(_, end)| *end)
    }

    fn list_state(&mut self) -> &mut ListState {
        match &self.place {
            Place::Directory(path) => self.lists.entry(path.clone()).or_default(),
            Place::Marks { .. }    => &mut self.list_of_marks,
        }
    }

    fn selected(&self) -> Option<Item> {
        self.cursor.map(|cursor| self.items[cursor])
    }

    /// Selects an item of a place, for the next time that [`Self::refresh`] lists it.
    fn select(&mut self, data: &Datasets, item: Item) {
        self.list_state().selection = Some(data.path(item).into_iter().map(<[u8]>::to_vec).collect());
    }

    // The items

    /// Which samples to compare with the baseline.
    fn compared_metric(&self, data: &Datasets) -> Metric {
        if data.main.expert { self.metric } else { Metric::Represented }
    }

    /// How many bytes an item has more than in the baseline.
    fn size_change(&self, data: &Datasets, item: Item) -> f64 {
        let metric = self.compared_metric(data);
        data.size_change(item, |totals| metric.samples(totals))
    }

    fn sort(&self, data: &Datasets, items: Vec<Item>) -> Vec<Item> {
        struct Row<'a> {
            item: Item,
            is_directory: bool,
            /// The rows with the largest come first.
            number: f64,
            name: &'a [u8],
        }
        let mut rows: Vec<_> = items
            .into_iter()
            .map(|item| Row {
                item,
                is_directory: self.directories_first && data.has_children(item),
                number: match self.sort_key {
                    SortKey::Name   => 0.0,
                    SortKey::Size   => self.metric.samples(&data.totals(item)),
                    SortKey::Change => self.size_change(data, item),
                    SortKey::Time   => self.metric.average_duration(&data.totals(item)).unwrap_or(f64::NEG_INFINITY),
                },
                name: data.name(item),
            })
            .collect();
        rows.sort_by(|a, b| {
            let order = b.number.partial_cmp(&a.number).unwrap_or(Ordering::Equal).then_with(|| a.name.cmp(b.name));
            b.is_directory.cmp(&a.is_directory).then(if self.is_reversed { order.reverse() } else { order })
        });
        rows.into_iter().map(|row| row.item).collect()
    }

    /// The items that have a mark of their own. Each one is followed by those below it.
    fn sorted_marks(&self, data: &Datasets) -> Vec<Item> {
        let tree = &data.main.tree;
        // By the closest marked directory that contains them
        let mut below = HashMap::<Option<TreeNodeId<Main>>, Vec<Item>>::new();
        for (node, _) in data.main.marks() {
            let directory = tree.ancestors(node).skip(1).find(|&above| data.main.own_mark(above).is_some());
            below.entry(directory).or_default().push(data.find(&tree.path(node)).expect("the item is in the tree"));
        }
        let mut sorted = Vec::new();
        let mut next = vec![None];
        while let Some(item) = next.pop() {
            sorted.extend(item);
            let items = below.remove(&item.and_then(Item::main)).unwrap_or_default();
            next.extend(self.sort(data, items).into_iter().rev().map(Some));
        }
        sorted
    }

    /// Lists the items again, after the data or the place has changed.
    pub fn refresh(&mut self, data: &Datasets) {
        if self.mode != Mode::List {
            return;
        }
        self.items = match &mut self.place {
            Place::Marks { .. } => self.sorted_marks(data),
            Place::Directory(path) => {
                let directory = loop {
                    if let Some(item) = data.find(path) {
                        break item;
                    }
                    path.pop();
                };
                self.sort(data, data.list(directory))
            }
        };
        let selected = self.list_state().selection.as_ref().and_then(|path| data.find(path));
        self.cursor = selected
            .and_then(|selected| self.items.iter().position(|&item| item == selected))
            .or((!self.items.is_empty()).then_some(0));
        if let Some(item) = self.selected() {
            self.select(data, item);
            return;
        }

        match &self.place {
            Place::Marks { opened_from } => {
                self.place = Place::Directory(opened_from.clone());
                self.show_message("No more marks");
                self.refresh(data);
            }
            // A file doesn't contain anything, but there may be something to say about it
            Place::Directory(path) if !path.is_empty() => self.show_text(Mode::Info),
            Place::Directory(_) => {}
        }
    }

    // Keys

    fn show_text(&mut self, mode: Mode) {
        self.mode = mode;
        self.text_scroll = Scroll::default();
    }

    /// Moves the cursor by a number of lines, or as far as possible.
    fn move_cursor(&mut self, data: &Datasets, lines: i32) {
        if let Some(cursor) = self.cursor {
            let last = self.items.len() - 1;
            let new = cursor.saturating_add_signed(lines as isize).min(last);
            self.cursor = Some(new);
            self.select(data, self.items[new]);
        }
    }

    /// Goes to the directory that contains the current one, and returns whether there is one.
    fn go_up(&mut self, data: &Datasets) -> bool {
        let Place::Directory(path) = &mut self.place else {
            return false;
        };
        let child = data.find(path);
        if path.pop().is_none() {
            return false;
        }
        if let Some(child) = child {
            self.select(data, child);
        }
        true
    }

    /// Goes back from the marks, and returns whether they were shown.
    fn leave_marks(&mut self) -> bool {
        let Place::Marks { opened_from } = &self.place else {
            return false;
        };
        self.place = Place::Directory(opened_from.clone());
        true
    }

    fn show_marks(&mut self, data: &Datasets) {
        let Place::Directory(path) = &self.place else {
            return;
        };
        if data.main.marks().iter().any(|&(_, marked)| marked) {
            self.place = Place::Marks { opened_from: path.clone() };
            self.list_of_marks.selection = None;
        } else {
            self.show_message("No marks");
        }
    }

    /// Marks an item if it isn't marked, and otherwise unmarks it. Returns false if it doesn't
    /// have samples, so that it can't be marked.
    fn toggle_mark(data: &mut Datasets, item: Item) -> bool {
        let Some(node) = item.main() else {
            return false;
        };
        data.main.set_mark(node, !data.main.is_marked(node));
        true
    }

    fn toggle_selected_mark(&mut self, data: &mut Datasets) {
        let Some((cursor, item)) = self.cursor.zip(self.selected()) else {
            return;
        };
        if !Self::toggle_mark(data, item) {
            self.show_message("Cannot mark an item without samples");
            return;
        }
        if matches!(self.place, Place::Marks { .. }) {
            // The item isn't there any more, and neither are the exceptions below it
            let is_listed = |item: &&Item| item.main().is_some_and(|node| data.main.own_mark(node).is_some());
            let mut others = self.items[cursor..].iter().chain(self.items[..cursor].iter().rev());
            if let Some(&next) = others.find(is_listed) {
                self.select(data, next);
            }
        } else {
            self.move_cursor(data, 1);
        }
    }

    /// Makes a rule for the selected path. If there is one already, removes or changes it.
    fn toggle_rule(&mut self, data: &mut Datasets, kind: RuleKind) {
        let Some(item) = self.selected() else {
            self.show_message("No item selected");
            return;
        };
        let path = data.path(item);
        let Some(names) = file_names(&path) else {
            self.show_message("Cannot set rule for special path");
            return;
        };
        match self.rules.iter().position(|rule| rule.is_exactly(names)) {
            Some(position) if self.rules[position].kind == kind => drop(self.rules.remove(position)),
            Some(position) => self.rules[position].kind = kind,
            None => self.rules.insert(0, PathRule::exact(kind, names.iter().copied())),
        }
        data.start_rebuild();
    }

    /// Asks whether to delete files. `success` is what to say after it.
    fn ask_to_delete(&mut self, data: &Datasets, targets: Vec<Target>, success: String) {
        let fs_path = Path::new(OsStr::from_bytes(&data.main.fs_path));
        let plan = if data.main.fs_id == [0; 16] {
            Err("the export doesn't say which filesystem it is from".to_string())
        } else {
            open_top_level(fs_path, data.main.fs_id).and_then(|root| Plan::new(root, targets))
        };
        let plan = match plan {
            Ok(plan)   => plan,
            Err(error) => return self.show_message(format!("Cannot delete: {error}")),
        };
        let all_samples = data.main.total_samples();
        let mut freed = None;
        if data.main.expert && all_samples > 0 {
            let samples = Estimate::new(all_samples as f64, count_freed(&data.main, &plan.targets) as f64);
            freed = Some(samples.times(data.main.total_size as f64 / all_samples as f64));
        }
        self.popup = Some(Popup::Delete { plan, freed, success });
    }

    fn delete_selected(&mut self, data: &Datasets) {
        let Some(item) = self.selected() else {
            self.show_message("Nothing to delete.");
            return;
        };
        if item.main().is_none() {
            self.show_message("Cannot delete an item without samples");
            return;
        }
        let name = printed_name(data.name(item));
        match selected_target(data, item) {
            Some(target) => self.ask_to_delete(data, vec![target], format!("Deleted {name}.")),
            None         => self.show_message(format!("Cannot delete special node {name}.")),
        }
    }

    fn delete_marked(&mut self, data: &Datasets) {
        match marked_targets(&data.main) {
            Err(name) => self.show_message(format!("Cannot delete special node {}.", printed_name(&name))),
            Ok(targets) if targets.is_empty() => self.show_message("No marks"),
            Ok(targets) => {
                self.show_marks(data);
                self.ask_to_delete(data, targets, "Deleted the marked items.".to_string());
            }
        }
    }

    /// If files were being deleted and that has ended, takes what is gone out of the data. Returns
    /// whether anything is gone. Then the workers have to know that too.
    pub fn finish_deletion(&mut self, data: &mut Datasets) -> bool {
        let Some(Popup::Deletion { deletion, success }) = &mut self.popup else {
            return false;
        };
        let Some(outcome) = deletion.outcome() else {
            return false;
        };
        let success = mem::take(success);
        let is_changed = !outcome.deleted.is_empty();
        if is_changed {
            data.main.evict(&outcome.deleted, &self.rules);
        }
        self.popup = outcome.error.map(|(path, message)| Popup::DeletionError(path, message));
        self.refresh(data);
        if self.popup.is_none() {
            self.show_message(success);
        }
        is_changed
    }

    /// Whether files are being deleted, so that [`Self::finish_deletion`] should be called often.
    pub fn is_deleting(&self) -> bool {
        matches!(self.popup, Some(Popup::Deletion { .. }))
    }

    fn sort_by(&mut self, key: SortKey) {
        self.is_reversed = self.sort_key == key && !self.is_reversed;
        self.sort_key = key;
        let name = match key {
            SortKey::Name   => "name",
            SortKey::Size   => "size",
            SortKey::Change => "delta",
            SortKey::Time   => "time",
        };
        let is_ascending = (key == SortKey::Name) != self.is_reversed;
        self.show_message(format!("Sorting by {name} ({})", if is_ascending { "ascending" } else { "descending" }));
    }

    /// Handles a key that the list of items understands.
    fn handle_list_key(&mut self, key: Key, data: &mut Datasets) -> Option<Request> {
        let scroll = self.list_state().scroll.y;
        match key {
            Key::Char('?') | Key::F1 => self.show_text(Mode::Help),
            Key::Left | Key::Char('h' | '<') => {
                if !self.leave_marks() && !self.go_up(data) {
                    self.show_message("Already at top-level");
                }
            }
            Key::Right | Key::Char('l') | Key::Enter => {
                let Some(item) = self.selected() else {
                    self.show_message("Nowhere to descend into");
                    return None;
                };
                let mut path: ItemPath = data.path(item).into_iter().map(<[u8]>::to_vec).collect();
                // In the list of marks, Enter shows where the item is
                let shows_item = key == Key::Enter && matches!(self.place, Place::Marks { .. }) && path.pop().is_some();
                self.place = Place::Directory(path);
                self.text_scroll = Scroll::default();
                if shows_item {
                    self.select(data, item);
                }
            }
            Key::Char('i') => self.show_text(Mode::Info),
            Key::Tab       => self.shows_panels = !self.shows_panels,
            Key::Char('q') => {
                if !self.leave_marks() {
                    return Some(Request::Quit);
                }
            }
            Key::Escape    => drop(self.leave_marks()),
            Key::Char(' ') => self.toggle_selected_mark(data),
            Key::Char('*') => {
                for &item in &self.items {
                    Self::toggle_mark(data, item);
                }
            }
            Key::Char('M') => self.show_marks(data),
            Key::Char('P') => self.toggle_rule(data, RuleKind::Prefer),
            Key::Char('I') => self.toggle_rule(data, RuleKind::Ignore),

            Key::Up   | Key::Char('k') => self.move_cursor(data, -1),
            Key::Down | Key::Char('j') => self.move_cursor(data, 1),
            Key::PageUp                => self.move_cursor(data, -scroll.visible_size),
            Key::PageDown              => self.move_cursor(data, scroll.visible_size),
            Key::Home                  => self.move_cursor(data, -scroll.content_size),
            Key::End                   => self.move_cursor(data, scroll.content_size),

            Key::Char('n') => self.sort_by(SortKey::Name),
            Key::Char('s') => self.sort_by(SortKey::Size),
            Key::Char('T') => self.sort_by(SortKey::Time),
            Key::Char('c') if data.baseline.is_some() => self.sort_by(SortKey::Change),
            Key::Char('c') => self.show_message("Not in compare mode - re-run with --compare"),
            Key::Char('m') if data.main.expert => {
                self.metric = match self.metric {
                    Metric::Represented => Metric::Distributed,
                    Metric::Distributed => Metric::Exclusive,
                    Metric::Exclusive   => Metric::Shared,
                    Metric::Shared      => Metric::Represented,
                };
                self.show_message(format!("Showing {} size", self.metric.name()));
            }
            Key::Char('m') => self.show_message("Not in expert mode - re-run with --expert"),
            Key::Char('t') => {
                self.directories_first = !self.directories_first;
                let verb = if self.directories_first { "Sorting" } else { "Not sorting" };
                self.show_message(format!("{verb} directories before files"));
            }
            Key::Char('g') => {
                let (ratio, name) = match self.ratio {
                    Ratio::None       => (Ratio::Graph,      "graph"),
                    Ratio::Graph      => (Ratio::Percentage, "percentage"),
                    Ratio::Percentage => (Ratio::Both,       "both"),
                    Ratio::Both       => (Ratio::None,       "none"),
                };
                self.ratio = ratio;
                self.show_message(format!("Showing {name}"));
            }
            Key::Char('R') => {
                let mut result = Ok(());
                if data.live.is_none() {
                    let fs_path = Path::new(OsStr::from_bytes(&data.main.fs_path));
                    result = open_top_level(fs_path, data.main.fs_id)
                        .and_then(|root| worker::check(&root, data.main.physical));
                }
                match result {
                    Ok(())     => self.popup = Some(Popup::Restart),
                    Err(error) => self.show_message(format!("Cannot start live sampling: {error}")),
                }
            }
            Key::Char('d') => self.delete_selected(data),
            Key::Char('D') => self.delete_marked(data),
            Key::Char('O') => self.popup = Some(Popup::ExportFormat),
            Key::Char('y') if data.live.as_ref().is_some_and(|live| live.is_auto_mounted) => {
                self.show_message("Clipboard copy not available in auto-mount mode");
            }
            Key::Char('y') => {
                let Some(item) = self.selected() else {
                    self.show_message("Nothing selected to copy.");
                    return None;
                };
                let Some(path) = full_path(data, &data.path(item)) else {
                    self.show_message("Cannot copy special node path");
                    return None;
                };
                return Some(Request::Copy(path));
            }
            _ => {}
        }
        None
    }

    /// Handles a key that text which can be scrolled understands.
    fn handle_text_key(&mut self, key: Key) {
        let Scroll { x, y } = &mut self.text_scroll;
        // The first and the last line can be covered by markers that there is more
        let page = (y.visible_size - 2).max(1);
        match key {
            Key::Up    | Key::Char('k') => y.offset -= 1,
            Key::Down  | Key::Char('j') => y.offset += 1,
            Key::Left  | Key::Char('h') => x.offset -= 1,
            Key::Right | Key::Char('l') => x.offset += 1,
            Key::PageUp                 => y.offset -= page,
            Key::PageDown               => y.offset += page,
            Key::Home                   => y.offset -= y.content_size,
            Key::End                    => y.offset += y.content_size,
            _ => {}
        }
        x.normalize(None);
        y.normalize(None);
    }

    fn handle_info_key(&mut self, key: Key, data: &Datasets) {
        let is_directory = match &self.place {
            Place::Directory(path) => data.find(path).is_some_and(|item| data.has_children(item)),
            Place::Marks { .. }    => false,
        };
        match key {
            Key::Char('?') | Key::F1 => self.show_text(Mode::Help),
            Key::Left | Key::Char('h') if self.text_scroll.x.offset != 0 => self.handle_text_key(key),
            Key::Char('i') => self.mode = Mode::List,
            Key::Char('q') | Key::Escape if is_directory => self.mode = Mode::List,
            Key::Char('q' | '<' | 'h') | Key::Escape | Key::Left => {
                self.mode = Mode::List;
                self.go_up(data);
            }
            _ => self.handle_text_key(key),
        }
    }

    /// Handles a key while there is a popup. `is_shown` is whether the user sees it.
    fn handle_popup_key(&mut self, key: Key, is_shown: bool) -> Option<Request> {
        // The user can't agree to a question that isn't there yet, or that doesn't fit on the screen
        let is_yes = key == Key::Char('Y') && is_shown;
        let is_cancel = matches!(key, Key::Char('q') | Key::Escape);
        match self.popup.as_mut()? {
            Popup::ExportFormat => {
                let format = match key {
                    Key::Char('j') => ExportFormat::Json,
                    Key::Char('b') => ExportFormat::Binary,
                    Key::Char('d') => ExportFormat::Du,
                    Key::Char('h') => ExportFormat::Human,
                    _ if is_cancel => {
                        self.popup = None;
                        self.show_message("Export cancelled.");
                        return None;
                    }
                    _ => return None,
                };
                self.popup = None;
                return Some(Request::Export(format));
            }
            Popup::Restart => {
                self.popup = None;
                if is_yes {
                    return Some(Request::Restart);
                }
                self.show_message("Sampling restart cancelled.");
            }
            Popup::Delete { .. } => {
                let Some(Popup::Delete { plan, success, .. }) = self.popup.take() else {
                    unreachable!("it was there above");
                };
                if !is_yes {
                    self.show_message("Delete operation cancelled.");
                    return None;
                }
                match plan.start() {
                    Ok(deletion) => self.popup = Some(Popup::Deletion { deletion, success }),
                    Err(error)   => self.show_message(format!("Cannot delete: {error}")),
                }
            }
            Popup::Deletion { deletion, .. } if deletion.is_asking() && is_shown => deletion.answer(is_yes),
            Popup::Deletion { deletion, .. } if is_cancel => deletion.stop(),
            Popup::DeletionError(..) if is_cancel => self.popup = None,
            Popup::Deletion { .. } | Popup::DeletionError(..) => {}
        }
        None
    }

    /// Does what a key means here. Returns what the caller must do.
    pub fn handle_key(&mut self, key: Key, data: &mut Datasets) -> Option<Request> {
        self.message = None;
        let is_popup_shown = mem::take(&mut self.is_popup_shown);
        // Any other key than the one to confirm answers a question
        let is_question = match &self.popup {
            Some(Popup::Restart | Popup::Delete { .. }) => true,
            Some(Popup::Deletion { deletion, .. })      => deletion.is_asking(),
            _                                           => false,
        };
        match key {
            Key::Ctrl('c') => return Some(Request::Abort),
            _ if is_question => {}
            Key::Char('p') if data.live.is_some() => return Some(Request::TogglePause),
            Key::Char('p') => {
                self.show_message("Viewing an imported file, cannot pause / unpause");
                return None;
            }
            Key::Ctrl('l') => return Some(Request::Redraw),
            Key::Ctrl('z') => return Some(Request::Suspend),
            _ => {}
        }
        if data.rebuild_progress().is_some() {
            return None;
        }
        if self.popup.is_some() {
            return self.handle_popup_key(key, is_popup_shown);
        }
        let mut request = None;
        match self.mode {
            Mode::List => request = self.handle_list_key(key, data),
            Mode::Info => self.handle_info_key(key, data),
            Mode::Help => match key {
                Key::Char('q') | Key::Escape => self.mode = Mode::List,
                _ => self.handle_text_key(key),
            },
        }
        self.refresh(data);
        request
    }
}
