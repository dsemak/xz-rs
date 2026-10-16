//! Command line argument parsing for the unxz utility.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use clap::{CommandFactory, FromArgMatches, Parser};

use xz_cli::{CliConfig, OperationMode, OrderedOptions, ParsedOptions};

/// XZ decompression utility
///
/// Equivalent to `xz --decompress`. Can optionally test integrity without
/// writing the decompressed output.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Parser)]
#[command(
    name = "unxz",
    version = "0.1.1",
    about = "Decompress .xz files",
    long_about = "unxz is equivalent to 'xz --decompress'. It decompresses files \
                 created by xz and removes the .xz suffix from the filename."
)]
pub struct UnxzOpts {
    /// Files to decompress
    #[arg(value_name = "FILE")]
    files: Vec<PathBuf>,

    /// Write to standard output and don't delete input files
    #[arg(short = 'c', long = "stdout", alias = "to-stdout")]
    stdout: bool,

    /// Force overwrite of output file
    #[arg(short = 'f', long = "force")]
    force: bool,

    /// Keep (don't delete) input files
    #[arg(short = 'k', long = "keep")]
    keep: bool,

    /// Verbose mode
    #[arg(short = 'v', long = "verbose")]
    verbose: bool,

    /// Quiet mode (suppress warnings). Use twice to suppress errors too.
    #[arg(short = 'q', long = "quiet", conflicts_with = "verbose", action = clap::ArgAction::Count)]
    pub quiet: u8,

    /// Test compressed file integrity
    #[arg(short = 't', long = "test")]
    test: bool,

    /// Use at most this many threads
    #[arg(
        short = 'T',
        long = "threads",
        value_name = "NUM",
        allow_hyphen_values = true
    )]
    threads: Vec<String>,

    /// Memory usage limit for decompression
    #[arg(
        short = 'M',
        long = "memory",
        alias = "memlimit",
        value_name = "LIMIT",
        allow_hyphen_values = true
    )]
    memory: Vec<String>,

    /// Don't create sparse files when decompressing.
    ///
    /// Upstream `xz` attempts to create sparse output files by turning long runs
    /// of zero bytes into holes. Use this option to always write the zero bytes
    /// instead.
    #[arg(long = "no-sparse")]
    no_sparse: bool,

    /// Don't synchronize the output file to the storage device before removing the input file
    #[arg(long = "no-sync")]
    no_sync: bool,

    /// The options that upstream parses as soon as it reads them, in command line order
    #[arg(skip)]
    ordered_options: OrderedOptions,
}

impl UnxzOpts {
    /// Parses the command line arguments, exiting with a usage error if they are invalid.
    pub fn parse() -> Self {
        Self::try_parse_from(std::env::args_os()).unwrap_or_else(|err| err.exit())
    }

    /// Parses the command line arguments `args`, which start with the name of the program.
    ///
    /// # Errors
    ///
    /// Returns the error of clap if the arguments are invalid.
    pub fn try_parse_from<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        let matches = Self::command().try_get_matches_from(args)?;
        let mut opts = Self::from_arg_matches(&matches)?;
        opts.ordered_options = OrderedOptions::from_matches(&matches);
        Ok(opts)
    }

    /// Build CLI configuration from the parsed options
    ///
    /// # Errors
    ///
    /// Returns an error if a memory usage limit or the number of threads is invalid. Like
    /// upstream, the error of the first invalid one on the command line is reported.
    pub fn config(&self) -> Result<CliConfig, Box<dyn std::error::Error>> {
        let ParsedOptions { limits, .. } = self.ordered_options.parse()?;

        let mode = if self.test {
            OperationMode::Test
        } else {
            OperationMode::Decompress
        };

        Ok(CliConfig {
            mode,
            force: self.force,
            keep: self.keep,
            stdout: self.stdout,
            verbose: self.verbose,
            very_verbose: false,
            quiet: self.quiet,
            no_warn: false,
            level: None,
            threads: limits.threads,
            force_mt: false,
            compression_memory_limit: None,
            memory_limit: limits.decompress,
            mt_memory_limit: limits.mt_decompress,
            extreme: false,
            format: xz_core::config::DecodeMode::Auto,
            check: xz_core::options::IntegrityCheck::Crc64,
            filters: Vec::new(),
            block_filters: BTreeMap::new(),
            block_size: None,
            block_list: Vec::new(),
            flush_timeout: None,
            robot: false,
            suffix: None,
            single_stream: false,
            ignore_check: false,
            no_adjust: false,
            sparse: !self.no_sparse,
            synchronous: !self.no_sync,
            refuse_terminal: true,
            report_short_input_truncated: false,
        })
    }

    /// Files supplied on the command line
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_reflects_test_mode() {
        let opts =
            UnxzOpts::try_parse_from(["unxz", "-ftv", "-T", "8", "-M", "1024", "test.xz"]).unwrap();

        let config = opts.config().unwrap();
        assert_eq!(config.mode, OperationMode::Test);
        assert!(config.force);
        assert!(config.verbose);
        assert_eq!(config.threads, Some(8));
        assert_eq!(config.memory_limit, Some(1024));
    }

    /// Test that the error of the first invalid option on the command line is reported,
    /// like upstream.
    #[test]
    fn first_invalid_option_is_reported() {
        for (args, expected) in [(["-T", "x", "-M", "y"], "x"), (["-M", "y", "-T", "x"], "y")] {
            let opts = UnxzOpts::try_parse_from([&["unxz"][..], &args].concat()).unwrap();
            assert_eq!(
                opts.config().unwrap_err().to_string(),
                format!("{expected}: Value is not a non-negative decimal integer"),
                "{args:?}"
            );
        }
    }

    #[test]
    fn parse_from_args_sets_flags() {
        let opts =
            UnxzOpts::try_parse_from(["unxz", "-cvk", "-T", "4", "-M", "1M", "file.xz"]).unwrap();

        assert_eq!(opts.files(), [PathBuf::from("file.xz")]);
        assert!(opts.stdout);
        assert!(opts.keep);
        assert!(opts.verbose);
        assert_eq!(opts.threads, ["4"]);
        assert_eq!(opts.config().unwrap().memory_limit, Some(1024 * 1024));
    }

    #[test]
    fn parse_accepts_aliases() {
        let opts = match UnxzOpts::try_parse_from([
            "unxz",
            "--to-stdout",
            "--memlimit",
            "512K",
            "file.xz",
        ]) {
            Ok(v) => v,
            Err(e) => panic!("failed to parse aliases: {e}"),
        };

        assert!(opts.stdout);
        assert_eq!(opts.config().unwrap().memory_limit, Some(512 * 1024));
        assert_eq!(opts.files(), [PathBuf::from("file.xz")]);
    }
}
