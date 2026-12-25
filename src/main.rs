//! btdu: a sampling disk usage profiler for btrfs.

// Until the port from D is complete, some functions don't have callers yet
#![allow(dead_code)]

mod abbreviate;
mod arena;
mod binary;
mod browser;
mod btrfs;
mod comparison;
mod dataset;
mod disk_map;
mod encoding;
mod estimate;
mod interface;
mod json;
mod mount;
mod names;
mod options;
mod paths;
#[cfg(test)]
mod probe;
mod protocol;
mod random;
mod rules;
mod samples;
mod terminal;
mod text;
mod units;
mod wand;
mod worker;

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Write};
use std::path::Path;
use std::process::ExitCode;

use nix::sys::resource::{Resource, getrlimit, rlim_t, setrlimit};

use comparison::Datasets;
use dataset::Dataset;
use options::{Export, ExportFormat, Options};

/// Reads a `.btdu` file. `expert` is whether to show all metrics.
fn import<D>(path: &Path, expert: bool) -> Result<Dataset<D>, String> {
    let file = File::open(path).map_err(|error| format!("Can't open '{}': {error}", path.display()))?;
    binary::read(BufReader::with_capacity(1 << 16, file), expert)
        .map_err(|error| format!("Can't import '{}': {error}", path.display()))
}

/// Writes results to a file, or to standard output if `path` is None.
///
/// `seen_as` is whether a JSON export says where else the data of each file is. The other formats
/// don't have a place for that.
fn export(data: &Datasets, format: ExportFormat, seen_as: bool, path: Option<&Path>) -> Result<(), String> {
    // Before the file is created, so that this error doesn't destroy an older export
    let block_size = if format == ExportFormat::Du { text::du_block_size()? } else { 0 };
    let write = |out: &mut dyn Write| {
        let mut out = BufWriter::with_capacity(1 << 16, out);
        match format {
            ExportFormat::Json   => json::write(&data.main, seen_as, &mut out)?,
            ExportFormat::Binary => binary::write(&data.main, &mut out)?,
            ExportFormat::Du     => text::write_du(&data.main, block_size, &mut out)?,
            ExportFormat::Human  => text::write_tree(data, &mut out)?,
        }
        out.flush()
    };
    if let Some(path) = path {
        return File::create(path)
            .and_then(|mut file| write(&mut file))
            .map_err(|error| format!("Can't write '{}': {error}", path.display()));
    }
    match write(&mut io::stdout().lock()) {
        // For example, `head` has read enough
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result.map_err(|error| format!("Can't write to standard output: {error}")),
    }
}

/// Imports the file to compare with, and warns if comparing makes little sense.
fn import_baseline(path: &Path, main: &Dataset<dataset::Main>) -> Result<Dataset<dataset::Baseline>, String> {
    eprintln!("Loading comparison baseline...");
    let baseline = import(path, main.expert)?;
    if baseline.physical != main.physical {
        eprintln!("Warning: Physical mode mismatch between files");
    }
    let unknown = [0; 16];
    if main.fs_id != unknown && baseline.fs_id != unknown && main.fs_id != baseline.fs_id {
        eprintln!("Warning: Filesystem UUID mismatch - comparing different filesystems");
        eprintln!("  Current:  {}", json::print_uuid(main.fs_id));
        eprintln!("  Baseline: {}", json::print_uuid(baseline.fs_id));
    }
    Ok(baseline)
}

/// Does what the options ask for. Returns an error message for the user if that fails.
fn run(options: Options) -> Result<(), String> {
    if options.man {
        return options::write_man_page(&mut io::stdout()).map_err(|error| error.to_string());
    }
    if options.subprocess {
        return worker::run(Path::new(&options.path), options.physical, options.seed).map_err(|error| error.to_string());
    }
    let export_options = options.export()?;
    if !options.import {
        return Err("the Rust version of btdu can't take samples yet".to_string());
    }

    eprintln!("Loading results from file...");
    let main = import(Path::new(&options.path), options.expert)?;
    let mut baseline = None;
    if let Some(path) = &options.compare {
        baseline = Some(import_baseline(path, &main)?);
    }
    let mut data = Datasets { main, baseline };

    if !options.headless {
        let is_complete = interface::run(&mut data, Vec::new(), options.export_seen_as)
            .map_err(|error| format!("Can't show the interface: {error}"))?;
        if !is_complete {
            return Err("interrupted".to_string());
        }
    } else if !options.du && export_options.is_none() {
        export(&data, ExportFormat::Human, false, None)?;
    }
    if let Some(Export { path, format }) = export_options {
        eprintln!("Exporting results...");
        export(&data, format, options.export_seen_as, path.as_deref())?;
        if let Some(path) = path {
            eprintln!("Exported results to: {}", path.display());
        }
    }
    if options.du {
        export(&data, ExportFormat::Du, false, None)?;
    }
    Ok(())
}

/// Lets the stack grow to 100 MiB, for the functions that call themselves for each directory in a
/// path. The usual 8 MiB are only enough for about 8000 directories.
fn raise_stack_limit() -> nix::Result<()> {
    // Linux keeps at least 128 MiB of addresses free for the stack
    const STACK: rlim_t = 100 << 20;
    let (soft, hard) = getrlimit(Resource::RLIMIT_STACK)?;
    if soft < STACK {
        setrlimit(Resource::RLIMIT_STACK, STACK.min(hard), hard)?;
    }
    Ok(())
}

fn main() -> ExitCode {
    if let Err(error) = raise_stack_limit() {
        eprintln!("Warning: can't raise the limit of the stack: {error}");
    }
    match run(Options::from_command_line()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("Fatal error: {message}");
            ExitCode::FAILURE
        }
    }
}
