//! btdu: a sampling disk usage profiler for btrfs.

mod abbreviate;
mod arena;
mod binary;
mod browser;
mod btrfs;
mod comparison;
mod dataset;
mod deletion;
mod disk_map;
mod encoding;
mod estimate;
mod interface;
mod json;
mod mount;
mod names;
mod options;
mod path_set;
mod paths;
mod protocol;
mod random;
#[cfg(test)]
mod recorded;
mod rules;
mod sampler;
mod samples;
mod signals;
mod terminal;
mod text;
mod units;
mod wand;
mod worker;

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Write};
use std::os::unix::ffi::OsStringExt;
use std::path::Path;
use std::process::ExitCode;
use std::thread;

use nix::sys::resource::{Resource, getrlimit, rlim_t, setrlimit};
use nix::sys::signal::Signal;

use comparison::Datasets;
use dataset::{Baseline, Dataset, Main};
use options::{Export, ExportFormat, Options};
use random::Random;
use rules::{PathRule, RuleKind};
use sampler::{Sampler, Settings};
use signals::Signals;
use units::{human_duration, human_size};

/// Reads a `.btdu` file. `expert` is whether to show all metrics.
fn import<D>(path: &Path, expert: bool) -> Result<Dataset<D>, String> {
    let file = File::open(path).map_err(|error| format!("Can't open '{}': {error}", path.display()))?;
    binary::read(BufReader::with_capacity(1 << 16, file), expert)
        .map_err(|error| format!("Can't import '{}': {error}", path.display()))
}

/// Gives standard output to `write`. If nobody reads the output to the end, as with `| head`, that
/// isn't an error.
fn print(write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> Result<(), String> {
    match write(&mut io::stdout().lock()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result.map_err(|error| format!("Can't write to standard output: {error}")),
    }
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
    print(write)
}

/// Warns if comparing with the baseline makes little sense.
fn check_baseline(main: &Dataset<Main>, baseline: &Dataset<Baseline>) {
    if baseline.physical != main.physical {
        eprintln!("Warning: Physical mode mismatch between files");
    }
    let unknown = [0; 16];
    if main.fs_id != unknown && baseline.fs_id != unknown && main.fs_id != baseline.fs_id {
        eprintln!("Warning: Filesystem UUID mismatch - comparing different filesystems");
        eprintln!("  Current:  {}", json::print_uuid(main.fs_id));
        eprintln!("  Baseline: {}", json::print_uuid(baseline.fs_id));
    }
}

/// Finds the filesystem to sample, and reads the rules that choose the representative of a group.
///
/// Returns an empty dataset for it, the rules, and whether btdu mounted the filesystem itself.
fn prepare(options: &Options) -> Result<(Dataset<Main>, Vec<PathRule>, bool), String> {
    if options.path.is_empty() {
        return Err("The path to the filesystem is empty".to_string());
    }
    let path = rules::normalize(Path::new(&options.path));
    let mut rules = Vec::new();
    for (kind, patterns) in [(RuleKind::Prefer, &options.prefer), (RuleKind::Ignore, &options.ignore)] {
        for pattern in patterns {
            let rule = PathRule::parse(kind, pattern, &path);
            rules.push(rule.map_err(|error| format!("Can't understand '{}': {error}", pattern.display()))?);
        }
    }
    let mut main = Dataset::new();
    let (fs_path, is_auto_mounted) = mount::find_top_level(&path, options.auto_mount)?;
    main.fs_path = fs_path.into_os_string().into_vec();
    main.expert = options.expert;
    main.physical = options.physical;
    Ok((main, rules, is_auto_mounted))
}

/// Takes samples until one of the limits is reached, or the user or the system asks btdu to stop.
fn sample(data: &mut Datasets, sampler: &mut Sampler, signals: &Signals, rules: &[PathRule]) -> Result<(), String> {
    while !sampler.is_at_limit(&data.main) {
        sampler.wait(data, &[signals.fd()], None).map_err(|error| error.to_string())?;
        if let Some(Signal::SIGINT | Signal::SIGTERM) = signals.next().map_err(|error| error.to_string())? {
            break;
        }
        sampler.receive(data, rules)?;
    }
    let samples = data.main.total_samples();
    let resolution = data.main.total_size.checked_div(samples).map_or("-".to_string(), |size| human_size(size as f64));
    let time = human_duration(sampler.elapsed().as_nanos() as f64);
    eprintln!("Collected {samples} samples (achieving a resolution of ~{resolution}) in {time}.");
    Ok(())
}

/// Does what the options ask for. Returns an error message for the user if that fails.
fn run(options: Options) -> Result<(), String> {
    if options.man {
        return print(|mut out| options::write_man_page(&mut out));
    }
    if options.subprocess {
        return worker::run(Path::new(&options.path), options.physical, options.seed).map_err(|error| error.to_string());
    }
    let export_options = options.export()?;

    let main;
    let mut rules = Vec::new();
    let mut is_auto_mounted = false;
    if options.import {
        eprintln!("Loading results from file...");
        main = import(Path::new(&options.path), options.expert)?;
    } else {
        (main, rules, is_auto_mounted) = prepare(&options)?;
    }
    let mut data = Datasets { main, baseline: None, live: None };
    if let Some(path) = &options.compare {
        eprintln!("Loading comparison baseline...");
        data.baseline = Some(import(path, options.expert)?);
    }

    // Nothing may interrupt btdu while its interface is on the terminal. The workers inherit this:
    // the terminal sends Ctrl+C to them too, but they must go on until this process stops them
    let signals = Signals::catch().map_err(|error| format!("Can't catch signals: {error}"))?;
    let mut random = Random::new(options.seed);
    let workers = match options.procs {
        0     => thread::available_parallelism().map_or(1, |count| count.get()),
        count => count as usize,
    };
    let mut sampler = Sampler::new(Settings {
        seeds: (0..workers).map(|_| random.next_u32()).collect(),
        max_samples: options.max_samples,
        max_time: options.max_time,
        min_resolution: options.min_resolution,
        is_auto_mounted,
        waits_for_workers: options.wait_for_subprocesses,
    });
    if !options.import {
        sampler.start(&mut data)?;
    }
    if let Some(baseline) = &data.baseline {
        check_baseline(&data.main, baseline);
    }

    if !options.headless {
        interface::run(&mut data, &mut sampler, &signals, rules, &options).map_err(|error| error.to_string())?;
    } else if !options.import {
        sample(&mut data, &mut sampler, &signals, &rules)?;
    }
    sampler.stop();
    // From here on, Ctrl+C ends btdu at once, unless that would lose new samples
    if data.live.is_none() {
        drop(signals);
    }
    if options.headless && !options.du && export_options.is_none() {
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

/// Raises the limits that directories inside each other can reach.
fn raise_limits() -> nix::Result<()> {
    // For the functions that call themselves for each directory in a path. The usual 8 MiB are only
    // enough for about 8000 directories. Linux keeps at least 128 MiB of addresses free for this
    const STACK: rlim_t = 100 << 20;
    // Deleting has a file open for each directory in a path. The usual limit is 1024
    const FILES: rlim_t = 1 << 17;
    for (resource, limit) in [(Resource::RLIMIT_STACK, STACK), (Resource::RLIMIT_NOFILE, FILES)] {
        let (soft, hard) = getrlimit(resource)?;
        if soft < limit {
            setrlimit(resource, limit.min(hard), hard)?;
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    if let Err(error) = raise_limits() {
        eprintln!("Warning: can't raise the limits of the process: {error}");
    }
    match run(Options::from_command_line()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("Fatal error: {message}");
            ExitCode::FAILURE
        }
    }
}
