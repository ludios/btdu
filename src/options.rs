//! The command line.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{CommandFactory, Parser, ValueEnum};

use crate::units::{parse_duration, parse_number, parse_size};

/// Sampling disk usage profiler for btrfs.
#[derive(Parser, Debug)]
#[command(
    name = "btdu",
    version = concat!("v", env!("CARGO_PKG_VERSION")),
    before_help = concat!("btdu v", env!("CARGO_PKG_VERSION")),
    override_usage = "btdu [OPTIONS] PATH",
    args_override_self = true,
)]
pub struct Options {
    /// Path to the root of the filesystem to analyze
    #[arg(required_unless_present = "man", default_value = "", hide_default_value = true)]
    pub path: OsString,

    /// Number of sampling subprocesses (default is number of logical CPUs for this system)
    #[arg(short = 'j', long, value_name = "N", default_value_t = 0, hide_default_value = true)]
    pub procs: u32,

    /// Random seed used to choose samples
    #[arg(long, value_name = "N", default_value_t = 0, hide_default_value = true)]
    pub seed: u32,

    /// Take samples and send them to the btdu process that started this one
    #[arg(long, hide = true)]
    pub subprocess: bool,

    /// Measure physical space (instead of logical)
    #[arg(short, long)]
    pub physical: bool,

    /// Expert mode: collect and show additional metrics. Uses more memory
    #[arg(short = 'x', long)]
    pub expert: bool,

    /// Print the man page
    #[arg(long, hide = true)]
    pub man: bool,

    /// Set UI refresh interval. Specify 0 to refresh as fast as possible
    #[arg(short, long, value_name = "DURATION", value_parser = parse_duration)]
    pub interval: Option<Duration>,

    /// Run without launching the result browser UI
    #[arg(long)]
    pub headless: bool,

    /// Stop after collecting N samples
    #[arg(short = 'n', long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    pub max_samples: Option<u64>,

    /// Stop after running for this duration
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub max_time: Option<Duration>,

    /// Stop after achieving this resolution (e.g. "1MB" or "1%")
    #[arg(long, value_name = "SIZE", value_parser = Resolution::parse)]
    pub min_resolution: Option<Resolution>,

    /// Exit after reaching a limit, instead of pausing
    #[arg(long, hide = true)]
    pub exit_on_limit: bool,

    /// Before exiting, wait until all subprocesses have exited
    #[arg(long, hide = true)]
    pub wait_for_subprocesses: bool,

    /// On exit, export the collected results to the given file
    #[arg(short = 'o', long, value_name = "PATH", allow_hyphen_values = true)]
    pub export: Option<PathBuf>,

    /// Export format (guessed from extension if not specified)
    #[arg(short = 'F', long, value_name = "FORMAT", requires = "export")]
    pub export_format: Option<ExportFormat>,

    /// When exporting, include 'seenAs' data showing shared paths
    #[arg(long)]
    pub export_seen_as: bool,

    /// Prioritize allocating representative samples in the given path
    #[arg(long, value_name = "PATTERN", allow_hyphen_values = true)]
    pub prefer: Vec<OsString>,

    /// Deprioritize allocating representative samples in the given path
    #[arg(long, value_name = "PATTERN", allow_hyphen_values = true)]
    pub ignore: Vec<OsString>,

    /// On exit, export represented size estimates in 'du' format to standard output
    #[arg(long)]
    pub du: bool,

    /// Instead of analyzing a btrfs filesystem, read previously collected results from PATH: a
    /// binary (.btdu) file saved with --export
    #[arg(
        short = 'f',
        long,
        conflicts_with_all = [
            "subprocess", "physical", "max_samples", "max_time", "min_resolution", "prefer", "ignore",
        ],
    )]
    pub import: bool,

    /// Compare against a baseline from a previously exported binary (.btdu) file
    #[arg(short, long, value_name = "PATH", conflicts_with = "subprocess", allow_hyphen_values = true)]
    pub compare: Option<PathBuf>,

    /// Auto-mount top-level subvolume if needed
    #[arg(short = 'A', long, conflicts_with_all = ["prefer", "ignore"])]
    pub auto_mount: bool,
}

