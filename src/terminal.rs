//! Shows a grid of characters on the terminal, and reads keys.

use std::env;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::process::CommandExt;
use std::panic;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{SigSet, Signal, kill};
use nix::sys::termios::{LocalFlags, SetArg, Termios, cfmakeraw, tcgetattr, tcsetattr};
use nix::unistd::Pid;

use crate::signals::{Signals, interrupted};
use crate::wand::{Grid, Style, Wand};

/// Switches to a second screen without history, and hides the cursor.
const ENTER: &str = "\x1b[?1049h\x1b[?25l";
/// Undoes [`ENTER`]. Clears the screen first, because Linux's own terminal may have only one.
const LEAVE: &str = "\x1b[0m\x1b[H\x1b[2J\x1b[?25h\x1b[?1049l";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Char(char),
    /// A letter that was pressed together with Ctrl.
    Ctrl(char),
    Enter,
    Tab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    F1,
    /// Any other key.
    Other,
}

/// Takes the first key out of what the terminal sent.
///
/// Returns None if `input` is empty, or if it ends within the sequence of bytes that stands for a
/// key. An escape character alone is such a case too: only time tells whether more follows.
fn parse_key(input: &mut Vec<u8>) -> Option<Key> {
    let (key, length) = match input[..] {
        [] | [0x1b] | [0x1b, b'[' | b'O'] | [0x1b, b'[', b'['] => return None,
        // Linux without a graphical interface
        [0x1b, b'[', b'[', b'A', ..] => (Key::F1, 4),
        [0x1b, b'[', b'[', _, ..]    => (Key::Other, 4),
        [0x1b, b'[' | b'O', ref rest @ ..] => {
            let end = rest.iter().position(|byte| (0x40..=0x7e).contains(byte))?;
            let number = str::from_utf8(&rest[..end]).ok().and_then(|text| text.split(';').next()?.parse::<u32>().ok());
            let key = match (rest[end], number) {
                (b'A', _)                => Key::Up,
                (b'B', _)                => Key::Down,
                (b'C', _)                => Key::Right,
                (b'D', _)                => Key::Left,
                (b'H', _)                => Key::Home,
                (b'F', _)                => Key::End,
                (b'P', _)                => Key::F1,
                (b'~', Some(1 | 7))      => Key::Home,
                (b'~', Some(4 | 8))      => Key::End,
                (b'~', Some(5))          => Key::PageUp,
                (b'~', Some(6))          => Key::PageDown,
                (b'~', Some(11))         => Key::F1,
                _                        => Key::Other,
            };
            (key, 2 + end + 1)
        }
        [0x1b, ..]                 => (Key::Escape, 1),
        [b'\t', ..]                => (Key::Tab, 1),
        [b'\r' | b'\n', ..]        => (Key::Enter, 1),
        [byte @ 1..=26, ..]        => (Key::Ctrl(char::from(byte - 1 + b'a')), 1),
        [byte @ b' '..=b'~', ..]   => (Key::Char(char::from(byte)), 1),
        _                          => (Key::Other, 1),
    };
    input.drain(..length);
    Some(key)
}

/// The escape sequence that makes text after it look like `style`.
fn style_sequence(style: Style) -> String {
    let mut sequence = "\x1b[0".to_string();
    for (is_on, code) in [(style.bold, ";1"), (style.dim, ";2"), (style.reverse, ";7")] {
        if is_on {
            sequence += code;
        }
    }
    sequence + "m"
}

/// Returns what to send to a terminal that shows `old` so that it shows `new`, which has the same
/// size.
fn difference(old: &Grid, new: &Grid) -> String {
    let mut out = String::new();
    // Where the terminal writes next, if that is certain, and how that will look
    let mut position = None;
    let mut style = None;
    for y in 0..new.height {
        let old_line = old.line(y);
        let new_line = new.line(y);
        let mut x = 0;
        while x < new_line.len() {
            let cell = &new_line[x];
            let end = x + usize::from(cell.width);
            if old_line[x..end] != new_line[x..end] {
                if position != Some((x, y)) {
                    let _ = write!(out, "\x1b[{};{}H", y + 1, x + 1);
                }
                if style != Some(cell.style) {
                    out += &style_sequence(cell.style);
                    style = Some(cell.style);
                }
                let start = out.len();
                cell.print(&mut out);
                // Terminals disagree about the width of some characters
                position = out[start..].is_ascii().then_some((end, y));
            }
            x = end;
        }
    }
    out
}

