//! Draws the interactive interface.

use std::time::Instant;

use super::explain::{explain, find_error};
use super::{Browser, Metric, Mode, Place, Popup, Ratio, Scroll, SortKey, file_names, full_path, printed_name};
use crate::abbreviate::abbreviate;
use crate::comparison::{Datasets, Item, size_change};
use crate::dataset::Totals;
use crate::deletion::{Plan, Status, Step, print_path};
use crate::disk_map::{Category, DiskMap};
use crate::estimate::{Estimate, describe_undiscovered};
use crate::names::print_name;
use crate::rules::RuleKind;
use crate::samples::{Offset, SampleType};
use crate::units::{
    human_duration, human_size, human_size_aligned, human_size_difference, human_size_difference_aligned,
};
use crate::wand::{Alignment, Overflow, Wand, text_width, without_start};

/// What a panel has information about.
#[derive(Clone, Copy)]
enum Subject {
    Item(Item),
    /// All marked items together.
    Marks,
}

fn subject_totals(data: &Datasets, subject: Subject) -> Totals {
    match subject {
        Subject::Item(item) => data.totals(item),
        Subject::Marks      => data.main.marked_totals(),
    }
}

/// How to answer whether to delete something, with markup.
const CONFIRM: &str = "Press [⇧ Shift]+[Y] to confirm,\nany other key to cancel.\n";

/// The names that lead to an item, as the interface shows them.
fn printed_path(names: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for name in names {
        out.push(b'/');
        print_name(name, &mut out);
    }
    if out.is_empty() {
        out.push(b'/');
    }
    out
}

/// Draws a line of dots that says that there is more text. `text` has markup.
fn draw_more(wand: &mut Wand, text: &str) {
    wand.x_overflow = Overflow::Hide;
    let width = wand.width();
    let dots = |length: i32| (0..length).map(|i| if i % 2 == 0 { '•' } else { ' ' }).collect::<String>();
    let (text_width, _) = wand.measure(|wand| wand.write_markup(text));
    if text.is_empty() || text_width + 4 > width {
        wand.write(&dots(width));
        return;
    }
    let left = (width - text_width) / 2;
    let right: String = dots(width - left - text_width).chars().rev().collect();
    wand.write(&dots(left));
    wand.write_markup(text);
    wand.write(&right);
}

/// Text that says that a key shows more.
fn more_with(keys: &str) -> String {
    format!(" more - press {keys} to view ")
}

/// Draws what the samples found in each part of the space.
fn draw_disk_map(wand: &mut Wand, disk_map: &DiskMap) {
    // The largest one that fits. A character is about twice as high as it is wide
    let mut columns = 128;
    while columns > 8 && columns > wand.width() - 2 {
        columns /= 2;
    }
    let cells = disk_map.summarize((columns * columns / 2) as usize);
    let groups = || cells.iter().flatten().filter(|cell| cell.0 == Category::Data && cell.1 > 0).map(|cell| f64::from(cell.1));
    let fewest = groups().fold(f64::INFINITY, f64::min);
    let most   = groups().fold(0.0, f64::max);
    let symbol = |cell: &Option<(Category, u32)>| match *cell {
        None                             => '?',
        Some((Category::Unallocated, _)) => 'U',
        Some((Category::Slack,       _)) => 'S',
        Some((Category::Metadata,    _)) => 'M',
        Some((Category::System,      _)) => 'Y',
        Some((Category::Unreachable, _)) => 'R',
        Some((Category::Unused,      _)) => 'X',
        Some((Category::Error,       _)) => 'E',
        Some((Category::Orphan,      _)) => 'O',
        Some((Category::Data,        0)) => '░',
        Some((Category::Data,   groups)) => match (f64::from(groups) - fewest) / (most - fewest) {
            density if density < 0.25 => '░',
            density if density < 0.5  => '▒',
            density if density < 0.75 => '▓',
            // Also if all have the same number
            _                         => '█',
        },
    };
    wand.write("Disk map:");
    wand.end_line();
    for line in cells.chunks(columns as usize) {
        wand.write(&line.iter().map(symbol).collect::<String>());
        wand.end_line();
    }
    wand.write_markup(
        "\n█▓▒░=density ?=unknown U=unallocated S=slack M=metadata Y=system R=unreachable X=unused E=error O=orphan\n\n",
    );
}

struct Panel<'a> {
    title: &'a str,
    /// The end of the title, which is bold.
    name: &'a str,
    /// What to say, with markup, if there is more above or below.
    more_above: &'a str,
    more_below: &'a str,
    left_margin:  i32,
    right_margin: i32,
    /// The line of the content that must be visible.
    cursor: Option<i32>,
}

