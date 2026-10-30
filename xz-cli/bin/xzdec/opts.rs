//! Command line argument parsing for the xzdec and lzmadec utilities.

use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::{CommandFactory, FromArgMatches, Parser};

use xz_cli::{CliConfig, Limits, MemlimitOption, OperationMode};
use xz_core::config::DecodeMode;

/// A small decompressor built from the code of `xzdec`, which decompresses one file format.
///
/// Like upstream, which builds `lzmadec` from the source of `xzdec`, the programs differ
/// only in the file format and in the texts naming it.
pub struct Tool {
    /// Name of the program if the arguments of the process lack it
    pub name: &'static str,
    /// The only file format that is decompressed
    pub format: DecodeMode,
    /// Short description of the program in its help text
    pub about: &'static str,
    /// Long description of the program in its help text
    pub long_about: &'static str,
}

/// Command line options of a small decompressor (see [`Tool`])
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Parser)]
#[command(version = "0.1.1")]
pub struct XzDecOpts {
    /// Files to decompress
    #[arg(value_name = "FILE")]
    files: Vec<PathBuf>,

    /// Ignored for xz(1) compatibility. Only decompression is supported.
    #[arg(short = 'd', long = "decompress", alias = "uncompress")]
    decompress: bool,

    /// Ignored for xz(1) compatibility. Files are never created or removed.
    #[arg(short = 'k', long = "keep")]
    keep: bool,

    /// Ignored for xz(1) compatibility. The decompressed data is always written to standard
    /// output.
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
    memory: Vec<String>,

    /// Suppress errors when specified twice
    #[arg(short = 'q', long = "quiet", action = clap::ArgAction::Count)]
    pub quiet: u8,

    /// Ignored for xz(1) compatibility. The exit status 2 is never used.
    #[arg(short = 'Q', long = "no-warn")]
    no_warn: bool,
}

impl XzDecOpts {
    /// Parses the arguments of the process as the options of `tool`, printing the help text
    /// or the version, or reporting an invalid option, and exiting if they ask for it.
    pub fn parse_for(tool: &Tool) -> Self {
        let mut command = Self::command()
            .name(tool.name)
            .about(tool.about)
            .long_about(tool.long_about);
        let mut matches = command.get_matches_mut();
        Self::from_arg_matches_mut(&mut matches)
            .unwrap_or_else(|err| err.format(&mut command).exit())
    }

    /// Build CLI configuration from the parsed options for decompressing `format`
    ///
    /// # Errors
    ///
    /// Returns an error if the memory usage limit is invalid. Like upstream `xz`, the first
    /// invalid one is reported, and the last one is used.
    pub fn config(&self, format: DecodeMode) -> Result<CliConfig, Box<dyn std::error::Error>> {
        let mut limits = Limits::default();
        for value in &self.memory {
            limits.set_memlimit(MemlimitOption::All, value)?;
        }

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
            // Like upstream, only one format is decompressed.
            format,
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
            // Like upstream, the format is recognized by the decoder, which reports input too
            // short to hold an `.xz` stream header as truncated and accepts every `.lzma`
            // header that it can decode.
            leave_format_to_decoder: true,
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
        let opts = XzDecOpts::try_parse_from(["xzdec", "-M", "1024", "input.xz"]).unwrap();

        let config = opts.config(DecodeMode::Xz).unwrap();
        assert_eq!(config.mode, OperationMode::Cat);
        assert!(config.stdout);
        assert!(config.keep);
        assert!(!config.verbose);
        assert_eq!(config.memory_limit, Some(1024));
        // Like upstream xzdec, compressed data is read from a terminal too.
        assert!(!config.refuse_terminal);
        assert!(config.leave_format_to_decoder);
        assert_eq!(config.format, DecodeMode::Xz);
    }

    /// Test that only the format of the tool is decompressed, like upstream `lzmadec`
    #[test]
    fn config_uses_format_of_tool() {
        let opts = XzDecOpts::try_parse_from(["lzmadec", "input.lzma"]).unwrap();

        let config = opts.config(DecodeMode::Lzma).unwrap();
        assert_eq!(config.format, DecodeMode::Lzma);
        assert_eq!(config.mode, OperationMode::Cat);
        assert!(config.leave_format_to_decoder);
    }

    /// Test memory limit parsing
    #[test]
    fn parse_from_args_reads_memory_limit() {
        let opts = XzDecOpts::try_parse_from(["xzdec", "-M", "512K", "input.xz"]).unwrap();

        assert_eq!(opts.files(), [PathBuf::from("input.xz")]);
        assert_eq!(
            opts.config(DecodeMode::Xz).unwrap().memory_limit,
            Some(512 * 1024)
        );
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
        assert_eq!(
            opts.config(DecodeMode::Xz).unwrap().memory_limit,
            Some(512 * 1024)
        );
    }
}