/// A place that text was copied to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Clipboard {
    /// That of the graphical interface.
    System,
    /// That of the terminal, if it has one.
    Terminal,
}

/// Encodes bytes in base64.
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let bits = (0..3).fold(0, |bits, index| bits << 8 | usize::from(*chunk.get(index).unwrap_or(&0)));
        for index in 0..4 {
            let digit = char::from(DIGITS[bits >> (18 - 6 * index) & 63]);
            text.push(if index <= chunk.len() { digit } else { '=' });
        }
    }
    text
}

/// The terminal, while btdu's interface is on it. Dropping this gives the terminal back.
pub struct Terminal<'a> {
    input:  File,
    output: File,
    signals: &'a Signals,
    /// The settings that the terminal had before.
    settings: Termios,
    /// What the terminal shows. None if that isn't known.
    shown: Option<Grid>,
    /// What was read, but isn't a whole key yet.
    unread: Vec<u8>,
}

impl Terminal<'_> {
    /// Finds a terminal, and shows an empty screen on it.
    ///
    /// Standard input and output can be redirected, for example with `--export=-`.
    pub fn start(signals: &Signals) -> io::Result<Terminal<'_>> {
        let copy = |fd: BorrowedFd| Ok(File::from(fd.try_clone_to_owned()?));
        let controlling = || OpenOptions::new().read(true).write(true).open("/dev/tty");
        let input = if io::stdin().is_terminal() { copy(io::stdin().as_fd()) } else { controlling() }
            .map_err(|error| io::Error::new(error.kind(), format!("Can't find a terminal to read keys from: {error}")))?;
        let output = if io::stdout().is_terminal() {
            copy(io::stdout().as_fd())
        } else if io::stderr().is_terminal() {
            copy(io::stderr().as_fd())
        } else {
            controlling()
        }
        .map_err(|error| io::Error::new(error.kind(), format!("Can't find a terminal to draw on: {error}")))?;

        let settings = tcgetattr(&input)?;
        let mut terminal = Terminal { input, output, signals, settings, shown: None, unread: Vec::new() };
        terminal.restore_after_panic()?;
        terminal.enter()?;
        Ok(terminal)
    }

    /// Makes a panic give the terminal back before it prints its message, until this is dropped.
    fn restore_after_panic(&self) -> io::Result<()> {
        let input = self.input.try_clone()?;
        let output = self.output.try_clone()?;
        let settings = Mutex::new(self.settings.clone());
        let default = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            // There is no better way left to report an error than the message that follows
            let _ = (&output).write_all(LEAVE.as_bytes());
            if let Ok(settings) = settings.try_lock() {
                let _ = tcsetattr(&input, SetArg::TCSADRAIN, &settings);
            }
            default(info);
        }));
        Ok(())
    }

    /// Starts to read keys one by one, and to draw on a screen of our own.
    fn enter(&mut self) -> io::Result<()> {
        let mut settings = self.settings.clone();
        cfmakeraw(&mut settings);
        tcsetattr(&self.input, SetArg::TCSADRAIN, &settings)?;
        self.output.write_all(ENTER.as_bytes())?;
        self.shown = None;
        Ok(())
    }

    /// Undoes [`Self::enter`].
    fn leave(&mut self) -> io::Result<()> {
        let written = self.output.write_all(LEAVE.as_bytes());
        tcsetattr(&self.input, SetArg::TCSADRAIN, &self.settings)?;
        written
    }

    /// Becomes readable when keys were pressed.
    pub fn input(&self) -> BorrowedFd<'_> {
        self.input.as_fd()
    }

    /// The number of columns and lines.
    fn size(&self) -> io::Result<(i32, i32)> {
        nix::ioctl_read_bad!(get_window_size, nix::libc::TIOCGWINSZ, nix::libc::winsize);
        let mut size = MaybeUninit::<nix::libc::winsize>::zeroed();
        // SAFETY: the kernel writes a `winsize`, and all numbers are valid ones
        let size = unsafe {
            get_window_size(self.output.as_raw_fd(), size.as_mut_ptr())?;
            size.assume_init()
        };
        // A serial line doesn't know the size
        let or = |size, default| if size > 0 { i32::from(size) } else { default };
        Ok((or(size.ws_col, 80), or(size.ws_row, 24)))
    }

    /// Shows what `draw` draws, on an empty grid that is as large as the terminal.
    pub fn draw(&mut self, draw: impl FnOnce(&mut Wand)) -> io::Result<()> {
        let (width, height) = self.size()?;
        let mut grid = Grid::new(width, height);
        draw(&mut Wand::new(&mut grid));

        let mut out = String::new();
        let old = self.shown.take().filter(|old| (old.width, old.height) == (width, height)).unwrap_or_else(|| {
            out += "\x1b[0m\x1b[2J";
            Grid::new(width, height)
        });
        out += &difference(&old, &grid);
        self.output.write_all(out.as_bytes())?;
        self.shown = Some(grid);
        Ok(())
    }

    /// Makes the next [`Self::draw`] draw everything, in case something else wrote on the terminal.
    pub fn forget_screen(&mut self) {
        self.shown = None;
    }

    /// Returns a key that was already pressed, or None.
    pub fn read_key(&mut self) -> io::Result<Option<Key>> {
        /// How many milliseconds to wait for the rest of a key that takes several bytes.
        const PATIENCE: u8 = 50;
        loop {
            if let Some(key) = parse_key(&mut self.unread) {
                return Ok(Some(key));
            }
            let timeout = if self.unread.is_empty() { 0u8 } else { PATIENCE };
            let mut fds = [PollFd::new(self.input.as_fd(), PollFlags::POLLIN)];
            let is_ready = match poll(&mut fds, PollTimeout::from(timeout)) {
                Ok(count) => count > 0,
                Err(Errno::EINTR) => continue,
                Err(error) => return Err(error.into()),
            };
            if !is_ready {
                // It wasn't the start of a longer sequence. The bytes after it are keys of their own
                let is_escape = !self.unread.is_empty();
                self.unread.drain(..usize::from(is_escape));
                return Ok(is_escape.then_some(Key::Escape));
            }
            // Leave the keys after this one where a program finds them that is started now
            let mut buffer = [0; 1];
            let length = self.input.read(&mut buffer)?;
            if length == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the terminal is gone"));
            }
            self.unread.extend_from_slice(&buffer[..length]);
        }
    }

    pub fn beep(&mut self) -> io::Result<()> {
        self.output.write_all(b"\x07")
    }

    /// Stops this process and those that it started, as Ctrl+Z does in other programs.
    pub fn stop_process(&mut self) -> io::Result<()> {
        self.leave()?;
        // The terminal would send the signal to all of them too
        kill(Pid::from_raw(0), Signal::SIGTSTP)?;
        self.enter()
    }

    /// Lets `ask` talk with the user below the shell's prompt.
    pub fn suspend<R>(&mut self, ask: impl FnOnce(&mut Dialog) -> R) -> io::Result<R> {
        self.leave()?;
        let result = ask(&mut Dialog { terminal: self });
        self.enter()?;
        Ok(result)
    }

    /// Copies text with a program for the clipboard, or if there is none, asks the terminal to.
    pub fn copy(&mut self, text: &[u8]) -> io::Result<Clipboard> {
        let copy_with = |command: &[&str]| -> io::Result<bool> {
            let mut program = Command::new(command[0]);
            program.args(&command[1..]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
            // SAFETY: changing the mask is allowed between fork and exec
            unsafe { program.pre_exec(|| Ok(SigSet::empty().thread_set_mask()?)) };
            let mut child = program.spawn()?;
            let written = child.stdin.take().expect("it is a pipe").write_all(text);
            Ok(child.wait()?.success() && written.is_ok())
        };
        let commands: [(&str, &[&str]); 3] = [
            ("WAYLAND_DISPLAY", &["wl-copy"]),
            ("DISPLAY",         &["xclip", "-selection", "clipboard"]),
            ("DISPLAY",         &["xsel", "--clipboard", "--input"]),
        ];
        for (display, command) in commands {
            // If a program doesn't exist or fails, the next one may work
            if env::var_os(display).is_some() && copy_with(command).unwrap_or(false) {
                return Ok(Clipboard::System);
            }
        }
        write!(self.output, "\x1b]52;c;{}\x07", base64(text))?;
        Ok(Clipboard::Terminal)
    }
}