impl Panel<'_> {
    /// Draws a frame, and in it what `draw` draws, which is scrolled by `scroll`.
    fn draw(&self, wand: &mut Wand, scroll: &mut Scroll, draw: impl Fn(&mut Wand)) {
        wand.write("═══");
        wand.style.reverse = true;
        wand.write(" ");
        let x = wand.x;
        let title_width = wand.width() - 4 - x;
        let mut title = wand.window(x, 0, title_width, 1);
        title.x_overflow = Overflow::Ellipsis;
        title.write(self.title);
        title.write_bold(self.name);
        wand.x += title.x.min(title_width);
        wand.write(" ");
        wand.style.reverse = false;
        wand.end_line_with('═');

        let width = wand.width() - self.left_margin - self.right_margin;
        let height = wand.height() - 1;
        let mut content = wand.window(self.left_margin, 1, width, height);
        loop {
            content.erase();
            let top = -scroll.y.offset;
            let mut text = content.scrolled(-scroll.x.offset, top);
            draw(&mut text);
            text.finish_line();
            (scroll.x.content_size, scroll.y.content_size) = text.content_size(top);
            scroll.x.visible_size = width;
            scroll.y.visible_size = height;
            // The size is known only now, so what was drawn can be the wrong part
            let is_moved_x = scroll.x.normalize(None);
            let is_moved_y = scroll.y.normalize(self.cursor);
            if !is_moved_x && !is_moved_y {
                break;
            }
        }

        let line = wand.width();
        if scroll.y.offset > 0 {
            draw_more(&mut wand.window(0, 1, line, 1), self.more_above);
        }
        if scroll.y.content_size - scroll.y.offset > height {
            draw_more(&mut wand.window(0, height, line, 1), self.more_below);
        }
    }
}

impl Browser {
    // Bars

    fn draw_top_bar(&self, data: &Datasets, wand: &mut Wand) {
        let main = &data.main;
        let marks = main.marks();
        let marked = marks.iter().filter(|(_, marked)| *marked).count();
        if marked > 0 {
            if main.expert {
                let total = main.samples_in_tree() as f64;
                if total == 0.0 {
                    wand.write(" ? in");
                } else {
                    let exclusive = main.marked_totals().get(SampleType::Exclusive).samples;
                    let estimate = Estimate::new(total, exclusive as f64);
                    let size = |samples| human_size(samples * main.total_size as f64 / total);
                    wand.write(&format!(" ~{} (±{}) in", size(estimate.center), size(estimate.half_width())));
                }
            }
            wand.write(&format!(" {marked}"));
            if marks.len() > marked {
                wand.write(&format!(" (-{})", marks.len() - marked));
            }
            wand.write(if marks.len() == 1 { " marked item" } else { " marked items" });
        } else {
            let version = env!("CARGO_PKG_VERSION");
            wand.write(&format!(" btdu v{version} @ {}", String::from_utf8_lossy(&main.fs_path)));
        }
        wand.end_line();

        let mut x = wand.width();
        let live = data.live.as_ref();
        for (is_shown, text) in [
            (live.is_none(),                                " [IMPORT] "),
            (live.is_some_and(|live| live.is_paused),       " [PAUSED] "),
            (data.baseline.is_some(),                       " [COMPARE] "),
            (live.is_some_and(|live| live.is_auto_mounted), " [AUTO-MOUNT] "),
        ] {
            if is_shown {
                let width = text.len() as i32;
                x -= width;
                wand.window(x, 0, width, 1).write(text);
            }
        }
    }

    fn draw_bottom_bar(&self, data: &Datasets, wand: &mut Wand) {
        let main = &data.main;
        let samples = main.total_samples();
        wand.write(" Samples: ");
        wand.write_bold(&samples.to_string());
        wand.write("  Resolution: ");
        if let Some(resolution) = main.total_size.checked_div(samples) {
            wand.write("~");
            wand.write_bold(&human_size(resolution as f64));
        } else {
            wand.write_bold("-");
        }
        if main.expert {
            wand.write("  Size metric: ");
            wand.write_bold(self.metric.name());
        }
        wand.write("  Sharing groups: ");
        wand.write_bold(&main.group_count().to_string());
        wand.write("  Coverage: ");
        if samples > 0 {
            wand.write("~");
            wand.write_bold(&format!("{:.1}%", main.coverage() * 100.0));
        } else {
            wand.write_bold("-");
        }
        wand.end_line();
    }

    // Information

    /// Writes a table with all metrics.
    fn draw_metrics(&self, data: &Datasets, wand: &mut Wand, totals: &Totals, all_samples: f64, is_root: bool) {
        let digits = data.main.totals(data.main.tree.root()).get(SampleType::Shared).samples.to_string().len();
        let write_cell = |wand: &mut Wand, column: usize, row: usize| {
            wand.x_overflow = Overflow::Ellipsis;
            let Some(metric) = row.checked_sub(1).map(|index| Metric::ALL[index]) else {
                wand.write(["", "Size", "Samples"][column]);
                return;
            };
            match column {
                0 => {
                    wand.style.bold = metric == self.metric;
                    let (first, rest) = metric.name().split_at(1);
                    wand.write(&(first.to_uppercase() + rest));
                    wand.style.bold = false;
                }
                1 if all_samples == 0.0 => wand.write("-"),
                1 => {
                    let samples = metric.samples(totals);
                    let estimate = if is_root { Estimate::exact(samples) } else { Estimate::new(all_samples, samples) };
                    let size = |samples| samples * data.main.total_size as f64 / all_samples;
                    wand.write("~");
                    wand.write_bold(&human_size_aligned(size(estimate.center)));
                    if matches!(metric, Metric::Represented | Metric::Exclusive) {
                        wand.write(&format!(" ±{}", human_size(size(estimate.half_width()))));
                    } else {
                        wand.write("           ");
                    }
                }
                _ => match metric.sample_type() {
                    Some(kind) => wand.write(&format!("{:digits$}", totals.get(kind).samples)),
                    None       => wand.write(&format!("{:1$.3}", totals.distributed_samples, digits + 4)),
                },
            }
        };
        wand.write_table(3, 1 + Metric::ALL.len(), write_cell, |_, row| {
            if row == 0 { Alignment::Center } else { Alignment::Left }
        });
    }

