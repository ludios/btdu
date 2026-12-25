//! Runs the interactive interface on the terminal.

use std::error::Error;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use nix::sys::signal::Signal;

use crate::browser::{Browser, Request};
use crate::comparison::Datasets;
use crate::export;
use crate::json::print_uuid;
use crate::options::{ExportFormat, Options};
use crate::rules::PathRule;
use crate::sampler::Sampler;
use crate::signals::{Signals, interrupted};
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

/// Lets the user browse the data, and takes samples if it isn't an import, until the user quits.
///
/// `rules` choose the representative of a group, and the first ones come first. Returns the error
/// of [`interrupted`] if the user pressed Ctrl+C.
pub fn run(
    data: &mut Datasets,
    sampler: &mut Sampler,
    signals: &Signals,
    rules: Vec<PathRule>,
    options: &Options,
) -> Result<(), Box<dyn Error>> {
    let interval = options.interval.unwrap_or(Duration::from_millis(500));
    let mut terminal = Terminal::start(signals)?;
    let mut browser = Browser::new(rules);
    // When to draw again, unless something happens before that
    let mut next_draw = Some(Instant::now());
    loop {
        if next_draw.is_some_and(|time| time <= Instant::now()) {
            browser.refresh(data);
            terminal.draw(|wand| browser.draw(data, wand))?;
            let is_changing = data.takes_samples() || data.rebuild_progress().is_some();
            let refresh = if browser.is_deleting() { Some(Duration::from_millis(50)) } else { is_changing.then_some(interval) };
            // The user can ask for an interval that is too long to have an end
            let refresh = refresh.and_then(|time| Instant::now().checked_add(time));
            next_draw = browser.message_end().into_iter().chain(refresh).min();
        }

        let end = if data.rebuild_progress().is_some() { Some(Instant::now()) } else { next_draw };
        sampler.wait(data, &[terminal.input(), signals.fd()], end)?;
        match signals.next()? {
            Some(Signal::SIGWINCH) => next_draw = Some(Instant::now()),
            Some(_)                => return Err(interrupted().into()),
            None                   => {}
        }
        while let Some(key) = terminal.read_key()? {
            next_draw = Some(Instant::now());
            match browser.handle_key(key, data) {
                None                   => {}
                Some(Request::Quit)    => return Ok(()),
                Some(Request::Abort)   => return Err(interrupted().into()),
                Some(Request::Suspend) => {
                    terminal.stop_process()?;
                    // The shell has started the workers again too
                    sampler.keep_pause(data)?;
                }
                Some(Request::Redraw)  => terminal.forget_screen(),
                Some(Request::TogglePause) => sampler.toggle_pause(data)?,
                Some(Request::Restart)     => sampler.start(data)?,
                Some(Request::Copy(path)) => browser.show_message(match terminal.copy(&path)? {
                    Clipboard::System   => "Path copied to system clipboard",
                    Clipboard::Terminal => "Path copied to terminal clipboard",
                }),
                Some(Request::Export(format)) => {
                    let export = |ask: &mut Dialog| {
                        let message = ask_and_export(ask, data, format, options.export_seen_as)?;
                        ask.print(&format!("{message}\n"))?;
                        io::Result::Ok(message)
                    };
                    browser.show_message(terminal.suspend(export)??);
                }
            }
        }

        if browser.finish_deletion(data) {
            if let Err(error) = sampler.replace_workers(data) {
                // The user can still look at the samples and export them
                browser.show_message(error);
            }
            next_draw = Some(Instant::now());
        }
        if data.rebuild_progress().is_some() {
            data.continue_rebuild(browser.rules());
            if data.rebuild_progress().is_none() {
                next_draw = Some(Instant::now());
            }
        } else if data.takes_samples() {
            sampler.receive(data, browser.rules())?;
        }
        // The data can't be exported while the tree is rebuilt or files are deleted
        if data.rebuild_progress().is_none() && !browser.is_deleting() && sampler.is_at_limit(&data.main) {
            if options.exit_on_limit {
                return Ok(());
            }
            // Only once, so that the user can go on
            sampler.forget_limits();
            if data.live.as_ref().is_some_and(|live| !live.is_paused) {
                sampler.toggle_pause(data)?;
                terminal.beep()?;
                next_draw = Some(Instant::now());
            }
        }
    }
}
