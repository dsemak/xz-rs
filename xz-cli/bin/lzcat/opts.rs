//! Command line argument parsing for the lzcat utility.

use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::Parser;

use xz_cli::{CliConfig, Error, LimitArgs, OperationMode};

/// LZMA decompression and concatenation utility.
///
/// Equivalent to `lzma --decompress --stdout`.
#[derive(Debug, Parser)]
#[command(
    name = "lzcat",
    version = "0.1.1",
    about = "Decompress .lzma files to stdout",
    long_about = "lzcat decompresses files and writes the output to standard output. \
                 It is equivalent to 'lzma --decompress --stdout'. Multiple files \
                 are decompressed and concatenated to stdout."
)]
pub struct LzCatOpts {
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

    /// Decompress only the first stream, ignore remaining input
    #[arg(long = "single-stream")]
    single_stream: bool,

    /// Accepted for compatibility with xz; the output is written to standard output, so it
    /// is never synchronized
    #[arg(long = "no-sync")]
    _no_sync: bool,
}

impl LzCatOpts {
    /// Parse command line arguments.
    pub fn parse() -> Self {
        Parser::parse()
    }

    /// Build CLI configuration from the parsed options.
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
            format: xz_core::config::DecodeMode::Lzma,
            check: xz_core::options::IntegrityCheck::None,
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

    /// Files supplied on the command line.
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify [`LzCatOpts::config`] uses the legacy `.lzma` container mode.
    #[test]
    fn config_uses_lzma_decode_mode() {
        let opts = LzCatOpts {
            files: vec![PathBuf::from("input.lzma")],
            force: false,
            verbose: false,
            quiet: 0,
            threads: Some("4".to_string()),
            memory: Some("1024".to_string()),
            single_stream: false,
            _no_sync: false,
        };

        let config = opts.config().unwrap();
        assert_eq!(config.mode, OperationMode::Cat);
        assert!(config.stdout);
        assert_eq!(config.format, xz_core::config::DecodeMode::Lzma);
    }

    /// Ensure `--no-sync` is accepted like upstream, where lzcat is the same binary as xz.
    #[test]
    fn parse_accepts_no_sync() {
        let opts = LzCatOpts::try_parse_from(["lzcat", "--no-sync", "input"]).unwrap();
        assert_eq!(opts.files(), [PathBuf::from("input")]);
    }

    /// Ensure `--memlimit` alias is accepted (upstream CLI compatibility).
    #[test]
    fn parse_accepts_memlimit_alias() {
        let opts = match LzCatOpts::try_parse_from(["lzcat", "--memlimit", "1M", "input.lzma"]) {
            Ok(v) => v,
            Err(e) => panic!("failed to parse aliases: {e}"),
        };

        assert_eq!(opts.files(), [PathBuf::from("input.lzma")]);
        assert_eq!(opts.config().unwrap().memory_limit, Some(1024 * 1024));
    }

    /// Ensure `-f`/`--force` is accepted and enables passthrough of unrecognized input
    /// like upstream, where lzcat is the same binary as lzma.
    #[test]
    fn parse_force_flag() {
        for flag in ["-f", "--force"] {
            let opts = LzCatOpts::try_parse_from(["lzcat", flag, "input.lzma"]).unwrap();
            assert_eq!(opts.files(), [PathBuf::from("input.lzma")]);
            assert!(opts.config().unwrap().force);
        }

        let opts = LzCatOpts::try_parse_from(["lzcat", "input.lzma"]).unwrap();
        assert!(!opts.config().unwrap().force);
    }
}