    /// Writes how the size differs from the baseline.
    fn draw_comparison(&self, data: &Datasets, wand: &mut Wand, subject: Subject, totals: &Totals) {
        let metric = self.compared_metric(data);
        let new_size = data.main.size(metric.samples(totals));
        let old_size = match subject {
            Subject::Item(item) => data.baseline_size(item, |totals| metric.samples(totals)),
            Subject::Marks      => None,
        };
        let has_samples = !matches!(subject, Subject::Item(Item::BaselineOnly(_)));
        wand.write_markup("\nOld size:     ");
        match old_size {
            Some(size) => {
                wand.write("~");
                wand.write_bold(&human_size(size));
            }
            None => wand.write("(new)"),
        }
        wand.write_markup("\nNew size:     ");
        if has_samples {
            wand.write("~");
            wand.write_bold(&human_size(new_size));
        } else {
            wand.write("(no samples)");
        }
        wand.write_markup("\nDelta:        ");
        let change = size_change(new_size, old_size);
        wand.write_bold(&human_size_difference(change));
        if let Some(old_size) = old_size.filter(|&size| size > 0.0) {
            wand.write(&format!(" ({:+.1}%)", change / old_size * 100.0));
        }
        wand.end_line();
    }

    /// Writes a table of the other paths of the data of `item`, if that says something new.
    ///
    /// `is_file` is whether the item is one. `is_shortened` is whether to shorten the paths.
    fn draw_seen_as(&self, data: &Datasets, wand: &mut Wand, item: Item, is_file: bool, is_shortened: bool) {
        let main = &data.main;
        let Some(node) = item.main() else {
            return;
        };
        // Relative to the root of the filesystem, so without the first slash
        let print = |path| String::from_utf8_lossy(main.paths.print(path).strip_prefix(b"/").unwrap_or_default()).into_owned();
        let mut rows: Vec<_> = main.seen_as(node).into_iter().map(|(path, samples)| (print(path), samples)).collect();
        if rows.is_empty() || (!is_file && rows.len() == 1) {
            return;
        }
        rows.sort();

        wand.write_markup("\nShares data with: \n\n");
        let (_, own_samples) = main.groups_and_samples_at(node);
        let all_samples = main.total_samples();
        let path_width = (wand.width() - 30).max(5);
        let write_cell = |wand: &mut Wand, column: usize, row: usize| {
            let Some(index) = row.checked_sub(1) else {
                wand.write(["Path", "%", "Shared", "Samples"][column]);
                return;
            };
            let (path, samples) = &rows[index];
            match column {
                0 if is_shortened => {
                    let above = index.checked_sub(1).map(|above| rows[above].0.as_str());
                    let below = rows.get(row).map(|(path, _)| path.as_str());
                    // The column stays as wide when the paths are shorter
                    wand.write(&" ".repeat(path_width as usize));
                    let mut line = wand.window(0, 0, path_width, 1);
                    for segment in abbreviate(path, above, below, path_width as usize) {
                        line.style.bold = segment.is_unique;
                        line.write(&segment.text);
                    }
                }
                0 => wand.write(path),
                1 if own_samples == 0 => wand.write("- "),
                1 => wand.write(&format!("{}%", u128::from(*samples) * 100 / u128::from(own_samples))),
                2 if all_samples == 0 => wand.write("-"),
                2 => wand.write(&format!("~{}", human_size(main.size(*samples as f64)))),
                _ => wand.write(&samples.to_string()),
            }
        };
        wand.write_table(4, 1 + rows.len(), write_cell, |column, row| match (row, column) {
            (0, _)     => Alignment::Center,
            (_, 1 | 3) => Alignment::Right,
            _          => Alignment::Left,
        });
    }

    /// Writes a table of the places where the latest samples were.
    fn draw_offsets(&self, data: &Datasets, wand: &mut Wand, totals: &Totals) {
        /// How many places are remembered.
        const PLACES: usize = crate::samples::HISTORY;
        let Some(kind) = self.metric.sample_type() else {
            return;
        };
        let samples = totals.get(kind).samples;
        if samples == 0 {
            return;
        }
        let has_physical = data.main.physical;
        let root = data.main.totals(data.main.tree.root());
        let digits = root.get(if data.main.expert { SampleType::Shared } else { SampleType::Represented });
        let digits = digits.samples.to_string().len();
        wand.write_markup("\nLatest offsets (");
        wand.write_bold(self.metric.name());
        wand.write_markup(" samples):\n\n");
        let write_cell = |wand: &mut Wand, column: usize, row: usize| {
            wand.x_overflow = Overflow::Ellipsis;
            if row == 0 {
                wand.write(["n", "Physical", "Logical"][column]);
                return;
            }
            if row > PLACES {
                wand.write(if column == 0 || (column == 1 && !has_physical) { "" } else { "• • •" });
                return;
            }
            let offset = totals.get(kind).offsets[PLACES - row];
            let Offset { logical, device, physical } = offset;
            match column {
                0 => wand.write(&format!("#{:digits$}", samples - row as u64)),
                1 if !has_physical => wand.write("-"),
                // A deletion can take out the latest samples, and older places aren't remembered
                _ if offset == Offset::NONE => wand.write("?"),
                1 => wand.write(&format!("{device}:{physical}")),
                _ => match logical {
                    Offset::HOLE  => wand.write("<UNALLOCATED>"),
                    Offset::SLACK => wand.write("<SLACK>"),
                    _             => wand.write(&logical.to_string()),
                },
            }
        };
        wand.write_table(3, 1 + samples.min(PLACES as u64 + 1) as usize, write_cell, |column, row| match (row, column) {
            (0, _)                  => Alignment::Center,
            (row, _) if row > PLACES => Alignment::Center,
            (_, 0)                  => Alignment::Left,
            (_, 1) if !has_physical => Alignment::Center,
            _                       => Alignment::Right,
        });
    }