impl Drop for Terminal<'_> {
    fn drop(&mut self) {
        // A panic has already given the terminal back
        if !thread::panicking() {
            drop(panic::take_hook());
            // If this fails, the terminal is gone
            let _ = self.leave();
        }
    }
}

/// The terminal while [`Terminal::suspend`] lent it.
pub struct Dialog<'a, 'b> {
    terminal: &'a mut Terminal<'b>,
}

impl Dialog<'_, '_> {
    /// Waits until the terminal sends something. Returns false if the user pressed Ctrl+C first.
    fn wait(&self) -> io::Result<bool> {
        let Terminal { input, signals, .. } = &self.terminal;
        loop {
            let mut fds = [input.as_fd(), signals.fd()].map(|fd| PollFd::new(fd, PollFlags::POLLIN));
            match poll(&mut fds, PollTimeout::NONE) {
                Ok(_) | Err(Errno::EINTR) => {}
                Err(error) => return Err(error.into()),
            }
            match signals.next()? {
                Some(Signal::SIGINT)  => return Ok(false),
                Some(Signal::SIGTERM) => return Err(interrupted()),
                _ => {}
            }
            if fds[0].any() == Some(true) {
                return Ok(true);
            }
        }
    }

    pub fn print(&mut self, text: &str) -> io::Result<()> {
        self.terminal.output.write_all(text.as_bytes())
    }

