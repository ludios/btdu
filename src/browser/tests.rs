use super::*;
use crate::comparison::Live;
use crate::dataset::Dataset;
use crate::dataset::tests::sample;
use crate::deletion::tests::{Files, target};
use crate::disk_map::{Category, DiskMap, SECTORS};
use crate::path_set::PathSet;
use crate::wand::tests::drawn;
use std::collections::HashSet;

/// The interface with something to show.
pub struct Session {
    pub browser: Browser,
    pub data: Datasets,
}

impl Session {
    /// Starts with files that have the given numbers of samples, for 1 KB each. `baseline` has the
    /// files of the baseline, if there is one.
    fn new(files: &[(&str, u64)], baseline: Option<&[(&str, u64)]>) -> Session {
        fn dataset<D>(files: &[(&str, u64)]) -> Dataset<D> {
            let mut data = Dataset::new();
            data.fs_path = b"/mnt".to_vec();
            data.total_size = files.iter().map(|&(_, samples)| samples * 1000).sum();
            for &(file, samples) in files {
                for number in 0..samples {
                    sample(&mut data, "", &[file], number, &[]);
                }
            }
            data
        }
        let data = Datasets { main: dataset(files), baseline: baseline.map(dataset), live: None };
        let mut browser = Browser::new(Vec::new());
        browser.refresh(&data);
        Session { browser, data }
    }

    /// Presses keys, which are characters or names. Returns the last request.
    pub fn press(&mut self, keys: &str) -> Option<Request> {
        let mut request = None;
        for name in keys.split_whitespace() {
            let key = match name {
                "Space" => Key::Char(' '),
                "Enter" => Key::Enter,
                "Tab"   => Key::Tab,
                "Esc"   => Key::Escape,
                "Up"    => Key::Up,
                "Down"  => Key::Down,
                "Left"  => Key::Left,
                "Right" => Key::Right,
                "Home"  => Key::Home,
                "End"   => Key::End,
                "PageDown" => Key::PageDown,
                _       => Key::Char(name.parse().unwrap()),
            };
            request = self.browser.handle_key(key, &mut self.data);
        }
        request
    }

    /// The place, and the listed items: marked ones have a `+`, and the selected one a `>`.
    fn state(&self) -> String {
        let print = |names: &[&[u8]]| String::from_utf8(names.join(&b'/')).unwrap();
        let place = match &self.browser.place {
            Place::Directory(path) => format!("/{}", print(&path.iter().map(Vec::as_slice).collect::<Vec<_>>())),
            Place::Marks { .. }    => "marks".to_string(),
        };
        let items = self.browser.items.iter().enumerate().map(|(index, &item)| {
            let cursor = if self.browser.cursor == Some(index) { ">" } else { "" };
            let mark   = if self.data.is_marked(item) { "+" } else { "" };
            let name = match self.browser.place {
                Place::Directory(_) => print(&[self.data.name(item)]),
                Place::Marks { .. } => print(&self.data.path(item)),
            };
            format!(" {cursor}{mark}{name}")
        });
        let mode = if self.browser.mode == Mode::List { String::new() } else { format!(" ({:?})", self.browser.mode) };
        format!("{place}:{}{mode}", items.collect::<String>())
    }

    fn message(&self) -> &str {
        self.browser.message.as_ref().map_or("", |(text, _)| text)
    }

    pub fn finish_rebuild(&mut self) {
        while self.data.rebuild_progress().is_some() {
            self.data.continue_rebuild(self.browser.rules());
        }
        self.browser.refresh(&self.data);
    }

    fn draw(&mut self, width: i32, height: i32) -> String {
        drawn(width, height, |wand| self.browser.draw(&self.data, wand)).join("\n")
    }
}

const FILES: [(&str, u64); 5] = [("b/x", 1), ("b/y/1", 3), ("b/y/2", 1), ("a", 2), ("c", 7)];