/// How coarse the result may be: the size of the filesystem divided by the number of samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Resolution {
    Bytes(u64),
    /// Part of the size of the filesystem.
    Percent(f64),
}

impl Resolution {
    /// Reads a size, or a percentage such as `1%`.
    fn parse(text: &str) -> Result<Resolution, String> {
        match text.strip_suffix('%') {
            Some(number) => parse_number(number).map(Resolution::Percent),
            None         => parse_size(text).map(Resolution::Bytes),
        }
    }

    /// This resolution in bytes, for a filesystem of `total_size` bytes.
    pub fn bytes(self, total_size: u64) -> u64 {
        match self {
            Resolution::Bytes(bytes)     => bytes,
            Resolution::Percent(percent) => (percent * total_size as f64 / 100.0) as u64,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
pub enum ExportFormat {
    /// The tree with the size of every item
    Json,
    /// The output of du(1)
    Du,
    /// The largest items, for reading
    Human,
    /// Everything that btdu knows, for --import and --compare
    Binary,
}

impl ExportFormat {
    /// The file name extensions that choose a format.
    const EXTENSIONS: [(&str, ExportFormat); 5] = [
        ("json", ExportFormat::Json),
        ("du",   ExportFormat::Du),
        ("txt",  ExportFormat::Human),
        ("btdu", ExportFormat::Binary),
        ("bin",  ExportFormat::Binary),
    ];

    /// The format that the extension of `path` chooses.
    fn from_extension(path: &Path) -> Option<ExportFormat> {
        let extension = path.extension()?;
        let (_, format) = Self::EXTENSIONS.iter().find(|(name, _)| extension.eq_ignore_ascii_case(name))?;
        Some(*format)
    }
}

/// What `--export` and `--export-format` ask for.
#[derive(Clone, Debug, PartialEq)]
pub struct Export {
    /// The file to write, or None for standard output.
    pub path:   Option<PathBuf>,
    pub format: ExportFormat,
}

impl Options {
    /// Reads the options of this process. Exits after printing the help, the version, or what is
    /// wrong with the options.
    pub fn from_command_line() -> Options {
        Options::try_parse().unwrap_or_else(|error| {
            // If the terminal is gone, there is nobody left to tell
            let _ = error.print();
            std::process::exit(if error.use_stderr() { 1 } else { 0 })
        })
    }

    /// Where and how to export the results on exit, or None if they shouldn't be exported.
    pub fn export(&self) -> Result<Option<Export>, String> {
        let Some(path) = &self.export else {
            return Ok(None);
        };
        if path.as_os_str() == "-" {
            return Ok(Some(Export { path: None, format: self.export_format.unwrap_or(ExportFormat::Json) }));
        }
        let Some(format) = self.export_format.or_else(|| ExportFormat::from_extension(path)) else {
            let extensions = ExportFormat::EXTENSIONS.map(|(name, _)| format!(".{name}")).join(", ");
            return Err(format!(
                "Cannot determine export format from extension of '{}'. Use --export-format to specify \
                 the format, or use a recognized extension: {extensions}",
                path.display(),
            ));
        };
        Ok(Some(Export { path: Some(path.clone()), format }))
    }
}

/// Writes the man page to `out`.
pub fn write_man_page(out: &mut impl Write) -> io::Result<()> {
    const DESCRIPTION: &str = "\
.SH DESCRIPTION
.B btdu
is a sampling disk usage profiler for btrfs.

For a detailed description, please see the full documentation:

.I https://github.com/ludios/btdu#readme
";
    const BUGS_AND_AUTHORS: &str = "\
.SH BUGS
Please report defects and enhancement requests to the GitHub issue tracker:

.I https://github.com/ludios/btdu/issues
.SH AUTHORS
\\fBbtdu\\fR was written in D by Vladimir Panteleev and contributors:

.I https://github.com/CyberShadow/btdu

This is a port of it to Rust:

.I https://github.com/ludios/btdu/graphs/contributors
";
    let man = clap_mangen::Man::new(Options::command());
    man.render_title(out)?;
    man.render_name_section(out)?;
    man.render_synopsis_section(out)?;
    out.write_all(DESCRIPTION.as_bytes())?;
    man.render_options_section(out)?;
    out.write_all(BUGS_AND_AUTHORS.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads options that are separated by spaces.
    fn parse(arguments: &str) -> Result<Options, clap::Error> {
        Options::try_parse_from(["btdu"].into_iter().chain(arguments.split_whitespace()))
    }

    #[test]
    fn clap_accepts_the_definitions() {
        Options::command().debug_assert();
    }

    #[test]
    fn options_that_contradict_each_other_are_refused() {
        for arguments in [
            "",
            "one two",
            "--export-format=json fs",
            "--auto-mount --prefer=a fs",
            "--auto-mount --ignore=a fs",
            "--import --subprocess file",
            "--import --physical file",
            "--import --max-samples=1 file",
            "--import --max-time=1s file",
            "--import --min-resolution=1% file",
            "--import --prefer=a file",
            "--import --ignore=a file",
            "--subprocess --compare=file fs",
            "--seed=-1 fs",
            "--seed=4294967296 fs",
            "--max-samples=0 fs",
            "--max-time=1 fs",
            "--min-resolution=-1% fs",
        ] {
            assert!(parse(arguments).is_err(), "{arguments}");
        }
    }

    #[test]
    fn the_last_of_a_repeated_option_counts_except_for_patterns() {
        let options = parse("-n5 --max-samples 6 -xp --prefer a --prefer b fs -x").unwrap();
        assert_eq!(options.max_samples, Some(6));
        assert!(options.expert && options.physical);
        assert_eq!(options.prefer, ["a", "b"]);
        assert_eq!(options.path, "fs");
    }

    #[test]
    fn names_can_start_with_a_hyphen() {
        let options = parse("--prefer -a --ignore -x --compare -c fs").unwrap();
        assert_eq!((&options.prefer[0], &options.ignore[0]), (&"-a".into(), &"-x".into()));
        assert_eq!(options.compare, Some("-c".into()));
        assert!(!options.expert);
    }

    #[test]
    fn the_help_has_the_version() {
        assert!(Options::command().render_help().to_string().starts_with(concat!("btdu v", env!("CARGO_PKG_VERSION"), "\n")));
    }

    #[test]
    fn the_man_page_does_not_need_a_path() {
        assert!(parse("--man").unwrap().man);
        let mut page = Vec::new();
        write_man_page(&mut page).unwrap();
        let page = String::from_utf8(page).unwrap();
        assert!(page.contains("min\\-resolution") && page.contains(".SH AUTHORS"));
        assert!(!page.contains("wait\\-for"), "a hidden option is in the man page");
    }

    #[test]
    fn the_export_format_comes_from_the_option_or_the_extension() {
        let export = |arguments| parse(arguments).unwrap().export();
        let some = |path: &str, format| Ok(Some(Export { path: Some(path.into()), format }));
        assert_eq!(export("fs"), Ok(None));
        assert_eq!(export("-o a.JSON fs"), some("a.JSON", ExportFormat::Json));
        assert_eq!(export("-o a.btdu fs"), some("a.btdu", ExportFormat::Binary));
        assert_eq!(export("-o a.json -F du fs"), some("a.json", ExportFormat::Du));
        assert_eq!(export("-o - fs"), Ok(Some(Export { path: None, format: ExportFormat::Json })));
        assert_eq!(export("-o - -F human fs"), Ok(Some(Export { path: None, format: ExportFormat::Human })));
        assert!(export("-o a.zip fs").is_err());
        assert!(export("-o json fs").is_err());
    }

    #[test]
    fn a_resolution_can_be_a_part_of_the_filesystem() {
        let options = parse("--min-resolution=10% fs").unwrap();
        assert_eq!(options.min_resolution.unwrap().bytes(1000), 100);
        assert_eq!(options.min_resolution.unwrap().bytes(2000), 200);
        // The size divided by the number of samples is a whole number, so 1.5 is as good as 1
        let options = parse("--min-resolution=0.15% fs").unwrap();
        assert_eq!(options.min_resolution.unwrap().bytes(1000), 1);
        let options = parse("--min-resolution=1MiB fs").unwrap();
        assert_eq!(options.min_resolution.unwrap().bytes(2000), 1 << 20);
    }
}
