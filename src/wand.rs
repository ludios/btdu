//! Draws text on a grid of characters: in windows, wrapped, shortened, aligned, and in tables.

use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Style {
    pub bold:    bool,
    pub dim:     bool,
    pub reverse: bool,
}

/// What one column of one line shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    /// The character. Its marks, such as accents, are in `marks`. Without a meaning if `width` is 0.
    character: char,
    marks: String,
    /// How many columns the character takes. 0 if it is one that starts further left.
    pub width: u8,
    pub style: Style,
}

impl Cell {
    /// A character that takes one column.
    fn narrow(character: char, style: Style) -> Cell {
        Cell { character, marks: String::new(), width: 1, style }
    }

    /// Splits `text` into cells. Characters that a terminal could take for a command become `?`.
    fn split(text: &str, style: Style) -> impl Iterator<Item = Cell> {
        let mut rest = text.chars().peekable();
        std::iter::from_fn(move || {
            // Marks at the start don't have a character that they could belong to
            while rest.next_if(|c| c.width() == Some(0)).is_some() {}
            let character = rest.next()?;
            let Some(width) = character.width() else {
                return Some(Cell::narrow('?', style));
            };
            let marks = std::iter::from_fn(|| rest.next_if(|c| c.width() == Some(0))).collect();
            Some(Cell { character, marks, width: width as u8, style })
        })
    }

    /// Appends the text to print. The cell must not be the rest of a wide character.
    pub fn print(&self, out: &mut String) {
        out.push(self.character);
        out.push_str(&self.marks);
    }

    /// Whether this is `character` without marks.
    fn is(&self, character: char) -> bool {
        self.width > 0 && self.character == character && self.marks.is_empty()
    }
}

/// What a whole terminal shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub width:  i32,
    pub height: i32,
    cells: Vec<Cell>,
}

impl Grid {
    pub fn new(width: i32, height: i32) -> Grid {
        let cells = vec![Cell::narrow(' ', Style::default()); (width * height) as usize];
        Grid { width, height, cells }
    }

    /// The cells of a line.
    pub fn line(&self, y: i32) -> &[Cell] {
        let start = (y * self.width) as usize;
        &self.cells[start..start + self.width as usize]
    }

    fn line_mut(&mut self, y: i32) -> &mut [Cell] {
        let start = (y * self.width) as usize;
        &mut self.cells[start..start + self.width as usize]
    }

    /// Puts a character on the grid. All of it must be inside.
    fn put(&mut self, x: i32, y: i32, cell: Cell) {
        let line = self.line_mut(y);
        let x = x as usize;
        let end = x + usize::from(cell.width);
        // A wide character disappears if any part of it is overwritten
        let blank = Cell::narrow(' ', Style::default());
        let start = line[..=x].iter().rposition(|cell| cell.width > 0).expect("a line starts with a character");
        line[start..x].fill(blank.clone());
        let rest = line[end..].iter().take_while(|cell| cell.width == 0).count();
        line[end..end + rest].fill(blank);

        line[x..end].fill(Cell { width: 0, ..cell.clone() });
        line[x] = cell;
    }
}

/// What to do with text that is too long for the line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Overflow {
    /// The caller makes sure that this doesn't happen.
    Never,
    Hide,
    /// Hide it, and end the line with an ellipsis.
    Ellipsis,
    /// Continue on the next line.
    Wrap,
    /// Continue on the next line with the word that doesn't fit.
    WrapWords,
    /// Continue on the next line with the part of the path that doesn't fit.
    WrapPath,
}

#[derive(Clone, Copy)]
struct Area {
    left:   i32,
    top:    i32,
    /// The column after the last.
    right:  i32,
    /// The line after the last.
    bottom: i32,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Alignment {
    Left,
    Center,
    Right,
}

/// Writes text in a window. Coordinates are relative to the top left corner of the window.
pub struct Wand<'a> {
    grid: &'a mut Grid,
    /// The window on the grid. It can be partly outside of what is visible.
    window: Area,
    /// Where writing has an effect: the part of the window that is in all windows around it.
    visible: Area,