    /// Writes everything that is known about `subject`. `is_full_screen` is whether there is room.
    fn draw_info(&self, data: &Datasets, wand: &mut Wand, subject: Subject, is_full_screen: bool) {
        let main = &data.main;
        wand.x_overflow = Overflow::WrapWords;
        let names = match subject {
            Subject::Item(item) => data.path(item),
            Subject::Marks      => Vec::new(),
        };
        let is_root = matches!(subject, Subject::Item(_)) && names.is_empty();
        let is_open = matches!(&self.place, Place::Directory(path) if *path == names);
        let explanation = match subject {
            Subject::Marks => Some("Summary of all marked nodes:".to_string()),
            Subject::Item(_) if !is_root => explain(&names, is_open),
            Subject::Item(_) if self.mode == Mode::List => Some(
                "Welcome to btdu. You are in the hierarchy root; \
                 results will be arranged according to their block group and profile, and then by path.\n\n\
                 Use [↑] [↓] [←] [→] to navigate, press [?] for help."
                    .to_string(),
            ),
            Subject::Item(_) => Some("The hierarchy root (all samples).".to_string()),
        };
        if let Some(text) = explanation {
            wand.write_markup(&text);
            wand.write_markup("\n\n");
        }
        if let Some(live) = data.live.as_ref().filter(|_| is_root) {
            draw_disk_map(wand, &live.disk_map);
        }
        if let Some((number, message)) = find_error(&names) {
            wand.write_markup(&format!("Error code: {number}\nError message: {message}\n\n"));
        }

        let totals = subject_totals(data, subject);
        let all_samples = main.samples_in_tree();
        let represented = totals.get(SampleType::Represented);
        if main.expert {
            self.draw_metrics(data, wand, &totals, all_samples as f64, is_root);
        } else {
            wand.write("Represented size: ");
            if all_samples == 0 {
                wand.write("-");
            } else {
                let samples = represented.samples as f64;
                let estimate = if is_root { Estimate::exact(samples) } else { Estimate::new(all_samples as f64, samples) };
                let size = |samples| human_size(samples * main.total_size as f64 / all_samples as f64);
                let plural = if represented.samples == 1 { "" } else { "s" };
                wand.write("~");
                wand.write_bold(&size(estimate.center));
                wand.write(&format!(" ±{} ({} sample{plural})", size(estimate.half_width()), represented.samples));
            }
            wand.end_line();
        }
        if data.baseline.is_some() {
            self.draw_comparison(data, wand, subject, &totals);
        }
        wand.end_line();

        let path = matches!(subject, Subject::Item(_)).then(|| full_path(data, &names)).flatten();
        let is_auto_mounted = data.live.as_ref().is_some_and(|live| live.is_auto_mounted);
        if let Some(path) = path.as_ref().filter(|_| !is_auto_mounted) {
            wand.x_overflow = Overflow::Wrap;
            wand.write(&format!("Full path: {}", String::from_utf8_lossy(path)));
            wand.end_line();
            wand.x_overflow = Overflow::WrapWords;
        }
        wand.write("Average query duration: ");
        match represented.duration.checked_div(represented.samples) {
            Some(average) => wand.write(&format!("{}.{:07} seconds", average / 10_000_000, average % 10_000_000)),
            None          => wand.write("-"),
        }
        wand.end_line();
        if let Subject::Item(item) = subject {
            let (groups, _) = item.main().map_or((0, 0), |node| main.groups_and_samples_at(node));
            if groups > 0 {
                wand.write_markup(&format!("Unique sharing groups: {groups}\n"));
            }
            self.draw_seen_as(data, wand, item, path.is_some(), !is_full_screen);
        }
        self.draw_offsets(data, wand, &totals);
    }

    /// Draws a panel with everything about `subject`.
    ///
    /// `more_keys` are the keys that show more, or None if this panel is as large as possible.
    fn draw_info_panel(
        &self,
        data: &Datasets,
        wand: &mut Wand,
        title: &str,
        subject: Subject,
        more_keys: Option<&str>,
        scroll: &mut Scroll,
    ) {
        let name = match subject {
            Subject::Item(item) if item == data.root() => "/".to_string(),
            Subject::Item(item) => printed_name(data.name(item)),
            Subject::Marks      => String::new(),
        };
        let panel = Panel {
            title,
            name: &name,
            more_above: "",
            more_below: &more_keys.map(more_with).unwrap_or_default(),
            left_margin: i32::from(more_keys.is_some()),
            right_margin: 0,
            cursor: None,
        };
        panel.draw(wand, scroll, |wand| self.draw_info(data, wand, subject, more_keys.is_none()));
    }

    // The list of items

    /// The letter for the rule that applies to an item: a capital one if it is about this path.
    fn rule_letter(&self, names: &[&[u8]]) -> char {
        let Some(files) = file_names(names) else {
            return ' ';
        };
        let Some(rule) = self.rules.iter().find(|rule| rule.matches(files)) else {
            return ' ';
        };
        match (rule.kind, rule.is_exactly(files)) {
            (RuleKind::Prefer, true)  => 'P',
            (RuleKind::Prefer, false) => 'p',
            (RuleKind::Ignore, true)  => 'I',
            (RuleKind::Ignore, false) => 'i',
        }
    }

