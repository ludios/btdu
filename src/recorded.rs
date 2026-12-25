//! Compares what btdu prints, exports and draws for an example with the files in `recorded/`.
//!
//! When these were first recorded, the original btdu, which is written in D, gave the same output
//! for this example. `RECORD=1 cargo test recorded` replaces them; then look at `git diff`.

use std::path::PathBuf;
use std::{env, fs};

use crate::browser::Browser;
use crate::browser::tests::Session;
use crate::comparison::Datasets;
use crate::wand::{Grid, Style, Wand};
use crate::{binary, import, json, text};

fn file(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("recorded").join(name)
}

/// Compares an output with a recording, or replaces the recording.
fn check(name: &str, output: &[u8]) {
    let path = file(name);
    if env::var_os("RECORD").is_some() {
        return fs::write(path, output).unwrap();
    }
    let recorded = fs::read(path).unwrap();
    let is_newline = |&byte: &u8| byte == b'\n';
    for (index, (old, new)) in recorded.split(is_newline).zip(output.split(is_newline)).enumerate() {
        let print = String::from_utf8_lossy;
        assert!(old == new, "line {} of recorded/{name} was\n{}\nand now it is\n{}", index + 1, print(old), print(new));
    }
    assert_eq!(recorded.len(), output.len(), "the length of recorded/{name}");
}

/// Reads the example. `compare` is whether to read its baseline too.
fn example(expert: bool, compare: bool) -> Datasets {
    let baseline = compare.then(|| import(&file("baseline.btdu"), expert).unwrap());
    Datasets { main: import(&file("example.btdu"), expert).unwrap(), baseline, live: None }
}

fn check_exports() {
    for (name, expert) in [("basic", false), ("expert", true)] {
        let data = example(expert, false);
        let mut out = Vec::new();
        text::write_tree(&data, &mut out).unwrap();
        check(&format!("{name}.txt"), &out);

        let mut out = Vec::new();
        json::write(&data.main, expert, &mut out).unwrap();
        // One item per line, so that differences are easier to find
        let mut lines = Vec::new();
        for (index, &byte) in out.iter().enumerate() {
            if out[index..].starts_with(b"{\"name\":") {
                lines.push(b'\n');
            }
            lines.push(byte);
        }
        check(&format!("{name}.json.txt"), &lines);
    }
    let mut out = Vec::new();
    text::write_tree(&example(false, true), &mut out).unwrap();
    check("compare.txt", &out);

    let data = example(true, false);
    let mut out = Vec::new();
    text::write_du(&data.main, 512, &mut out).unwrap();
    check("du.txt", &out);
    let mut out = Vec::new();
    binary::write(&data.main, &mut out).unwrap();
    check("example.btdu", &out);
}

/// Prints a line of the screen. `{b}`, `{d}` and `{r}` start bold, dim and reversed text, and `{}`
/// normal text.
fn print_line(grid: &Grid, y: i32) -> String {
    let mut out = String::new();
    let mut last = Style::default();
    for cell in grid.line(y).iter().filter(|cell| cell.width > 0) {
        if cell.style != last {
            let Style { bold, dim, reverse } = cell.style;
            let names = [(bold, 'b'), (dim, 'd'), (reverse, 'r')].into_iter().filter(|name| name.0).map(|name| name.1);
            out += &format!("{{{}}}", names.collect::<String>());
            last = cell.style;
        }
        cell.print(&mut out);
    }
    out.trim_end().to_string()
}

/// Presses keys, and prints for each one the lines of the screen that it changed.
fn play(data: Datasets, width: i32, height: i32, keys: &str) -> String {
    let mut out = String::new();
    let mut session = Session { browser: Browser::new(Vec::new()), data };
    session.browser.refresh(&session.data);
    let mut shown = Vec::new();
    for key in [""].into_iter().chain(keys.split_whitespace()) {
        session.press(key);
        session.finish_rebuild();
        let mut grid = Grid::new(width, height);
        session.browser.draw(&session.data, &mut Wand::new(&mut grid));
        let screen: Vec<_> = (0..height).map(|y| print_line(&grid, y)).collect();
        out += &format!("--- {key}\n");
        for (y, line) in screen.iter().enumerate().filter(|&(y, line)| shown.get(y) != Some(line)) {
            out += &format!("{y:2} {line}\n");
        }
        shown = screen;
    }
    out
}

fn check_screens() {
    let sessions = [
        ("basic", (80, 24), "Right i Down End Home q Right Down Down Enter Down Down Enter i Left Left n n s T t \
                             g g g g Tab Down Tab ? PageDown Esc Left Left Left Down Enter i O q"),
        ("expert", (120, 40), "Right Right Down i q m Down m Down m m M Down Space Enter Space * M Esc Left Left \
                               Right Right Down Down Right Down I I P P Down i Down Down End"),
        ("compare", (100, 30), "Right Right c c i Down Down q Right Down i Left Left Down Down Right Down Space P \
                                i Left m m m M i"),
        ("narrow", (40, 17), "Right Right i Down PageDown End q Right Right i End Left ? End"),
    ];
    for (name, (width, height), keys) in sessions {
        let data = example(name != "basic", name == "compare");
        check(&format!("screens-{name}.txt"), play(data, width, height, keys).as_bytes());
    }
}

// This is one test because it can replace the example that both parts read
#[test]
fn recorded_output_stays() {
    check_exports();
    check_screens();
}