    /// Where the next character goes. Text can start left of the window, or above it.
    pub x: i32,
    pub y: i32,
    /// Where the next line starts.
    margin: i32,
    /// The rightmost column that was reached, plus one.
    max_x: i32,
    /// Where the last character was after which a line can be broken.
    last_break: Option<(i32, i32)>,
    /// How many columns the last character took.
    last_width: i32,

    pub x_overflow: Overflow,
    pub style: Style,
}

impl Wand<'_> {
    /// A wand for all of `grid`.
    pub fn new(grid: &mut Grid) -> Wand<'_> {
        let window = Area { left: 0, top: 0, right: grid.width, bottom: grid.height };
        Wand {
            grid,
            window,
            visible: window,
            x: 0,
            y: 0,
            margin: 0,
            max_x: 0,
            last_break: None,
            last_width: 0,
            x_overflow: Overflow::Never,
            style: Style::default(),
        }
    }

    pub fn width(&self) -> i32 {
        self.window.right - self.window.left
    }

    pub fn height(&self) -> i32 {
        self.window.bottom - self.window.top
    }

    /// A wand for a part of this window, with the same style.
    pub fn window(&mut self, x: i32, y: i32, width: i32, height: i32) -> Wand<'_> {
        let left = self.window.left + x;
        let top  = self.window.top + y;
        let window = Area { left, top, right: left + width, bottom: top + height };
        let visible = Area {
            left:   self.visible.left.max(window.left),
            top:    self.visible.top.max(window.top),
            right:  self.visible.right.min(window.right),
            bottom: self.visible.bottom.min(window.bottom),
        };
        Wand {
            grid: self.grid,
            window,
            visible,
            x: 0,
            y: 0,
            margin: 0,
            max_x: 0,
            last_break: None,
            last_width: 0,
            x_overflow: self.x_overflow,
            style: self.style,
        }
    }

    /// A wand for the same window, but for text that starts at `x` and `y`, for example above it.
    pub fn scrolled(&mut self, x: i32, y: i32) -> Wand<'_> {
        let mut wand = self.window(0, 0, self.width(), self.height());
        wand.x = x;
        wand.y = y;
        wand.margin = x;
        wand.max_x = x;
        wand
    }

    fn is_visible(&self, x: i32, y: i32) -> bool {
        let x = x + self.window.left;
        let y = y + self.window.top;
        x >= self.visible.left && x < self.visible.right && y >= self.visible.top && y < self.visible.bottom
    }

    /// Puts a character on the grid, if the place is visible. If only a part of a wide character is
    /// visible, there will be a space.
    fn poke(&mut self, x: i32, y: i32, cell: Cell) {
        let left = self.window.left;
        let top  = self.window.top;
        let mut columns = x..x + i32::from(cell.width);
        if columns.clone().all(|x| self.is_visible(x, y)) {
            self.grid.put(x + left, y + top, cell);
        } else if let Some(x) = columns.find(|&x| self.is_visible(x, y)) {
            self.grid.put(x + left, y + top, Cell::narrow(' ', cell.style));
        }
    }

    /// The cell at a visible place.
    fn peek(&self, x: i32, y: i32) -> &Cell {
        &self.grid.line(y + self.window.top)[(x + self.window.left) as usize]
    }

    /// Starts a new line because this one doesn't have room for a character with `next_width`
    /// columns, and moves the start of an unfinished word to it.
    fn wrap(&mut self, next_width: i32) {
        let Wand { x: end, y, last_break, last_width, .. } = *self;
        self.max_x = self.max_x.max(self.width());
        self.end_line();

        // Hyphenate a word that is longer than a line, but not next to wide characters, where most
        // languages don't do that
        let mut start = end;
        let mut replacement = Cell::narrow(' ', self.style);
        if let Some((last_break, _)) = last_break.filter(|&(_, line)| line == y) {
            start = last_break + 1;
        } else if next_width == 1 && last_width == 1 && end - self.margin >= 2 {
            start = end - 1;
            replacement = Cell::narrow('‐', self.style);
        }
        while start < end {
            // What is written outside of the visible part is lost. Only the length matters: when the
            // next line is the first visible one, a marker for text further up covers it
            let mut moved = Cell::narrow('•', self.style);
            if self.is_visible(start, y) {
                moved = self.peek(start, y).clone();
                self.poke(start, y, replacement.clone());
            }
            start += i32::from(moved.width.max(1));
            self.put(moved);
        }
    }

    /// Writes one character, or, if there isn't room for it, does what `x_overflow` says.
    fn put(&mut self, cell: Cell) {
        let width = i32::from(cell.width);
        let is_break = cell.is(if self.x_overflow == Overflow::WrapPath { '/' } else { ' ' });
        while self.x + width > self.width() && self.margin + width <= self.width() {
            match self.x_overflow {
                Overflow::Never => {
                    debug_assert!(false, "text is wider than its window");
                    break;
                }
                Overflow::Hide => break,
                Overflow::Ellipsis => {
                    if self.x <= self.width() {
                        self.poke(self.width() - 1, self.y, Cell::narrow('…', self.style));
                    }
                    self.x += width;
                    self.max_x = self.max_x.max(self.x);
                    return;
                }
                Overflow::Wrap => self.end_line(),
                Overflow::WrapWords if is_break => {
                    // The end of the line is enough of a space
                    self.last_break = Some((self.x, self.y));
                    return;
                }
                Overflow::WrapWords | Overflow::WrapPath => self.wrap(width),
            }
        }

        if is_break {
            self.last_break = Some((self.x, self.y));
        }
        self.poke(self.x, self.y, cell);
        self.x += width;
        self.max_x = self.max_x.max(self.x);
        self.last_width = width;
    }

    /// Writes text on one line, unless it is wrapped.
    pub fn write(&mut self, text: &str) {
        for cell in Cell::split(text, self.style) {
            self.put(cell);
        }
    }

    /// Writes lines of text, each of which ends its line.
    pub fn write_lines(&mut self, text: &str) {
        for line in text.lines() {
            self.write(line);
            self.end_line();
        }
    }

    pub fn write_bold(&mut self, text: &str) {
        let style = self.style;
        self.style.bold = true;
        self.write(text);
        self.style = style;
    }

    /// Writes text in which `*…*` is bold, `[…]` is a key to press, and a newline ends the line.
    pub fn write_markup(&mut self, text: &str) {
        let mut rest = text;
        while let Some(position) = rest.find(['*', '[', '\n']) {
            self.write(&rest[..position]);
            let (sign, after) = rest[position..].split_at(1);
            rest = after;
            if sign == "\n" {
                self.end_line();
            } else if let Some((marked, after)) = after.split_once(if sign == "*" { '*' } else { ']' }) {
                rest = after;
                let style = self.style;
                if sign == "*" {
                    self.write_bold(marked);
                } else {
                    self.style.reverse = true;
                    self.write("[");
                    self.write_bold(marked);
                    self.write("]");
                }
                self.style = style;
            } else {
                self.write(sign);
            }
        }
        self.write(rest);
    }

    /// Fills the rest of the line, and goes to the start of the next one.
    pub fn end_line_with(&mut self, filler: char) {
        let max_x = self.max_x;
        if (self.visible.top..self.visible.bottom).contains(&(self.y + self.window.top)) {
            while self.x + self.window.left < self.visible.right {
                self.put(Cell::narrow(filler, self.style));
            }
        }
        self.max_x = max_x;
        self.x = self.margin;
        self.y += 1;
    }

    pub fn end_line(&mut self) {
        self.end_line_with(' ');
    }

    /// Ends the line unless nothing is on it.
    pub fn finish_line(&mut self) {
        if self.x != self.margin {
            self.end_line();
        }
    }

    /// Fills the window with spaces.
    pub fn erase(&mut self) {
        for y in self.visible.top..self.visible.bottom {
            for x in self.visible.left..self.visible.right {
                self.grid.put(x, y, Cell::narrow(' ', Style::default()));
            }
        }
    }

    /// How many columns and lines `draw` needs for what it writes, if lines are as long as here.
    pub fn measure(&mut self, draw: impl FnOnce(&mut Wand)) -> (i32, i32) {
        let margin = self.margin;
        let mut wand = self.scrolled(margin, 0);
        wand.visible.bottom = wand.visible.top;
        draw(&mut wand);
        wand.finish_line();
        wand.content_size(0)
    }

    /// How many columns and lines the text needed that was written since the line `start_y`.
    pub fn content_size(&self, start_y: i32) -> (i32, i32) {
        (self.max_x - self.margin, self.y - start_y)
    }

    /// Writes a table with a line below its first row.
    ///
    /// `write_cell` gets the column and the row, and writes on one line.
    pub fn write_table(
        &mut self,
        columns: usize,
        rows: usize,
        write_cell: impl Fn(&mut Wand, usize, usize),
        alignment: impl Fn(usize, usize) -> Alignment,
    ) {
        /// More than any text needs.
        const WIDE: i32 = 1 << 24;
        let rule = self.y + 1;
        let top = self.y;
        let row_y = |row: usize| top + row as i32 + i32::from(row > 0);
        let mut x = self.x;
        for column in 0..columns {
            if column > 0 {
                for row in 0..rows {
                    self.window(x, row_y(row), 3, 1).write(" │ ");
                }
                self.window(x, rule, 3, 1).write("─┼─");
                x += 3;
            }
            let width = (0..rows)
                .map(|row| self.window(x, row_y(row), WIDE, 1).measure(|wand| write_cell(wand, column, row)).0)
                .max()
                .unwrap_or(0);
            for row in 0..rows {
                let mut cell = self.window(x, row_y(row), width, 1);
                let spare = width - cell.measure(|wand| write_cell(wand, column, row)).0;
                cell.x += match alignment(column, row) {
                    Alignment::Left   => 0,
                    Alignment::Center => spare / 2,
                    Alignment::Right  => spare,
                };
                write_cell(&mut cell, column, row);
            }
            self.window(x, rule, width, 1).end_line_with('─');
            x += width;
        }
        self.max_x = self.max_x.max(x);
        self.y += rows as i32 + 1;
    }

    /// Fills this window, which has one line, with `text`, and leaves out the middle if it is too
    /// long.
    pub fn write_without_middle(&mut self, text: &str) {
        self.x_overflow = Overflow::Hide;
        self.write(text);
        let text_width = self.x;
        let width = self.width();
        self.end_line();
        if text_width > width {
            let left  = (width - 1) / 2;
            let right = width - 1 - left;
            self.window(left, 0, 1, 1).write("…");
            let mut end = self.window(left + 1, 0, right, 1);
            end.x -= text_width - right;
            end.write(text);
        }
    }
}