#[test]
fn directories_can_be_opened_and_left() {
    let mut session = Session::new(&FILES, None);
    assert_eq!(session.state(), "/: >a b c");
    session.press("Down Right");
    assert_eq!(session.state(), "/b: >x y");
    session.press("Down Right");
    assert_eq!(session.state(), "/b/y: >1 2");
    // A file has only details, and leaving them leads to the directory
    session.press("j l");
    assert_eq!(session.state(), "/b/y/2: (Info)");
    session.press("Esc");
    assert_eq!(session.state(), "/b/y: 1 >2");
    // The selection of each directory is remembered
    session.press("Left Up h");
    assert_eq!(session.state(), "/: a >b c");
    session.press("Right");
    assert_eq!(session.state(), "/b: >x y");
    session.press("Down Left Right");
    assert_eq!(session.state(), "/b: x >y");
    session.press("i");
    assert_eq!(session.state(), "/b: x >y (Info)");
    session.press("?");
    assert_eq!(session.state(), "/b: x >y (Help)");
    session.press("q");
    assert_eq!(session.state(), "/b: x >y");
    session.press("< <");
    assert_eq!((session.state().as_str(), session.message()), ("/: a >b c", "Already at top-level"));
    assert_eq!(session.press("Esc"), None);
    assert_eq!(session.press("q"), Some(Request::Quit));
}

#[test]
fn without_samples_there_is_nothing_to_do() {
    let mut session = Session::new(&[], None);
    assert_eq!(session.state(), "/:");
    session.press("Right");
    assert_eq!(session.message(), "Nowhere to descend into");
    session.press("P");
    assert_eq!(session.message(), "No item selected");
    session.press("y");
    assert_eq!(session.message(), "Nothing selected to copy.");
    session.press("M");
    assert_eq!(session.message(), "No marks");
    session.press("Space * Down End i Esc ?");
    assert_eq!(session.state(), "/: (Help)");
    session.draw(80, 24);
}

#[test]
fn items_are_sorted() {
    let baseline = [("a", 9), ("c", 6), ("gone/z", 5)];
    let mut session = Session::new(&FILES, Some(&baseline));
    assert_eq!(session.state(), "/: >a b c gone");
    for (key, message, items) in [
        ("n", "Sorting by name (descending)", "/: gone c b >a"),
        ("n", "Sorting by name (ascending)", "/: >a b c gone"),
        ("s", "Sorting by size (descending)", "/: c b >a gone"),
        ("s", "Sorting by size (ascending)", "/: gone >a b c"),
        ("c", "Sorting by delta (descending)", "/: b c gone >a"),
        ("t", "Sorting directories before files", "/: b gone c >a"),
        ("c", "Sorting by delta (ascending)", "/: gone b >a c"),
        ("t", "Not sorting directories before files", "/: >a gone c b"),
        ("T", "Sorting by time (descending)", "/: >a b c gone"),
    ] {
        session.press(key);
        assert_eq!((session.message(), session.state().as_str()), (message, items));
    }
    session.press("m");
    assert_eq!(session.message(), "Not in expert mode - re-run with --expert");
    let mut session = Session::new(&FILES, None);
    session.press("c");
    assert_eq!(session.message(), "Not in compare mode - re-run with --compare");
}

#[test]
fn marks_can_be_listed_and_removed() {
    let mut session = Session::new(&FILES, Some(&[("b/old", 1)]));
    session.press("Space");
    assert_eq!(session.state(), "/: +a >b c");
    session.press("Space Up Right Down Space");
    assert_eq!(session.state(), "/b: +old x >+y");
    // Only the baseline has the first item
    session.press("Up Up Space");
    assert_eq!((session.state().as_str(), session.message()), ("/b: >+old x +y", "Cannot mark an item without samples"));
    // The marks below a marked directory come after it, whatever the order is
    session.press("s M");
    assert_eq!(session.state(), "marks: >+b b/x +a");
    // Enter shows the item in its directory
    session.press("Down Enter");
    assert_eq!(session.state(), "/b: +y >x +old");
    session.press("Up Right");
    assert_eq!(session.state(), "/b/y: >+1 +2");
    session.press("M Down Space");
    assert_eq!(session.state(), "marks: +b >+a");
    session.press("Space Space");
    assert_eq!((session.state().as_str(), session.message()), ("/b/y: >1 2", "No more marks"));
    session.press("* M Esc");
    assert_eq!(session.state(), "/b/y: >+1 +2");
    session.press("*");
    assert_eq!(session.state(), "/b/y: >1 2");
}

#[test]
fn removing_a_mark_selects_the_next_one() {
    let mut session = Session::new(&FILES, None);
    session.press("* Down Right Space M Down");
    assert_eq!(session.state(), "marks: +a >+b b/x +c");
    // The exception below it goes too
    session.press("Space");
    assert_eq!(session.state(), "marks: +a >+c");
    session.press("Space");
    assert_eq!(session.state(), "marks: >+a");
}

