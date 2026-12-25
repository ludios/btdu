//! btdu: a sampling disk usage profiler for btrfs.

// Until the port from D is complete, some functions don't have callers yet
#![allow(dead_code)]

mod abbreviate;
mod arena;
mod binary;
mod dataset;
mod disk_map;
mod names;
mod options;
mod paths;
#[cfg(test)]
mod probe;
mod random;
mod rules;
mod samples;
mod units;

use std::io;
use std::process::ExitCode;

use options::Options;

/// Does what the options ask for. Returns an error message for the user if that fails.
fn run(options: Options) -> Result<(), String> {
    if options.man {
        return options::write_man_page(&mut io::stdout()).map_err(|error| error.to_string());
    }
    options.export()?;
    Err("the Rust version of btdu can't do anything yet".to_string())
}

fn main() -> ExitCode {
    match run(Options::from_command_line()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("Fatal error: {message}");
            ExitCode::FAILURE
        }
    }
}