    /// The number that the list shows for an item: samples, or if the items are sorted by it, the
    /// change in bytes or the average duration.
    fn number_of(&self, data: &Datasets, item: Item) -> Estimate {
        match self.sort_key {
            SortKey::Name | SortKey::Size => {
                let samples = self.metric.samples(&data.totals(item));
                if item == data.root() {
                    return Estimate::exact(samples);
                }
                Estimate::new(self.metric.samples(&data.totals(data.root())), samples)
            }
            SortKey::Change => Estimate::exact(self.size_change(data, item)),
            SortKey::Time => {
                Estimate::exact(self.metric.average_duration(&data.totals(item)).unwrap_or(f64::NEG_INFINITY))
            }
        }
    }

    /// Writes the rows of the items. `undiscovered` says how many more there are.
    fn draw_items(&self, data: &Datasets, wand: &mut Wand, undiscovered: Option<&str>) {
        let directory = match &self.place {
            Place::Directory(path) => data.find(path),
            Place::Marks { .. }    => None,
        };
        let all_samples = data.main.samples_in_tree();
        let directory_number = directory.map_or(0.0, |directory| self.number_of(data, directory).center);
        let shows_change = data.baseline.is_some() && matches!(self.sort_key, SortKey::Change | SortKey::Name);
        let numbers: Vec<_> = self.items.iter().map(|&item| self.number_of(data, item)).collect();
        let changes: Vec<_> = self.items.iter().map(|&item| self.size_change(data, item)).collect();
        let largest = numbers.iter().fold(0.0, |largest: f64, number| largest.max(number.high));
        let largest_change = changes.iter().fold(0.0, |largest: f64, change| largest.max(change.abs()));

        // Columns for the size, for the ratio, for the slash, and for a short name
        let needed = |ratio| 11 + 1 + 6 + match ratio {
            Ratio::None       => 0,
            Ratio::Graph      => "[##########] ".len() as i32,
            Ratio::Percentage => "[100.0%] ".len() as i32,
            Ratio::Both       => "[100.0% ##########] ".len() as i32,
        };
        let mut ratio = if directory.is_some() { self.ratio } else { Ratio::None };
        if wand.width() < needed(ratio) {
            ratio = Ratio::None;
        }

        wand.x_overflow = Overflow::Ellipsis;
        let mut name_x = 0;
        for (index, &item) in self.items.iter().enumerate() {
            if wand.y < 0 || wand.y >= wand.height() {
                wand.y += 1;
                continue;
            }
            let names = data.path(item);
            let Estimate { low, center, high } = numbers[index];
            wand.style.reverse = self.cursor == Some(index);
            let sign = match data.is_marked(item) {
                true                         => '+',
                false if directory.is_none() => '-',
                false                        => self.rule_letter(&names),
            };
            wand.write(&sign.to_string());
            if shows_change {
                wand.write(&format!("{:>12} ", human_size_difference_aligned(changes[index])));
            } else {
                let text = match self.sort_key {
                    SortKey::Name | SortKey::Size if all_samples == 0 => "?".to_string(),
                    SortKey::Name | SortKey::Size => {
                        format!("~{}", human_size_aligned(center * data.main.total_size as f64 / all_samples as f64))
                    }
                    SortKey::Change => human_size_difference_aligned(center),
                    SortKey::Time if center == f64::NEG_INFINITY => "?".to_string(),
                    SortKey::Time => human_duration(center * 100.0),
                };
                wand.write(&format!("{text:>11} "));
            }

            if ratio != Ratio::None {
                let mut bar_width = ((wand.width() - wand.x - 4) / 5).max(10);
                if shows_change && bar_width % 2 == 0 {
                    bar_width -= 1; // So that it has a middle
                }
                let mut text = String::new();
                if ratio != Ratio::Graph {
                    text += &if directory_number == 0.0 || center == f64::NEG_INFINITY {
                        "    -%".to_string()
                    } else {
                        format!("{:5.1}%", 100.0 * center / directory_number)
                    };
                }
                if ratio == Ratio::Both {
                    text.push(' ');
                }
                if ratio != Ratio::Percentage {
                    if shows_change {
                        let middle = bar_width / 2;
                        // Without any change, this is not a number, which becomes 0
                        let end = middle + (changes[index] / largest_change * f64::from(middle)).round() as i32;
                        text.extend((0..bar_width).map(|x| match x {
                            x if x == middle                 => '|',
                            x if x >= end && x < middle      => '<',
                            x if x > middle && x <= end      => '>',
                            _                                => ' ',
                        }));
                    } else if largest != 0.0 && center != f64::NEG_INFINITY {
                        let low  = (f64::from(bar_width) * low / largest).round() as i32;
                        let high = (f64::from(bar_width) * high / largest).round() as i32;
                        text.extend((0..bar_width).map(|x| match x {
                            x if x < low  => '#',
                            x if x < high => '?',
                            _             => ' ',
                        }));
                    } else {
                        text.extend((0..bar_width).map(|_| '-'));
                    }
                }
                wand.write(&format!("[{text}] "));
            }

            let name_width = wand.width() - (needed(ratio) - 5);
            let name = if directory.is_some() {
                name_x = wand.x;
                wand.write(if data.has_children(item) { "/" } else { " " });
                printed_name(data.name(item))
            } else {
                String::from_utf8_lossy(&printed_path(&names)).into_owned()
            };
            let x = wand.x;
            let y = wand.y;
            wand.window(x, y, name_width, 1).write_without_middle(&name);
            wand.x += name_width;
            wand.end_line();
        }
        wand.style.reverse = false;

        if let Some(text) = undiscovered {
            wand.style.dim = true;
            wand.write(&format!("{:1$}[{text}]", "", name_x as usize));
            wand.end_line();
            wand.style.dim = false;
        }
    }

