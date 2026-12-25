//! Runs the interactive interface on the terminal.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

use crate::browser::{Browser, Request};
use crate::comparison::Datasets;
use crate::export;
use crate::json::print_uuid;
use crate::options::ExportFormat;
use crate::rules::PathRule;
use crate::terminal::{Clipboard, Dialog, Key, Terminal};

/// Asks for the name of a file, and writes the data to it. Returns a message about the result.
fn ask_and_export(ask: &mut Dialog, data: &Datasets, format: ExportFormat, seen_as: bool) -> io::Result<String> {
    const CANCELLED: &str = "Export cancelled.";
    let (name, extension) = match format {
        ExportFormat::Json   => ("JSON",           "json"),
        ExportFormat::Binary => ("binary",         "btdu"),
        ExportFormat::Du     => ("du",             "du"),
        ExportFormat::Human  => ("human-readable", "txt"),
    };
    let default = format!("{}.{extension}", print_uuid(data.main.fs_id));
    ask.print(&format!("Exporting as {name}.\nFile name [{default}]: "))?;
    let Some(mut path) = ask.read_line()? else {
        ask.print("\n")?;
        return Ok(CANCELLED.to_string());
    };
    if path.is_empty() {
        path = default.into_bytes();
    }
    let path = PathBuf::from(OsString::from_vec(path));
    if path.exists() {
        ask.print(&format!("File \"{}\" already exists. Overwrite? [y/N]: ", path.display()))?;
        if !matches!(ask.read_key()?, Key::Char('y' | 'Y')) {
            return Ok(CANCELLED.to_string());
        }
    }

    ask.print("Exporting...\n")?;
    match export(data, format, seen_as, Some(&path)) {
        Ok(()) => Ok(format!("Exported to {}", path.display())),
        Err(error) => {
            ask.print(&format!("Export failed: {error}\n\nPress any key to continue..."))?;
            ask.read_key()?;
            Ok("Export failed.".to_string())
        }
    }
}

/// Lets the user browse the data until they quit. Returns false if they pressed Ctrl+C.
///
/// `rules` choose the representative of a group. `seen_as` is whether JSON files that the user
/// exports have the other paths of each file.
pub fn run(data: &mut Datasets, rules: Vec<PathRule>, seen_as: bool) -> io::Result<bool> {
    /// How often to show the progress of computing the tree again.
    const REBUILD_INTERVAL: Duration = Duration::from_millis(200);
    let mut terminal = Terminal::start()?;
    let mut browser = Browser::new(rules);
    loop {
        browser.refresh(data);
        terminal.draw(|wand| browser.draw(data, wand))?;
        let mut timeout = PollTimeout::NONE;
        if data.rebuild_progress().is_some() {
            timeout = PollTimeout::ZERO;
            let next_draw = Instant::now() + REBUILD_INTERVAL;
            while data.rebuild_progress().is_some() && Instant::now() < next_draw {
                data.continue_rebuild(browser.rules());
            }
        }

        let mut fds = [PollFd::new(terminal.input(), PollFlags::POLLIN)];
        match poll(&mut fds, timeout) {
            // A signal arrives when the size of the terminal changes
            Ok(_) | Err(Errno::EINTR) => {}
            Err(error) => return Err(error.into()),
        }
        while let Some(key) = terminal.read_key()? {
            match browser.handle_key(key, data) {
                None                   => {}
                Some(Request::Quit)    => return Ok(true),
                Some(Request::Abort)   => return Ok(false),
                Some(Request::Suspend) => terminal.stop_process()?,
                Some(Request::Redraw)  => terminal.forget_screen(),
                Some(Request::Copy(path)) => browser.show_message(match terminal.copy(&path)? {
                    Clipboard::System   => "Path copied to system clipboard",
                    Clipboard::Terminal => "Path copied to terminal clipboard",
                }),
                Some(Request::Export(format)) => {
                    let export = |ask: &mut Dialog| {
                        let message = ask_and_export(ask, data, format, seen_as)?;
                        ask.print(&format!("{message}\n"))?;
                        io::Result::Ok(message)
                    };
                    browser.show_message(terminal.suspend(export)??);
                }
            }
        }
    }
}