#[test]
fn rules_can_be_made_changed_and_removed() {
    let mut data = Dataset::new();
    data.total_size = 1000;
    for (number, root) in ["\0DATA", "\0ERROR"].into_iter().enumerate() {
        sample(&mut data, root, &["a", "a[1]", "long name"], number as u64, &[]);
    }
    let mut session = Session { browser: Browser::new(Vec::new()), data: Datasets { main: data, baseline: None, live: None } };
    session.browser.refresh(&session.data);
    session.press("Down P");
    assert_eq!(session.message(), "Cannot set rule for special path");
    session.press("Up Right I");
    // Keys don't do anything until the tree is complete again
    assert_eq!(session.press("q"), None);
    assert!(session.draw(60, 12).contains("Rebuilding... 0%"));
    session.finish_rebuild();
    assert_eq!(session.state(), "/\0DATA: >a a[1]");
    assert!(session.draw(60, 12).contains("║I ~  0.0   B  a\n"));

    session.press("Down I");
    session.finish_rebuild();
    assert_eq!(session.state(), "/\0DATA: a >a[1] long name");
    session.press("Up P");
    session.finish_rebuild();
    let rules: Vec<_> = session.browser.rules().iter().map(|rule| (rule.kind, rule.is_exactly(&[b"a"]))).collect();
    assert_eq!(rules, [(RuleKind::Ignore, false), (RuleKind::Prefer, true)]);
    session.press("P");
    session.finish_rebuild();
    session.press("Down I");
    session.finish_rebuild();
    assert!(session.browser.rules().is_empty());
}

#[test]
fn some_keys_need_the_caller() {
    let mut session = Session::new(&[("\0DATA/a b", 1), ("\0SYSTEM", 1)], None);
    assert_eq!(session.press("O"), None);
    assert!(session.draw(60, 14).contains("[b]  Binary (.btdu)"));
    assert_eq!(session.press("s"), None);
    assert_eq!(session.press("b"), Some(Request::Export(ExportFormat::Binary)));
    assert_eq!(session.press("b"), None);
    session.press("O q");
    assert_eq!(session.message(), "Export cancelled.");
    assert_eq!(session.press("Right y"), Some(Request::Copy(b"/mnt/a b".to_vec())));
    assert_eq!(session.press("Left y"), Some(Request::Copy(b"/mnt".to_vec())));
    assert_eq!(session.press("Down y"), None);
    assert_eq!(session.message(), "Cannot copy special node path");
    session.data.main.fs_path = b"/".to_vec();
    assert_eq!(session.press("Up y"), Some(Request::Copy(b"/".to_vec())));
    assert_eq!(session.press("Right y"), Some(Request::Copy(b"/a b".to_vec())));
    for (key, request) in [('c', Request::Abort), ('z', Request::Suspend), ('l', Request::Redraw)] {
        assert_eq!(session.browser.handle_key(Key::Ctrl(key), &mut session.data), Some(request));
    }
}

#[test]
fn the_cursor_stays_visible() {
    let files: Vec<_> = (0..20).map(|i| (format!("{i:02}"), 1)).collect();
    let files: Vec<_> = files.iter().map(|(name, samples)| (name.as_str(), *samples)).collect();
    let mut session = Session::new(&files, None);
    session.press("Tab");
    /// The names on the screen, without the two bars and the title.
    fn names(session: &mut Session) -> Vec<String> {
        let screen = session.draw(40, 9);
        screen.lines().skip(2).take(6).map(|line| line.rsplit(' ').next().unwrap().to_string()).collect()
    }
    assert_eq!(names(&mut session), ["00", "01", "02", "03", "04", "•"]);
    session.press("Down Down Down Down");
    assert_eq!(names(&mut session), ["00", "01", "02", "03", "04", "•"]);
    session.press("Down");
    assert_eq!(names(&mut session), ["•", "02", "03", "04", "05", "•"]);
    session.press("End");
    assert_eq!(session.browser.cursor, Some(19));
    assert_eq!(names(&mut session)[..2], ["•", "16"]);
}

