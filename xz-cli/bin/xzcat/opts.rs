//! Command line argument parsing for the xzcat utility.

use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::Parser;

use xz_cli::{CliConfig, Error, LimitArgs, OperationMode};

/// XZ decompression and concatenation utility
///
/// This utility decompresses XZ files and writes the output to standard output.
#[derive(Debug, Parser)]
#[command(
    name = "xzcat",
    version = "0.1.1",
    about = "Decompress .xz files to stdout",
    long_about = "xzcat decompresses files and writes the output to standard output. \
                 It is equivalent to 'xz --decompress --stdout'. Multiple files \
                 are decompressed and concatenated to stdout."
)]
pub struct XzCatOpts {
    /// Files to decompress
    #[arg(value_name = "FILE")]
    files: Vec<PathBuf>,

    /// Copy input that isn't in a recognized format to standard output unchanged
    #[arg(short = 'f', long = "force")]
    force: bool,

    /// Verbose mode
    #[arg(short = 'v', long = "verbose", conflicts_with = "quiet")]
    verbose: bool,

    /// Quiet mode (suppress warnings). Use twice to suppress errors too.
    #[arg(short = 'q', long = "quiet", conflicts_with = "verbose", action = clap::ArgAction::Count)]
    pub quiet: u8,

    /// Use at most this many threads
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

    /// Decompress only the first stream, ignore remaining input
    #[arg(long = "single-stream")]
    single_stream: bool,

    /// Accepted for compatibility with xz; the output is written to standard output, so it
    /// is never synchronized
    #[arg(long = "no-sync")]
    _no_sync: bool,
}

impl XzCatOpts {
    /// Parse command line arguments
    pub fn parse() -> Self {
        Parser::parse()
    }

    /// Build CLI configuration from the parsed options
    ///
    /// # Errors
    ///
    /// Returns an error if a memory usage limit or the number of threads is invalid.
    pub fn config(&self) -> Result<CliConfig, Error> {
        let limits = LimitArgs {
            memlimit: self.memory.as_deref(),
            threads: self.threads.as_deref(),
            ..LimitArgs::default()
        }
        .parse()?;

        Ok(CliConfig {
            mode: OperationMode::Cat,
            force: self.force,
            keep: true,
            stdout: true,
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
            single_stream: self.single_stream,
            ignore_check: false,
            no_adjust: false,
            sparse: false,
            synchronous: false,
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
    fn config_sets_cat_mode_and_stdout() {
        let opts = XzCatOpts {
            files: vec![PathBuf::from("input.xz")],
            force: false,
            verbose: true,
            quiet: 0,
            threads: Some("4".to_string()),
            memory: Some("1024".to_string()),
            single_stream: false,
            _no_sync: false,
        };

        let config = opts.config().unwrap();
        assert_eq!(config.mode, OperationMode::Cat);
        assert!(config.stdout);
        assert!(config.keep);
        assert!(config.verbose);
        assert_eq!(config.threads, Some(4));
        assert_eq!(config.memory_limit, Some(1024));
    }

    #[test]
    fn parse_from_args_reads_flags() {
        let opts = XzCatOpts::try_parse_from(["xzcat", "-v", "-T", "2", "-M", "512K", "input.xz"])
            .unwrap();

        assert_eq!(opts.files(), [PathBuf::from("input.xz")]);
        assert!(opts.verbose);
        assert_eq!(opts.threads.as_deref(), Some("2"));
        assert_eq!(opts.config().unwrap().memory_limit, Some(512 * 1024));
    }

    #[test]
    fn parse_single_stream_flag() {
        let opts = XzCatOpts::try_parse_from(["xzcat", "--single-stream", "input.xz"]).unwrap();
        assert_eq!(opts.files(), [PathBuf::from("input.xz")]);
        assert!(opts.single_stream);
    }

    #[test]
    fn parse_accepts_no_sync() {
        let opts = XzCatOpts::try_parse_from(["xzcat", "--no-sync", "input"]).unwrap();
        assert_eq!(opts.files(), [PathBuf::from("input")]);
    }

    #[test]
    fn parse_accepts_memlimit_alias() {
        let opts = match XzCatOpts::try_parse_from(["xzcat", "--memlimit", "1M", "input.xz"]) {
            Ok(v) => v,
            Err(e) => panic!("failed to parse aliases: {e}"),
        };

        assert_eq!(opts.files(), [PathBuf::from("input.xz")]);
        assert_eq!(opts.config().unwrap().memory_limit, Some(1024 * 1024));
    }

    /// Ensure `-f`/`--force` is accepted and enables passthrough of unrecognized input
    /// like upstream, where xzcat is the same binary as xz.
    #[test]
    fn parse_force_flag() {
        for flag in ["-f", "--force"] {
            let opts = XzCatOpts::try_parse_from(["xzcat", flag, "input.xz"]).unwrap();
            assert_eq!(opts.files(), [PathBuf::from("input.xz")]);
            assert!(opts.config().unwrap().force);
        }

        let opts = XzCatOpts::try_parse_from(["xzcat", "input.xz"]).unwrap();
        assert!(!opts.config().unwrap().force);
    }
}