    /// Draws the list of items, and beside it information about the directory and the selection.
    fn draw_list(&mut self, data: &Datasets, wand: &mut Wand) {
        let width = wand.width();
        let height = wand.height();
        let info_width = match width {
            _ if !self.shows_panels => 0,
            _ if width > 240        => width / 4,
            _                       => ((width - 1) / 2).min(60),
        };
        let directory = match &self.place {
            Place::Directory(path) => Some(data.find(path).expect("refresh() checked this")),
            Place::Marks { .. }    => None,
        };

        let mut scroll = self.list_state().scroll;
        let items_x = if self.shows_panels { info_width + 1 } else { 0 };
        let mut window = wand.window(items_x, 0, width - items_x, height);
        let mut undiscovered = None;
        let mut title = "Marks";
        let mut path = String::new();
        if let Some(directory) = directory {
            let samples = |item| data.totals(item).get(SampleType::Represented).samples;
            let item_samples = self.items.iter().map(|&item| samples(item));
            undiscovered = describe_undiscovered(item_samples, samples(directory), data.main.coverage());
            title = "";
            path = String::from_utf8_lossy(&printed_path(&data.path(directory))).into_owned();
            path = without_start(&path, window.width() - 8);
        }
        let panel = Panel {
            title,
            name: &path,
            more_above: "",
            more_below: "",
            left_margin: 0,
            right_margin: 1,
            cursor: Some(self.cursor.unwrap_or(0) as i32),
        };
        panel.draw(&mut window, &mut scroll, |wand| self.draw_items(data, wand, undiscovered.as_deref()));
        self.list_state().scroll = scroll;
        if !self.shows_panels {
            return;
        }

        let selected = self.selected();
        let upper_height = if selected.is_some() { height / 2 } else { height };
        let mut upper = wand.window(0, 0, info_width, upper_height);
        let (title, subject) = match directory {
            Some(directory) => ("Viewing: ", Subject::Item(directory)),
            None            => ("Summary",   Subject::Marks),
        };
        self.draw_info_panel(data, &mut upper, title, subject, Some("[i]"), &mut Scroll::default());
        if let Some(item) = selected {
            let mut lower = wand.window(0, upper_height, info_width, height - upper_height);
            let keys = if data.has_children(item) { "[→] [i]" } else { "[→]" };
            self.draw_info_panel(data, &mut lower, "Selected: ", Subject::Item(item), Some(keys), &mut Scroll::default());
        }
        for y in 0..height {
            wand.window(info_width, y, 1, 1).write(match y {
                0                      => "╦",
                _ if y == upper_height => "╣",
                _                      => "║",
            });
        }
    }

    // Everything else

    fn draw_help(&mut self, wand: &mut Wand) {
        const TITLE: &str = "btdu - the sampling disk usage profiler for btrfs";
        const KEYS: [(&str, &str); 26] = [
            ("Show this help screen",                 "[F1] [?]"),
            ("Move cursor up",                        "[↑] [k]"),
            ("Move cursor down",                      "[↓] [j]"),
            ("Open selected node",                    "[↵ Enter] [→] [l]"),
            ("Return to parent node",                 "[←] [h]"),
            ("Pause/resume",                          "[p]"),
            ("Start/restart live sampling",           "[⇧ Shift]+[R]"),
            ("Sort by name (ascending/descending)",   "[n]"),
            ("Sort by size (ascending/descending)",   "[s]"),
            ("Sort by delta [compare mode]",          "[c]"),
            ("Show / sort by avg. query duration",    "[⇧ Shift]+[T]"),
            ("Cycle size metric [expert mode]",       "[m]"),
            ("Toggle dirs before files when sorting", "[t]"),
            ("Show percentage and/or graph",          "[g]"),
            ("Expand/collapse information panel",     "[i]"),
            ("Toggle information panels",             "[Tab ↹]"),
            ("Delete the selected file or directory", "[d]"),
            ("Copy selected path to clipboard",       "[y]"),
            ("Prefer selected path (toggle)",         "[⇧ Shift]+[P]"),
            ("Ignore selected path (toggle)",         "[⇧ Shift]+[I]"),
            ("Mark / unmark selected item",           "[    ]"),
            ("Invert marks",                          "[*]"),
            ("View all marks",                        "[⇧ Shift]+[M]"),
            ("Delete all marked items",               "[⇧ Shift]+[D]"),
            ("Export results to file",                "[⇧ Shift]+[O]"),
            ("Clear and redraw the screen",           "[Ctrl]+[l]"),
        ];
        let panel = Panel {
            title: "Help",
            name: "",
            more_above: &more_with("[↑]"),
            more_below: &more_with("[↓]"),
            left_margin: 1,
            right_margin: 1,
            cursor: None,
        };
        panel.draw(wand, &mut self.text_scroll, |wand| {
            wand.x_overflow = Overflow::Ellipsis;
            wand.write_markup(&format!("{TITLE}\n{}\n\nKeys:\n\n", "─".repeat(TITLE.len())));
            for (what, keys) in KEYS.into_iter().chain([("Close information panel or quit btdu", "[q]")]) {
                // The keys end where the title ends
                let dots = TITLE.len() as i32 - text_width(what) - text_width(keys) - 2;
                wand.write(&format!("{what} {} ", "·".repeat(dots.max(0) as usize)));
                wand.write_markup(keys);
                wand.end_line();
            }
            wand.x_overflow = Overflow::WrapWords;
            wand.write_markup("\nPress [q] to exit this help screen and return to btdu.\n\n");
            // The other lines are short, except for a link, which must be there completely
            wand.x_overflow = Overflow::WrapPath;
            wand.write_markup(
                "For terminology explanations, see:\n\
                 https://github.com/ludios/btdu/blob/prime/CONCEPTS.md\n\n\
                 To report bugs in this port to Rust:\n\
                 https://github.com/ludios/btdu/issues\n\n\
                 Original program by:\n\
                 Vladimir Panteleev <https://cy.md/>\n\n",
            );
        });
    }