#[test]
fn the_screen_has_two_panels() {
    let mut session = Session::new(&FILES, Some(&[("c", 5), ("b/y/1", 1)]));
    session.press("Down Down Space");
    let expected = " 1 marked item                                          [COMPARE]  [IMPORT]
═══ Viewing: / ══════════════════════╦═══ / ════════════════════════════════
 Welcome to btdu. You are in the     ║    +2.000 KB [    |>>  ]  a
 hierarchy root; results will be     ║    +4.000 KB [    |>>>>] /b
 arranged according to their block   ║+   +2.000 KB [    |>>  ]  c
 group and profile, and then by path.║                          [and likel…
                                     ║
• • • more - press [i] to view  • • •║
═══ Selected: c ═════════════════════╣
 Represented size: ~7.000 KB ±3.248  ║
 KB (7 samples)                      ║
                                     ║
 Old size:     ~5.000 KB             ║
 New size:     ~7.000 KB             ║
 Delta:        +2.000 KB (+40.0%)    ║
• • • more - press [→] to view  • • •║
 Samples: 14  Resolution: ~1.000 KB  Sharing groups: 5  Coverage: ~85.7%";
    assert_eq!(session.draw(76, 17), expected);
}

#[test]
fn details_have_all_metrics_and_other_paths() {
    let mut main = Dataset::new();
    main.expert = true;
    main.total_size = 4 << 40;
    main.fs_path = b"/mnt".to_vec();
    for (number, paths) in [(1, &["a", "b", "a very long name/x"][..]), (2, &["a"]), (3, &["c"]), (4, &["a"]), (5, &["a"])] {
        sample(&mut main, "\0DATA", paths, number, &[]);
    }
    let mut session = Session { browser: Browser::new(Vec::new()), data: Datasets { main, baseline: None, live: None } };
    session.browser.refresh(&session.data);
    session.press("Right Right m");
    let expected = " btdu v0.7.2 @ /mnt                                          [IMPORT]
═══ Details: a ═══════════════════════════════════════════════════════
            │         Size         │ Samples
────────────┼──────────────────────┼────────
Represented │ ~2.945 TB ±1.294 TB  │ 4
Distributed │ ~2.614 TB            │ 3.333
Exclusive   │ ~2.448 TB ±1.433 TB  │ 3
Shared      │ ~2.945 TB            │ 4

Full path: /mnt/a
Average query duration: 0.0000007 seconds
Unique sharing groups: 2

Shares data with:

       Path        │  %   │  Shared   │ Samples
───────────────────┼──────┼───────────┼────────
a                  │ 100% │ ~3.518 TB │       4
a very long name/x │  25% │ ~879.6 GB │       1
b                  │  25% │ ~879.6 GB │       1

Latest offsets (represented samples):

n  │ Physical │ Logical
───┼──────────┼────────
#3 │    -     │       5
#2 │    -     │       4
#1 │    -     │       2
   │          │  • • •
 Samples: 5  Resolution: ~879.6 GB  Size metric: represented  Sharing…";
    assert_eq!(session.draw(70, 30), expected);

    // Nothing else uses the data of 4 of the 5 samples
    session.press("q Space Space Space");
    let screen = session.draw(80, 24);
    assert!(screen.starts_with(" ~2.945 TB (±1.294 TB) in 3 marked items"), "{screen}");
}

#[test]
fn places_can_be_forgotten() {
    let mut session = Session::new(&[("d/a", 1), ("d/b", 1), ("d/c", 3)], None);
    let mut deleted = PathSet::default();
    deleted.insert([&b"d"[..], b"c"]);
    session.data.main.evict(&deleted, &[]);
    session.browser.refresh(&session.data);
    session.press("Down Right i");
    let expected = "
n  │ Physical │ Logical
───┼──────────┼────────
#1 │    -     │       ?
#0 │    -     │       ?
";
    let screen = session.draw(70, 30);
    assert!(screen.contains(expected), "{screen}");
}

#[test]
fn paging_shows_every_line() {
    let mut session = Session::new(&FILES, None);
    session.press("?");
    let is_text = |line: &&str| line.contains("·") || line.contains("http");
    let all = session.draw(80, 100);
    let mut seen = HashSet::new();
    for _ in 0..all.lines().count() {
        seen.extend(session.draw(80, 8).lines().map(str::to_string));
        session.press("PageDown");
    }
    for line in all.lines().filter(is_text) {
        assert!(seen.contains(line), "{line}");
    }
}

/// Makes the main dataset one that is being sampled.
fn live(session: &mut Session) -> &mut Live {
    session.data.live.insert(Live { is_paused: false, is_auto_mounted: false, disk_map: DiskMap::new() })
}

#[test]
fn sampling_can_be_paused_and_restarted() {
    let mut session = Session::new(&FILES, None);
    session.press("p");
    assert_eq!(session.message(), "Viewing an imported file, cannot pause / unpause");
    live(&mut session);
    assert_eq!(session.press("p"), Some(Request::TogglePause));
    assert_eq!(session.press("R"), None);
    assert!(session.draw(100, 24).contains("Restart sampling? Collected samples will be cleared"));
    assert_eq!(session.press("Y"), Some(Request::Restart));
    assert_eq!(session.press("Y"), None);
    for key in ["y", "n", "Esc", "p"] {
        session.press("R");
        assert_eq!(session.press(key), None);
        assert_eq!(session.message(), "Sampling restart cancelled.");
    }
    assert_eq!(session.press("Y"), None);

    // The filesystem of an import may not be there any more
    let mut session = Session::new(&FILES, None);
    session.data.main.fs_path = b"/nonexistent/btdu-test".to_vec();
    assert_eq!(session.press("R"), None);
    assert!(session.message().starts_with("Cannot start live sampling: Can't open '/nonexistent/btdu-test'"));
    assert_eq!(session.press("Y"), None);
}

#[test]
fn a_filesystem_that_btdu_mounted_does_not_have_paths() {
    let mut session = Session::new(&[("a", 1)], None);
    live(&mut session).is_auto_mounted = true;
    session.press("y");
    assert_eq!(session.message(), "Clipboard copy not available in auto-mount mode");
    session.press("Right");
    assert!(!session.draw(80, 24).contains("Full path"));
    live(&mut session);
    assert!(session.draw(80, 24).contains("Full path: /mnt/a"));
}

#[test]
fn the_root_has_a_map_of_the_disk() {
    let mut session = Session::new(&FILES, None);
    let live = live(&mut session);
    live.is_paused = true;
    // For each of the first cells of the map: a category and the number of groups
    use Category::*;
    let cells = [
        (Data, 1), (Data, 2), (Data, 3), (Data, 4), (Data, 5), (Metadata, 9), (System, 1), (Unallocated, 1), (Slack, 1),
        (Unused, 1), (Unreachable, 1), (Error, 1), (Orphan, 1), (Data, 0),
    ];
    for (cell, (category, groups)) in cells.into_iter().enumerate() {
        for number in 0..groups.max(1) {
            live.disk_map.add(cell * SECTORS / (32 * 16), category, number < groups);
        }
    }
    session.press("i");
    let screen = session.draw(40, 30);
    let lines: Vec<_> = screen.lines().collect();
    assert_eq!(lines[0], " btdu v0.7.2 @ /mnt            [PAUSED]");
    assert_eq!(lines[4..6], ["Disk map:", "░▒▓██MYUSXREO░??????????????????"]);
    assert!(lines[6..21].iter().all(|line| *line == "?".repeat(32)));
    assert_eq!(lines[22], "█▓▒░=density ?=unknown U=unallocated");
}

#[test]
fn some_items_cannot_be_deleted() {
    let mut session = Session::new(&[("\0ERROR/x", 1)], None);
    session.press("d");
    assert_eq!(session.message(), "Cannot delete special node <ERROR>.");
    session.press("D");
    assert_eq!(session.message(), "No marks");
    session.press("Space D");
    assert_eq!(session.message(), "Cannot delete special node <ERROR>.");
    assert_eq!(session.state(), "/: >+\0ERROR");

    let mut session = Session::new(&[("a", 1)], None);
    session.press("d");
    assert_eq!(session.message(), "Cannot delete: the export doesn't say which filesystem it is from");
    session.data.main.fs_id[0] = 1;
    session.data.main.fs_path = b"/nonexistent/btdu-test".to_vec();
    session.press("d");
    assert!(session.message().starts_with("Cannot delete: Can't open '/nonexistent/btdu-test': "), "{}", session.message());
    let mut session = Session::new(&[], None);
    session.press("d");
    assert_eq!(session.message(), "Nothing to delete.");
    let mut session = Session::new(&[("b", 1)], Some(&[("a", 1)]));
    session.press("Home d");
    assert_eq!((session.state().as_str(), session.message()), ("/: >a b", "Cannot delete an item without samples"));
}

#[test]
fn files_are_deleted_once_the_user_agrees() {
    let files = Files::new(&["b/x", "b/y/1", "b/y/2", "b/new", "a", "c"]);
    let mut session = Session::new(&[], None);
    let main = &mut session.data.main;
    main.fs_path = files.0.as_os_str().as_bytes().to_vec();
    main.expert = true;
    for (file, samples) in FILES {
        for number in 0..samples {
            sample(main, "", &[file], number, &[]);
        }
    }
    session.browser.refresh(&session.data);
    let path = files.0.to_str().unwrap();
    let plan = || files.plan(vec![target("b", &["b/y/2"]), target("c", &[])]).unwrap();
    let ask_with = |session: &mut Session, freed| {
        session.browser.popup = Some(Popup::Delete { plan: plan(), freed, success: "Deleted.".to_string() });
    };
    let ask = |session: &mut Session| ask_with(session, None);
    ask_with(&mut session, Some(Estimate::new(100.0, 0.0)));
    let screen = session.draw(150, 40);
    assert!(screen.contains("btdu doesn't have samples of data that this would free."), "{screen}");
    ask_with(&mut session, Some(Estimate { low: 1000.0, center: 2500.0, high: 5000.0 }));
    let screen = session.draw(150, 40);
    for text in [
        format!("- {path}/b/ "), format!("  - except {path}/b/y/2 "), format!("- {path}/c "),
        "Warning: This will delete all other files in the directories above,".to_string(),
        "This will free ~2.500 KB (±2.000 KB).".to_string(), "Press [⇧ Shift]+[Y] to confirm,".to_string(),
    ] {
        assert!(screen.contains(&text), "{text}:\n{screen}");
    }
    session.press("y");
    assert_eq!((session.message(), files.list().len()), ("Delete operation cancelled.", 8));

    // An answer counts only if the question is on the screen
    ask(&mut session);
    session.press("Y");
    assert_eq!((session.message(), files.list().len()), ("Delete operation cancelled.", 8));
    ask(&mut session);
    assert!(session.draw(60, 10).starts_with("Window too small\n"));
    session.press("Y");
    assert_eq!((session.message(), files.list().len()), ("Delete operation cancelled.", 8));

    ask(&mut session);
    session.draw(150, 40);
    session.press("Y");
    assert!(session.browser.is_deleting());
    session.draw(150, 40);
    while !session.browser.finish_deletion(&mut session.data) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!((session.message(), session.browser.is_deleting()), ("Deleted.", false));
    assert_eq!(Vec::from_iter(files.list()), ["a", "b", "b/y", "b/y/2"]);
    assert_eq!(session.state(), "/: \0DELETED >a b");
    session.press("End Right Right");
    assert_eq!(session.state(), "/b/y: >2");
    assert_eq!(session.data.main.total_samples(), 14);
}

#[test]
fn a_question_about_many_files_fits_on_the_screen() {
    let names: Vec<_> = (0..40).map(|number| format!("{number:02}")).collect();
    let files = Files::new(&names.iter().map(|name| &name[..]).chain(["directory/"]).collect::<Vec<_>>());
    let samples: Vec<_> = names.iter().map(|name| (&name[..], 1)).collect();
    let mut session = Session::new(&samples, None);
    session.data.main.expert = true;
    for height in [18, 24, 50] {
        for count in [1, 2, 3, 10, 40] {
            let targets = names[..count].iter().map(|name| target(name, &[])).chain([target("directory", &[])]);
            let plan = files.plan(targets.collect()).unwrap();
            session.browser.popup = Some(Popup::Delete { plan, freed: Some(Estimate::exact(1.0)), success: String::new() });
            let screen = session.draw(80, height);
            assert!(screen.contains("to confirm"), "{screen}");
            let shown = screen.matches("║  - /mnt/").count();
            let hidden = screen.split_once("║  - (and ").map_or(0, |(_, rest)| rest[..2].trim().parse().unwrap());
            assert_eq!(shown + hidden, count + 1, "{screen}");
            assert!(shown == count + 1 || shown as i32 >= height - 17, "{screen}");
        }
    }
}

#[test]
fn messages_disappear() {
    let mut session = Session::new(&FILES, None);
    assert_eq!(session.browser.message_end(), None);
    session.press("s");
    let end = session.browser.message_end().unwrap();
    assert!(end > Instant::now() && end < Instant::now() + Duration::from_secs(5));
    assert!(session.draw(80, 24).contains("Sorting by size"));
    session.browser.message.as_mut().unwrap().1 = Instant::now();
    assert!(!session.draw(80, 24).contains("Sorting by size"));
    assert_eq!(session.browser.message_end(), None);

    session.browser.show_message("First:\n\n    second");
    let screen = session.draw(80, 24);
    let lines: Vec<_> = screen.lines().filter_map(|line| line.find(['╭', '│', '╰']).map(|start| &line[start..])).collect();
    assert_eq!(lines, ["╭────────────╮", "│ First:     │", "│            │", "│     second │", "╰────────────╯"]);
}
