//! Command line argument parsing for the unlzma utility.

use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::Parser;

use xz_cli::{validate_suffix, CliConfig, Error, LimitArgs, OperationMode};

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
    threads: Option<String>,

    /// Memory usage limit for decompression
    #[arg(
        short = 'M',
        long = "memory",
        alias = "memlimit",
        value_name = "LIMIT",
        allow_hyphen_values = true
    )]
    memory: Option<String>,

    /// Use custom suffix on compressed files
    #[arg(short = 'S', long = "suffix", value_name = "SUFFIX")]
    suffix: Option<String>,

    /// Don't create sparse files when decompressing.
    #[arg(long = "no-sparse")]
    no_sparse: bool,

    /// Don't synchronize the output file to the storage device before removing the input file
    #[arg(long = "no-sync")]
    no_sync: bool,
}

impl UnlzmaOpts {
    /// Parse command line arguments.
    pub fn parse() -> Self {
        Parser::parse()
    }

    /// Build CLI configuration from the parsed options.
    ///
    /// # Errors
    ///
    /// Returns an error if a memory usage limit, the number of threads or `--suffix` is
    /// invalid.
    pub fn config(&self) -> Result<CliConfig, Error> {
        let limits = LimitArgs {
            memlimit: self.memory.as_deref(),
            threads: self.threads.as_deref(),
            ..LimitArgs::default()
        }
        .parse()?;
        if let Some(suffix) = self.suffix.as_deref() {
            validate_suffix(suffix)?;
        }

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
            suffix: self.suffix.clone(),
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
