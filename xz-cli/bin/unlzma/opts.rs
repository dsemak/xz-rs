//! Command line argument parsing for the unlzma utility.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use clap::{CommandFactory, FromArgMatches, Parser};

use xz_cli::{CliConfig, OperationMode, OrderedOptions, ParsedOptions};

/// LZMA decompression utility.
///
/// Equivalent to `lzma --decompress`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Parser)]
#[command(
    name = "unlzma",
    version = "0.1.1",
    about = "Decompress .lzma files",
    long_about = "unlzma is equivalent to 'lzma --decompress'. It decompresses files \
                 created by lzma and removes the .lzma suffix from the filename."
)]
pub struct UnlzmaOpts {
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

    /// Use at most this many threads (ignored for .lzma; kept for CLI compatibility)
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

    /// Use custom suffix on compressed files
    #[arg(short = 'S', long = "suffix", value_name = "SUFFIX")]
    suffix: Vec<String>,

    /// Don't create sparse files when decompressing.
    #[arg(long = "no-sparse")]
    no_sparse: bool,

    /// Don't synchronize the output file to the storage device before removing the input file
    #[arg(long = "no-sync")]
    no_sync: bool,

    /// The options that upstream parses as soon as it reads them, in command line order
    #[arg(skip)]
    ordered_options: OrderedOptions,
}

impl UnlzmaOpts {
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

    /// Build CLI configuration from the parsed options.
    ///
    /// # Errors
    ///
    /// Returns an error if a memory usage limit, the number of threads or `--suffix` is
    /// invalid. Like upstream, the error of the first invalid one on the command line is
    /// reported.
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
            format: xz_core::config::DecodeMode::Lzma,
            check: xz_core::options::IntegrityCheck::None,
            filters: Vec::new(),
            block_filters: BTreeMap::new(),
            block_size: None,
            block_list: Vec::new(),
            flush_timeout: None,
            robot: false,
            suffix: self.suffix.last().cloned(),
            single_stream: false,
            ignore_check: false,
            no_adjust: false,
            sparse: !self.no_sparse,
            synchronous: !self.no_sync,
            refuse_terminal: true,
            report_short_input_truncated: false,
        })
    }

    /// Files supplied on the command line.
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }
}
