//! Command line argument parsing for the xzdec utility.

use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::Parser;

use xz_cli::{CliConfig, Error, LimitArgs, OperationMode};

/// Small .xz decompressor
///
/// xzdec is a liblzma-based decompression-only tool for .xz (and only .xz) files.
/// xzdec is intended to work as a drop-in replacement for xz(1) in the most common
/// situations where a script has been written to use xz --decompress --stdout.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Parser)]
#[command(
    name = "xzdec",
    version = "0.1.1",
    about = "Small .xz decompressor",
    long_about = "xzdec is a liblzma-based decompression-only tool for .xz (and only .xz) files. \
                 xzdec is intended to work as a drop-in replacement for xz(1) in the most common \
                 situations where a script has been written to use xz --decompress --stdout."
)]
pub struct XzDecOpts {
    /// Files to decompress
    #[arg(value_name = "FILE")]
    files: Vec<PathBuf>,

    /// Ignored for xz(1) compatibility. xzdec supports only decompression.
    #[arg(short = 'd', long = "decompress", alias = "uncompress")]
    decompress: bool,

    /// Ignored for xz(1) compatibility. xzdec never creates or removes any files.
    #[arg(short = 'k', long = "keep")]
    keep: bool,

    /// Ignored for xz(1) compatibility. xzdec always writes the decompressed data to standard output.
    #[arg(short = 'c', long = "stdout", alias = "to-stdout")]
    stdout: bool,

    /// Memory usage limit for decompression
    #[arg(
        short = 'M',
        long = "memory",
        alias = "memlimit",
        value_name = "LIMIT",
        allow_hyphen_values = true
    )]
    memory: Option<String>,

    /// Suppress errors when specified twice
    #[arg(short = 'q', long = "quiet", action = clap::ArgAction::Count)]
    pub quiet: u8,

    /// Ignored for xz(1) compatibility. xzdec never uses the exit status 2.
    #[arg(short = 'Q', long = "no-warn")]
    no_warn: bool,
}

impl XzDecOpts {
    /// Parse command line arguments
    pub fn parse() -> Self {
        Parser::parse()
    }

    /// Build CLI configuration from the parsed options
    ///
    /// # Errors
    ///
    /// Returns an error if the memory usage limit is invalid.
    pub fn config(&self) -> Result<CliConfig, Error> {
        let limits = LimitArgs {
            memlimit: self.memory.as_deref(),
            ..LimitArgs::default()
        }
        .parse()?;

        Ok(CliConfig {
            mode: OperationMode::Cat,
            force: false,
            keep: true,
            stdout: true,
            verbose: false,
            very_verbose: false,
            quiet: self.quiet,
            // Upstream xzdec has no warnings; main() reports those of the shared pipeline the
            // way upstream does.
            no_warn: false,
            level: None,
            threads: None,
            force_mt: false,
            compression_memory_limit: None,
            memory_limit: limits.decompress,
            mt_memory_limit: None,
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
            // Always writes to stdout; sparse output and synchronizing are not applicable.
            sparse: false,
            synchronous: false,
            // Unlike xz, upstream xzdec reads compressed data from a terminal too.
            refuse_terminal: false,
            // Upstream xzdec leaves recognizing the format to its `.xz` decoder, which needs
            // the whole stream header first.
            report_short_input_truncated: true,
        })
    }

    /// Files supplied on the command line
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// Check if quiet mode is enabled (suppress errors when -q specified twice)
    #[cfg(test)]
    pub fn is_quiet(&self) -> bool {
        self.quiet >= 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test basic configuration
    #[test]
    fn config_sets_cat_mode_and_stdout() {
        let opts = XzDecOpts {
            files: vec![PathBuf::from("input.xz")],
            decompress: false,
            keep: false,
            stdout: false,
            memory: Some("1024".to_string()),
            quiet: 0,
            no_warn: false,
        };

        let config = opts.config().unwrap();
        assert_eq!(config.mode, OperationMode::Cat);
        assert!(config.stdout);
        assert!(config.keep);
        assert!(!config.verbose);
        assert_eq!(config.memory_limit, Some(1024));
        // Like upstream xzdec, compressed data is read from a terminal too.
        assert!(!config.refuse_terminal);
        assert!(config.report_short_input_truncated);
    }

    /// Test memory limit parsing
    #[test]
    fn parse_from_args_reads_memory_limit() {
        let opts = XzDecOpts::try_parse_from(["xzdec", "-M", "512K", "input.xz"]).unwrap();

        assert_eq!(opts.files(), [PathBuf::from("input.xz")]);
        assert_eq!(opts.config().unwrap().memory_limit, Some(512 * 1024));
        assert!(!opts.is_quiet());
    }

    /// Test quiet mode
    #[test]
    fn quiet_mode_requires_double_q() {
        let opts = XzDecOpts::try_parse_from(["xzdec", "-q", "input.xz"]).unwrap();
        assert!(!opts.is_quiet());

        let opts = XzDecOpts::try_parse_from(["xzdec", "-qq", "input.xz"]).unwrap();
        assert!(opts.is_quiet());
    }

    /// Test compatibility options are ignored
    #[test]
    fn compatibility_options_are_ignored() {
        let opts =
            XzDecOpts::try_parse_from(["xzdec", "-d", "-k", "-c", "-Q", "input.xz"]).unwrap();

        assert_eq!(opts.files(), [PathBuf::from("input.xz")]);
        // These options should be parsed but ignored in behavior
        assert!(opts.decompress);
        assert!(opts.keep);
        assert!(opts.stdout);
        assert!(opts.no_warn);
    }

    #[test]
    fn parse_accepts_aliases() {
        let opts = match XzDecOpts::try_parse_from([
            "xzdec",
            "--uncompress",
            "--to-stdout",
            "--memlimit",
            "512K",
            "input.xz",
        ]) {
            Ok(v) => v,
            Err(e) => panic!("failed to parse aliases: {e}"),
        };

        assert_eq!(opts.files(), [PathBuf::from("input.xz")]);
        assert!(opts.decompress);
        assert!(opts.stdout);
        assert_eq!(opts.config().unwrap().memory_limit, Some(512 * 1024));
    }
}