/// How many columns `text` needs.
pub fn text_width(text: &str) -> i32 {
    Cell::split(text, Style::default()).map(|cell| i32::from(cell.width)).sum()
}

/// Leaves out the start of `text` if it needs more than `width` columns.
pub fn without_start(text: &str, width: i32) -> String {
    let mut hidden = text_width(text) - width;
    let mut out = String::new();
    if hidden > 0 {
        out.push('…');
        hidden += 1;
    }
    for cell in Cell::split(text, Style::default()) {
        if hidden <= 0 {
            cell.print(&mut out);
        }
        hidden -= i32::from(cell.width);
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn the_start_of_a_text_can_be_left_out() {
        assert_eq!(without_start("abcde", 5), "abcde");
        assert_eq!(without_start("abcde", 4), "…cde");
        assert_eq!(without_start("日本e\u{301}x", 6), "日本e\u{301}x");
        assert_eq!(without_start("日本e\u{301}x", 5), "…本e\u{301}x");
        assert_eq!(without_start("日本e\u{301}x", 4), "…e\u{301}x");
    }

    /// Draws on a grid, and returns its lines without spaces at the end.
    pub fn drawn(width: i32, height: i32, draw: impl FnOnce(&mut Wand)) -> Vec<String> {
        let mut grid = Grid::new(width, height);
        draw(&mut Wand::new(&mut grid));
        let line = |y| {
            let mut text = String::new();
            grid.line(y).iter().filter(|cell| cell.width > 0).for_each(|cell| cell.print(&mut text));
            text.trim_end().to_string()
        };
        (0..height).map(line).collect()
    }

    fn write_with(overflow: Overflow, text: &str) -> impl FnOnce(&mut Wand) {
        move |wand| {
            wand.x_overflow = overflow;
            wand.write(text);
        }
    }

    #[test]
    fn long_text_is_hidden_shortened_or_wrapped() {
        assert_eq!(drawn(5, 2, write_with(Overflow::Hide,      "abcdefg")),        ["abcde", ""]);
        assert_eq!(drawn(5, 2, write_with(Overflow::Ellipsis,  "abcdefg")),        ["abcd…", ""]);
        assert_eq!(drawn(5, 2, write_with(Overflow::Ellipsis,  "abcde")),          ["abcde", ""]);
        assert_eq!(drawn(5, 2, write_with(Overflow::Wrap,      "ab cdefg")),       ["ab cd", "efg"]);
        assert_eq!(drawn(5, 3, write_with(Overflow::WrapWords, "ab cdef hi")),     ["ab", "cdef", "hi"]);
        assert_eq!(drawn(5, 3, write_with(Overflow::WrapWords, "ab cdefg hi")),    ["ab", "cdefg", "hi"]);
        assert_eq!(drawn(5, 3, write_with(Overflow::WrapWords, "ab cdefg  hi")),   ["ab", "cdefg", "hi"]);
        assert_eq!(drawn(5, 2, write_with(Overflow::WrapWords, "abcde ")),         ["abcde", ""]);
        assert_eq!(drawn(5, 3, write_with(Overflow::WrapWords, "abcdefghi")),      ["abcd‐", "efghi", ""]);
        assert_eq!(drawn(5, 3, write_with(Overflow::WrapPath,  "/ab/c d/efg")),    ["/ab/", "c d/", "efg"]);
    }

    #[test]
    fn wide_characters_take_two_columns() {
        assert_eq!(drawn(5, 2, write_with(Overflow::Hide, "a日本語")), ["a日本", ""]);
        assert_eq!(drawn(5, 2, write_with(Overflow::WrapWords, "ab 日本")), ["ab", "日本"]);
        assert_eq!(text_width("e\u{301}日\x1b\u{200b}"), 4);
        // Overwriting one half removes the other
        assert_eq!(drawn(4, 1, |wand| { wand.write("日本"); wand.window(1, 0, 1, 1).write("x"); }), [" x本"]);
        assert_eq!(drawn(4, 1, |wand| { wand.write("日本"); wand.window(2, 0, 1, 1).write("x"); }), ["日x"]);
        // Half a character doesn't fit
        for (overflow, lines) in [
            (Overflow::Hide,      ["日", "", ""]),
            (Overflow::Ellipsis,  ["日…", "", ""]),
            (Overflow::Wrap,      ["日", "本x", "語"]),
            (Overflow::WrapWords, ["日", "本x", "語"]),
        ] {
            assert_eq!(drawn(3, 3, write_with(overflow, "日本x語")), lines, "{overflow:?}");
            // Nor in a window with something behind it
            let in_window = drawn(5, 3, |wand| {
                for y in 0..3 {
                    wand.window(0, y, 5, 1).write(".....");
                }
                let mut window = wand.window(1, 0, 3, 3);
                window.erase();
                write_with(overflow, "日本x語")(&mut window);
            });
            assert_eq!(in_window, lines.map(|line| format!(".{line}{}.", " ".repeat(3 - text_width(line) as usize))));
        }
        assert_eq!(drawn(1, 2, write_with(Overflow::Wrap, "日x")), ["", "x"]);
    }

    #[test]
    fn characters_that_control_the_terminal_are_replaced() {
        assert_eq!(drawn(9, 1, |wand| wand.write("a\x1b[2J\nb\u{9b}")), ["a?[2J?b?"]);
        assert_eq!(drawn(9, 1, |wand| wand.write("\u{301}e\u{301}\u{302}x")), ["e\u{301}\u{302}x"]);
    }

    #[test]
    fn markup_has_bold_text_keys_and_lines() {
        let mut grid = Grid::new(9, 2);
        Wand::new(&mut grid).write_markup("a*b*[c]\nd*e");
        let styles: Vec<_> = grid.line(0).iter().map(|cell| (cell.character, cell.style.bold, cell.style.reverse)).collect();
        let expected =
            [('a', false, false), ('b', true, false), ('[', false, true), ('c', true, true), (']', false, true)];
        assert_eq!(styles[..5], expected);
        assert!(grid.line(1)[0].is('d') && grid.line(1)[1].is('*') && grid.line(1)[2].is('e'));
    }

    #[test]
    fn windows_hide_what_is_outside() {
        let draw = |wand: &mut Wand| {
            wand.write("........");
            let mut outer = wand.window(1, 0, 4, 2);
            let mut inner = outer.window(2, 1, 9, 9);
            inner.x_overflow = Overflow::Hide;
            inner.write("abcdef");
            inner.end_line();
            inner.write("g");
        };
        assert_eq!(drawn(8, 3, draw), ["........", "   ab", ""]);
    }

    #[test]
    fn text_can_start_left_of_its_window() {
        for overflow in [Overflow::Hide, Overflow::Ellipsis, Overflow::Wrap, Overflow::WrapWords, Overflow::WrapPath] {
            for text in ["abcdefghijklmnopqrstuvw", "ab cd/ef/ghijk/lmno pq", "日本語日本語日 本語日本語", " a", "/"] {
                for x in -12..9 {
                    println!("{overflow:?} {text:?} {x}");
                    drawn(8, 4, |wand| {
                        let mut wand = wand.scrolled(x, 0);
                        wand.x_overflow = overflow;
                        wand.measure(|wand| wand.write(text));
                        wand.write(text);
                        wand.finish_line();
                        let mut window = wand.window(x, 0, 3, 1);
                        window.write(text);
                        window.end_line();
                    });
                }
            }
        }
    }

    #[test]
    fn measuring_does_not_draw() {
        let lines = drawn(5, 3, |wand| {
            wand.x_overflow = Overflow::WrapWords;
            assert_eq!(wand.measure(|wand| wand.write("ab cdefg hi")), (5, 3));
            assert_eq!(wand.measure(|wand| wand.write("ab cdefg ")), (5, 2));
            assert_eq!(wand.measure(|wand| wand.write_markup("ab\n")), (2, 1));
            assert_eq!(wand.measure(|wand| wand.window(0, 0, 2, 1).write("ab")), (0, 0));
            assert_eq!(wand.measure(|_| {}), (0, 0));
        });
        assert_eq!(lines, ["", "", ""]);
    }

    #[test]
    fn measuring_and_drawing_break_the_same_lines() {
        for overflow in [Overflow::Hide, Overflow::Ellipsis, Overflow::Wrap, Overflow::WrapWords, Overflow::WrapPath] {
            for text in ["abcdefghijklmno pq", "ab cde日", "日本語abcdef 日ab/cde/fghijk本", "a b c  日 e/f/", "日 本"] {
                for width in 1..12 {
                    drawn(width, 30, |wand| {
                        wand.x_overflow = overflow;
                        let measured = wand.measure(|wand| wand.write(text));
                        wand.write(text);
                        wand.finish_line();
                        assert_eq!(wand.content_size(0), measured, "{overflow:?} {text:?} {width}");
                    });
                }
            }
        }
        assert_eq!(drawn(7, 2, write_with(Overflow::WrapWords, "ab cde日")), ["ab", "cde日"]);
    }

    #[test]
    fn tables_have_aligned_columns() {
        let texts = [["Name", "n"], ["a", "10"], ["long name", "7"]];
        let lines = drawn(20, 5, |wand| {
            wand.write_table(2, 3, |wand, column, row| wand.write(texts[row][column]), |column, row| {
                match (row, column) {
                    (0, _) => Alignment::Center,
                    (_, 1) => Alignment::Right,
                    _      => Alignment::Left,
                }
            });
            assert_eq!((wand.x, wand.y), (0, 4));
        });
        assert_eq!(lines, ["  Name    │ n", "──────────┼───", "a         │ 10", "long name │  7", ""]);
    }

    #[test]
    fn the_middle_of_long_names_is_left_out() {
        assert_eq!(drawn(7, 1, |wand| wand.write_without_middle("abcdefg")), ["abcdefg"]);
        assert_eq!(drawn(7, 1, |wand| wand.write_without_middle("abcdefgh")), ["abc…fgh"]);
        assert_eq!(drawn(6, 1, |wand| wand.write_without_middle("abcdefgh")), ["ab…fgh"]);
        assert_eq!(drawn(7, 1, |wand| wand.write_without_middle("abcdefgh日本")), ["abc… 本"]);
    }
}