    fn draw_too_small(wand: &mut Wand) {
        wand.erase();
        wand.x_overflow = Overflow::WrapWords;
        wand.write("Window too small");
    }

    /// Draws a window with a frame in the middle of the screen, and in it what `draw` draws, which is
    /// called twice. Returns false if the screen is too small for it.
    fn draw_popup(wand: &mut Wand, title: &str, draw: impl Fn(&mut Wand)) -> bool {
        let width = wand.width();
        let height = wand.height();
        let mut room = wand.window(0, 0, width - 6, height);
        room.x_overflow = Overflow::WrapWords;
        let (text_width, text_height) = room.measure(&draw);

        let popup_width  = text_width + 6;
        let popup_height = text_height + 4;
        if popup_width > width || popup_height > height {
            Self::draw_too_small(wand);
            return false;
        }
        let mut popup = wand.window((width - popup_width) / 2, (height - popup_height) / 2, popup_width, popup_height);
        popup.erase();
        let line = "═".repeat(popup_width as usize - 2);
        popup.write(&format!("╔{line}╗"));
        for y in 1..popup_height - 1 {
            popup.window(0, y, 1, 1).write("║");
            popup.window(popup_width - 1, y, 1, 1).write("║");
        }
        popup.window(0, popup_height - 1, popup_width, 1).write(&format!("╚{line}╝"));
        let title_width = title.len() as i32 + 2;
        if popup_width - 4 > title_width {
            let mut title_window = popup.window((popup_width - title_width) / 2, 0, title_width, 1);
            title_window.style.reverse = true;
            title_window.write(&format!(" {title} "));
        }
        let mut inside = popup.window(3, 2, text_width, text_height);
        inside.x_overflow = Overflow::WrapWords;
        draw(&mut inside);
        true
    }

    /// Writes the paths of files in bold.
    fn draw_paths(wand: &mut Wand, text: &str) {
        wand.x_overflow = Overflow::WrapPath;
        wand.write_bold(text);
        wand.x_overflow = Overflow::WrapWords;
        wand.end_line();
    }

    /// Asks whether to delete files. `freed` is as in [`Popup::Delete`], and `height` is that of the
    /// screen.
    fn draw_plan(data: &Datasets, wand: &mut Wand, plan: &Plan, freed: Option<Estimate>, height: i32) {
        let main = &data.main;
        let print = |path: &[Vec<u8>]| String::from_utf8_lossy(&main.absolute_path(&print_path(path))).into_owned();
        wand.write_markup("Are you sure you want to delete:\n\n");
        let has_exceptions = plan.targets.iter().any(|target| !target.exceptions.is_empty());
        let is_list = plan.targets.len() > 1 || has_exceptions;
        let mut lines = Vec::new();
        for target in &plan.targets {
            let start = if is_list { "- " } else { "" };
            let slash = if target.is_directory { "/" } else { "" };
            lines.push(format!("{start}{}{slash}", print(&target.path)));
            lines.extend(target.exceptions.iter().map(|path| format!("  - except {}", print(path))));
        }
        // The frame and the other texts need the rest of the screen
        let end = height - 13;
        let mut lines = lines.iter();
        while let Some(line) = lines.next() {
            Self::draw_paths(wand, line);
            if wand.y >= end && lines.len() > 0 {
                // The list of marks is behind this window
                Self::draw_paths(wand, &format!("- (and {} more lines)", lines.len()));
                break;
            }
        }
        wand.end_line();

        if plan.targets.iter().any(|target| target.is_directory) {
            wand.write_bold("Warning: ");
            wand.write_markup(&format!(
                "This will delete all {}files in the directories above,\n\
                 including those not yet discovered by btdu.\n\n",
                if has_exceptions { "other " } else { "" },
            ));
        }
        match freed {
            // It isn't known how exact this is
            Some(freed) if freed.center == 0.0 => {
                wand.write_markup("btdu doesn't have samples of data that this would free.\n\n");
            }
            Some(freed) => {
                wand.write("This will free ~");
                wand.write_bold(&human_size(freed.center));
                wand.write_markup(&format!(" (±{}).\n\n", human_size(freed.half_width())));
            }
            None => {}
        }
        wand.write_markup(CONFIRM);
    }