    /// Reads a line, without whitespace at its ends. Returns None if the user pressed Ctrl+C or
    /// Ctrl+D instead.
    pub fn read_line(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut line = Vec::new();
        loop {
            // The terminal lets the user edit the line, and usually sends it only when it is
            // complete. But it also sends what was typed before the question
            if !self.wait()? {
                return Ok(None);
            }
            let mut buffer = [0; 4096];
            let length = self.terminal.input.read(&mut buffer)?;
            if length == 0 {
                return Ok(None);
            }
            line.extend_from_slice(&buffer[..length]);
            // The Enter key is a carriage return if it was pressed before the question
            if let Some(end) = line.iter().position(|byte| b"\r\n".contains(byte)) {
                return Ok(Some(line[..end].trim_ascii().to_vec()));
            }
        }
    }

    /// Waits for a key.
    pub fn read_key(&mut self) -> io::Result<Key> {
        let Terminal { input, settings, .. } = &self.terminal;
        let mut raw = settings.clone();
        cfmakeraw(&mut raw);
        raw.local_flags.insert(LocalFlags::ECHO);
        tcsetattr(input, SetArg::TCSADRAIN, &raw)?;
        let key = loop {
            match self.wait() {
                Ok(true)   => {}
                Ok(false)  => break Ok(Key::Ctrl('c')),
                Err(error) => break Err(error),
            }
            if let Some(key) = self.terminal.read_key().transpose() {
                break key;
            }
        };
        tcsetattr(&self.terminal.input, SetArg::TCSADRAIN, &self.terminal.settings)?;
        self.print("\n")?;
        key
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use nix::pty::openpty;

    use super::*;

    #[test]
    fn keys_can_take_several_bytes() {
        let keys = |input: &[u8]| {
            let mut input = input.to_vec();
            let keys: Vec<_> = std::iter::from_fn(|| parse_key(&mut input)).collect();
            (keys, input)
        };
        use Key::*;
        let mut input = b"aR \t\r\x0c\x03\x1b[A\x1bOB\x1b[1;5C\x1b[D\x1b[H\x1bOF\x1b[1~\x1b[4~\x1b[5~\x1b[6~".to_vec();
        let expected = [
            Char('a'), Char('R'), Char(' '), Tab, Enter, Ctrl('l'), Ctrl('c'), Up, Down, Right, Left, Home, End, Home, End,
            PageUp, PageDown,
        ];
        assert_eq!(keys(&input), (expected.to_vec(), vec![]));
        assert_eq!(keys(b"\x1bOP\x1b[11~\x1b[[A\x1b[[B\x1b[20;2~"), (vec![F1, F1, F1, Other, Other], vec![]));
        assert_eq!(keys(b"\x1bx\x1b\x1b[Aj\x7f"), (vec![Escape, Char('x'), Escape, Up, Char('j'), Other], vec![]));
        // The rest of these may arrive later
        for start in ["\x1b", "\x1b[", "\x1bO", "\x1b[1;5", "\x1b[["] {
            input = [b"q", start.as_bytes()].concat();
            assert_eq!(keys(&input), (vec![Char('q')], start.as_bytes().to_vec()));
        }
    }

    #[test]
    fn a_line_is_complete_when_enter_is_pressed() {
        let read_line = |before: &[u8], after: &[u8]| {
            let terminal = openpty(None, None).unwrap();
            let keys = File::from(terminal.master);
            let input = File::from(terminal.slave);
            let output = input.try_clone().unwrap();
            let signals = Signals::catch().unwrap();
            let settings = tcgetattr(&input).unwrap();
            let mut terminal = Terminal { input, output, signals: &signals, settings, shown: None, unread: Vec::new() };
            terminal.enter().unwrap();
            if !before.is_empty() {
                (&keys).write_all(before).unwrap();
                // The kernel passes it on a little later
                poll(&mut [PollFd::new(terminal.input(), PollFlags::POLLIN)], PollTimeout::NONE).unwrap();
            }
            thread::scope(|scope| {
                let (question, is_asked) = channel();
                let mut keys = &keys;
                scope.spawn(move || {
                    is_asked.recv().unwrap();
                    thread::sleep(Duration::from_millis(50));
                    keys.write_all(after).unwrap();
                });
                let ask = |ask: &mut Dialog| {
                    question.send(()).unwrap();
                    ask.read_line()
                };
                let line = terminal.suspend(ask).unwrap().unwrap();
                line.map(|line| String::from_utf8(line).unwrap())
            })
        };
        assert_eq!(read_line(b"", b" a b \n").as_deref(), Some("a b"));
        assert_eq!(read_line(b"", b"\n").as_deref(), Some(""));
        assert_eq!(read_line(b"a", b"b\n").as_deref(), Some("ab"));
        assert_eq!(read_line(b"a\rb", b"").as_deref(), Some("a"));
        // Ctrl+D sends what there is, or the end of the input if there is nothing
        assert_eq!(read_line(b"", b"a\x04b\n").as_deref(), Some("ab"));
        assert_eq!(read_line(b"", b"\x04"), None);
        assert_eq!(read_line(b"a", b"\x04"), None);
    }

    #[test]
    fn only_what_changed_is_drawn() {
        let grid = |lines: [&str; 2]| {
            let mut grid = Grid::new(6, 2);
            for (y, line) in lines.into_iter().enumerate() {
                Wand::new(&mut grid).window(0, y as i32, 6, 1).write_markup(line);
            }
            grid
        };
        let old = grid(["abcdef", "日本"]);
        assert_eq!(difference(&old, &old), "");
        assert_eq!(difference(&old, &grid(["abXYef", "日本"])), "\x1b[1;3H\x1b[0mXY");
        assert_eq!(difference(&old, &grid(["abc*d*eX", "日本"])), "\x1b[1;4H\x1b[0;1md\x1b[1;6H\x1b[0mX");
        assert_eq!(difference(&old, &grid(["abcdef", "日x"])), "\x1b[2;3H\x1b[0mx ");
        assert_eq!(difference(&old, &grid(["abcdef", "語本z"])), "\x1b[2;1H\x1b[0m語\x1b[2;5Hz");
        assert_eq!(difference(&grid(["ab", ""]), &grid(["語b", ""])), "\x1b[1;1H\x1b[0m語\x1b[1;3Hb");
    }

    #[test]
    fn base64_has_padding() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"\xff\xfe\xfd/mnt"), "//79L21udA==");
    }
}