    /// Writes the text of a popup. `height` is that of the screen.
    fn draw_popup_text(&self, data: &Datasets, wand: &mut Wand, popup: &Popup, height: i32) {
        let print = |path: &[u8]| String::from_utf8_lossy(&data.main.absolute_path(path)).into_owned();
        match popup {
            Popup::ExportFormat => wand.write_markup(
                "Select export format:\n\n  \
                 [j]  JSON (.json)\n  \
                 [b]  Binary (.btdu)\n  \
                 [d]  du format (.du)\n  \
                 [h]  Human-readable (.txt)\n\n\
                 Press key to select, or [q] to cancel.\n",
            ),
            Popup::Restart => {
                if data.live.is_some() {
                    wand.write_markup("Restart sampling? Collected samples will be cleared and sampling will resume.");
                } else {
                    wand.write(&format!("Start live sampling of {}?", print(b"")));
                    wand.write_markup("\n\nImported sample data will be cleared and replaced by live samples.");
                }
                wand.write_markup("\n\nPress Shift+Y to confirm, any other key to cancel.");
            }
            Popup::Delete { plan, freed, .. } => Self::draw_plan(data, wand, plan, *freed, height),
            Popup::Deletion { deletion, .. } => {
                let Status { path, step } = deletion.seen();
                wand.write_markup(match step {
                    _ if deletion.is_stopping() => "Stopping deletion:\n\n",
                    Step::Files                 => "Deleting:\n\n",
                    Step::Question              => "Are you sure you want to delete the subvolume:\n\n",
                    Step::Subvolume             => "Deleting the subvolume:\n\n",
                });
                Self::draw_paths(wand, &print(path));
                if deletion.is_asking() {
                    wand.end_line();
                    wand.write_markup(CONFIRM);
                } else if !deletion.is_stopping() {
                    wand.write_markup("\nPress [q] to stop.");
                }
            }
            Popup::DeletionError(path, message) => {
                wand.write_markup("Error deleting:\n\n");
                Self::draw_paths(wand, &print(path));
                wand.end_line();
                wand.write_lines(message);
                wand.write_markup("\nPress [q] to close.\n");
            }
        }
    }

    /// Draws a message in the lower right corner.
    fn draw_message(wand: &mut Wand, text: &str) {
        let width = wand.width();
        let height = wand.height();
        let mut room = wand.window(0, 0, (width - 6).min(60), height);
        room.x_overflow = Overflow::WrapWords;
        let (text_width, text_height) = room.measure(|wand| wand.write_lines(text));

        let box_width  = (text_width + 4).min(width - 2);
        let box_height = (text_height + 2).min(height - 2);
        let mut window = wand.window(width - box_width - 1, height - box_height - 1, box_width, box_height);
        window.erase();
        let line = "─".repeat(box_width as usize - 2);
        window.write(&format!("╭{line}╮"));
        for y in 1..box_height - 1 {
            window.window(0, y, 1, 1).write("│");
            window.window(box_width - 1, y, 1, 1).write("│");
        }
        window.window(0, box_height - 1, box_width, 1).write(&format!("╰{line}╯"));
        let mut inside = window.window(2, 1, box_width - 4, box_height - 2);
        inside.x_overflow = Overflow::WrapWords;
        inside.write_lines(text);
    }

    /// Draws everything on an empty screen. Call [`Self::refresh`] before it if the data changed.
    pub fn draw(&mut self, data: &Datasets, wand: &mut Wand) {
        if let Some(Popup::Deletion { deletion, .. }) = &mut self.popup {
            deletion.look();
        }
        self.is_popup_shown = false;
        self.message.take_if(|(_, end)| *end <= Instant::now());
        let width = wand.width();
        let height = wand.height();
        // Two bars, the title of a panel, two markers for more text, and a line of it
        if height < 6 || width < 40 {
            Self::draw_too_small(wand);
            return;
        }
        for (y, draw_bar) in [(0, Browser::draw_top_bar as fn(&Browser, &Datasets, &mut Wand)), (height - 1, Browser::draw_bottom_bar)] {
            let mut bar = wand.window(0, y, width, 1);
            bar.x_overflow = Overflow::Ellipsis;
            bar.style.reverse = true;
            draw_bar(self, data, &mut bar);
        }

        let mut content = wand.window(0, 1, width, height - 2);
        match self.mode {
            Mode::List => self.draw_list(data, &mut content),
            Mode::Info => {
                let subject = match &self.place {
                    Place::Directory(path) => Subject::Item(data.find(path).unwrap_or(data.root())),
                    Place::Marks { .. }    => Subject::Marks,
                };
                let mut scroll = self.text_scroll;
                self.draw_info_panel(data, &mut content, "Details: ", subject, None, &mut scroll);
                self.text_scroll = scroll;
            }
            Mode::Help => self.draw_help(&mut content),
        }

        if let Some(progress) = data.rebuild_progress() {
            self.is_popup_shown = Self::draw_popup(wand, "Recalculating", |wand| wand.write_markup(&format!("{progress}\n")));
        } else if let Some(popup) = &self.popup {
            let title = match popup {
                Popup::ExportFormat                                        => "Export Format",
                Popup::Restart if data.live.is_some()                      => "Restart sampling",
                Popup::Restart                                             => "Start live sampling",
                Popup::Delete { .. }                                       => "Confirm deletion",
                Popup::Deletion { deletion, .. } if deletion.is_asking()   => "Confirm subvolume deletion",
                Popup::Deletion { .. }                                     => "Deletion in progress",
                Popup::DeletionError(..)                                   => "Deletion error",
            };
            self.is_popup_shown = Self::draw_popup(wand, title, |wand| self.draw_popup_text(data, wand, popup, height));
        }
        if let Some((text, _)) = &self.message {
            Self::draw_message(wand, text);
        }
    }
}
