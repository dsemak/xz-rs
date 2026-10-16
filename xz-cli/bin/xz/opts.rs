//! Command line argument parsing for xz utility

use std::path::{Path, PathBuf};

use clap::Parser;

use xz_cli::{validate_suffix, CliConfig, Error, LimitArgs, OperationMode};
use xz_core::{config::DecodeMode, options::IntegrityCheck};

/// Modern XZ compression utility
///
/// A modern Rust implementation of the xz compression utility, compatible with
/// the original xz but with improved performance and user experience.
#[derive(Parser, Debug)]
#[command(
    name = "xz",
    version = "0.1.1",
    about = "Compress or decompress .xz files",
    long_about = "xz is a general-purpose data compression tool with command line syntax \
                 similar to gzip and bzip2. The native file format is the .xz format."
)]
#[allow(clippy::struct_excessive_bools)]
pub struct XzOpts {
    /// Files to process
    #[arg(value_name = "FILE")]
    pub files: Vec<PathBuf>,

    /// Force compression
    #[arg(short = 'z', long = "compress", conflicts_with_all = ["decompress", "test", "list"])]
    pub compress: bool,

    /// Force decompression
    #[arg(
        short = 'd',
        long = "decompress",
        alias = "uncompress",
        conflicts_with_all = ["compress", "test", "list"]
    )]
    pub decompress: bool,

    /// Test compressed file integrity
    #[arg(short = 't', long = "test", conflicts_with_all = ["compress", "decompress", "list"])]
    pub test: bool,

    /// List information about compressed files
    #[arg(short = 'l', long = "list", conflicts_with_all = ["compress", "decompress", "test"])]
    pub list: bool,

    /// Write to standard output and don't delete input files
    #[arg(short = 'c', long = "stdout", alias = "to-stdout")]
    pub stdout: bool,

    /// Force overwrite of output file
    #[arg(short = 'f', long = "force")]
    pub force: bool,

    /// Keep (don't delete) input files
    #[arg(short = 'k', long = "keep")]
    pub keep: bool,

    /// Verbose mode. Use twice to be even more verbose.
    #[arg(short = 'v', long = "verbose", conflicts_with = "quiet", action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Quiet mode (suppress warnings). Use twice to suppress errors too.
    #[arg(short = 'q', long = "quiet", conflicts_with = "verbose", action = clap::ArgAction::Count)]
    pub quiet: u8,

    /// Don't warn about unsupported check types.
    #[arg(short = 'Q', long = "no-warn")]
    pub no_warn: bool,

    /// Compression preset level 0 (no compression, fastest)
    #[arg(short = '0', group = "level")]
    pub level_0: bool,

    /// Compression preset level 1 (fastest)
    #[arg(short = '1', group = "level")]
    pub level_1: bool,

    /// Compression preset level 2
    #[arg(short = '2', group = "level")]
    pub level_2: bool,

    /// Compression preset level 3
    #[arg(short = '3', group = "level")]
    pub level_3: bool,

    /// Compression preset level 4
    #[arg(short = '4', group = "level")]
    pub level_4: bool,

    /// Compression preset level 5
    #[arg(short = '5', group = "level")]
    pub level_5: bool,

    /// Compression preset level 6 (default)
    #[arg(short = '6', group = "level")]
    pub level_6: bool,

    /// Compression preset level 7
    #[arg(short = '7', group = "level")]
    pub level_7: bool,

    /// Compression preset level 8
    #[arg(short = '8', group = "level")]
    pub level_8: bool,

    /// Compression preset level 9 (best)
    #[arg(short = '9', group = "level")]
    pub level_9: bool,

    /// Use at most this many threads
    #[arg(
        short = 'T',
        long = "threads",
        value_name = "NUM",
        allow_hyphen_values = true
    )]
    pub threads: Option<String>,

    /// Memory usage limit for compression
    #[arg(
        long = "memlimit-compress",
        value_name = "LIMIT",
        allow_hyphen_values = true
    )]
    pub memlimit_compress: Option<String>,

    /// Memory usage limit for compression and decompression
    #[arg(
        short = 'M',
        long = "memory",
        alias = "memlimit",
        value_name = "LIMIT",
        allow_hyphen_values = true
    )]
    pub memory: Option<String>,

    /// Memory usage limit for decompression
    #[arg(
        long = "memlimit-decompress",
        value_name = "LIMIT",
        allow_hyphen_values = true
    )]
    pub memlimit_decompress: Option<String>,

    /// Memory usage limit for multi-threaded decompression
    #[arg(
        long = "memlimit-mt-decompress",
        value_name = "LIMIT",
        allow_hyphen_values = true
    )]
    pub memlimit_mt_decompress: Option<String>,

    /// Disable automatic memory limit adjustment
    #[arg(long = "no-adjust")]
    pub no_adjust: bool,

    /// Use extreme compression (slower but better compression)
    #[arg(short = 'e', long = "extreme")]
    pub extreme: bool,

    /// File format to use
    #[arg(short = 'F', long = "format", value_name = "FORMAT")]
    pub format: Option<String>,

    /// Integrity check type
    #[arg(short = 'C', long = "check", value_name = "TYPE")]
    pub check: Option<String>,

    /// LZMA1 filter options used with `--format=lzma` and `--format=raw`
    #[arg(long = "lzma1", value_name = "OPTS", num_args = 0..=1, default_missing_value = "")]
    pub lzma1: Option<String>,

    /// LZMA2 filter options used with `.xz` output
    #[arg(
        long = "lzma2",
        value_name = "OPTS",
        num_args = 0..=1,
        default_missing_value = "",
        conflicts_with = "lzma1"
    )]
    pub lzma2: Option<String>,

    /// Explicit filter chain for `.xz` output
    #[arg(long = "filters", value_name = "CHAIN", conflicts_with_all = ["lzma1", "lzma2"])]
    pub filters: Option<String>,

    /// Read filenames from file (one per line)
    #[arg(
        long = "files",
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = "-",
        conflicts_with = "files0_from_file"
    )]
    pub files_from_file: Option<PathBuf>,

    /// Read filenames from file (null-terminated)
    #[arg(
        long = "files0",
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = "-",
        conflicts_with = "files_from_file"
    )]
    pub files0_from_file: Option<PathBuf>,

    /// Machine-readable output
    #[arg(long = "robot")]
    pub robot: bool,

    /// Use custom suffix on compressed files
    #[arg(short = 'S', long = "suffix", value_name = "SUFFIX")]
    pub suffix: Option<String>,

    /// Decompress only the first stream, ignore remaining input
    #[arg(long = "single-stream")]
    pub single_stream: bool,

    /// Don't verify the integrity check when decompressing
    #[arg(long = "ignore-check")]
    pub ignore_check: bool,

    /// Don't create sparse files when decompressing.
    ///
    /// Upstream `xz` attempts to create sparse output files by turning long runs
    /// of zero bytes into holes. Use this option to always write the zero bytes
    /// instead.
    #[arg(long = "no-sparse")]
    pub no_sparse: bool,

    /// Don't synchronize the output file to the storage device before removing the input file
    #[arg(long = "no-sync")]
    pub no_sync: bool,

    /// Display long help and exit
    #[arg(short = 'H', long = "long-help", action = clap::ArgAction::Help)]
    _long_help: Option<bool>,
}

impl XzOpts {
    /// Parse command line arguments
    pub fn parse() -> Self {
        Parser::parse()
    }

    /// Determine operation mode based on flags
    pub fn operation_mode(&self) -> OperationMode {
        if self.decompress {
            OperationMode::Decompress
        } else if self.test {
            OperationMode::Test
        } else if self.list {
            OperationMode::List
        } else if self.compress {
            OperationMode::Compress
        } else {
            // Auto-detect based on file extensions or default to compress
            OperationMode::Compress
        }
    }

    /// Parse the file format from the format string
    pub fn file_format(&self) -> Result<DecodeMode, Box<dyn std::error::Error>> {
        match self.format.as_deref() {
            Some("xz") => Ok(DecodeMode::Xz),
            Some("lzma") => Ok(DecodeMode::Lzma),
            Some("raw") => Ok(DecodeMode::Raw),
            Some("auto") | None => Ok(DecodeMode::Auto),
            Some(invalid) => Err(format!("{invalid}: Unknown file format type").into()),
        }
    }

    /// Parse the check type from the check string
    pub fn check_type_for_format(
        &self,
        format: DecodeMode,
    ) -> Result<IntegrityCheck, Box<dyn std::error::Error>> {
        match (format, self.check.as_deref()) {
            (DecodeMode::Lzma | DecodeMode::Raw, Some("none") | None) => Ok(IntegrityCheck::None),
            (DecodeMode::Lzma, Some(other)) => {
                Err(format!("{other}: Integrity checks are not supported in .lzma format").into())
            }
            (DecodeMode::Raw, Some(other)) => {
                Err(format!("{other}: Integrity checks are not supported in raw format").into())
            }
            (_, Some("none")) => Ok(IntegrityCheck::None),
            (_, Some("crc32")) => Ok(IntegrityCheck::Crc32),
            (_, Some("crc64") | None) => Ok(IntegrityCheck::Crc64),
            (_, Some("sha256")) => Ok(IntegrityCheck::Sha256),
            (_, Some(invalid)) => {
                Err(format!("{invalid}: Unsupported integrity check type").into())
            }
        }
    }

    /// Get the compression level from the preset flags
    pub fn compression_level(&self) -> Option<u8> {
        [
            (self.level_0, 0),
            (self.level_1, 1),
            (self.level_2, 2),
            (self.level_3, 3),
            (self.level_4, 4),
            (self.level_5, 5),
            (self.level_6, 6),
            (self.level_7, 7),
            (self.level_8, 8),
            (self.level_9, 9),
        ]
        .iter()
        .find_map(|&(flag, level)| flag.then_some(level))
    }

    /// Build CLI configuration from the parsed options
    pub fn config(&self) -> Result<CliConfig, Box<dyn std::error::Error>> {
        let limits = LimitArgs {
            memlimit: self.memory.as_deref(),
            memlimit_compress: self.memlimit_compress.as_deref(),
            memlimit_decompress: self.memlimit_decompress.as_deref(),
            memlimit_mt_decompress: self.memlimit_mt_decompress.as_deref(),
            threads: self.threads.as_deref(),
        }
        .parse()?;
        let format = self.file_format()?;
        if let Some(suffix) = self.suffix.as_deref() {
            validate_suffix(suffix)?;
        }
        let config = CliConfig {
            mode: self.operation_mode(),
            force: self.force,
            keep: self.keep,
            stdout: self.stdout,
            verbose: self.verbose > 0,
            very_verbose: self.verbose > 1,
            quiet: self.quiet,
            no_warn: self.no_warn,
            level: self.compression_level().map(u32::from),
            threads: limits.threads,
            force_mt: limits.force_mt,
            compression_memory_limit: limits.compress,
            memory_limit: limits.decompress,
            mt_memory_limit: limits.mt_decompress,
            extreme: self.extreme,
            format,
            check: self.check_type_for_format(format)?,
            lzma1: self.lzma1.clone(),
            lzma2: self.lzma2.clone(),
            filters: self.filters.clone(),
            robot: self.robot,
            suffix: self.suffix.clone(),
            single_stream: self.single_stream,
            ignore_check: self.ignore_check,
            no_adjust: self.no_adjust,
            sparse: !self.no_sparse,
            synchronous: !self.no_sync,
            refuse_terminal: true,
            report_short_input_truncated: false,
        };

        // Like upstream, this is refused before anything is processed if any input other
        // than standard input is named on the command line or in a list.
        let names_files = self.files_from_file.is_some()
            || self.files0_from_file.is_some()
            || self.files.iter().any(|file| file != Path::new("-"));
        if names_files && config.raw_format_requires_suffix() {
            return Err(Error::RawFormatRequiresSuffix.into());
        }

        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper function to create default [`XzOpts`] for testing
    fn default_opts() -> XzOpts {
        XzOpts {
            files: vec![],
            compress: false,
            decompress: false,
            test: false,
            list: false,
            stdout: false,
            force: false,
            keep: false,
            verbose: 0,
            quiet: 0,
            no_warn: false,
            level_0: false,
            level_1: false,
            level_2: false,
            level_3: false,
            level_4: false,
            level_5: false,
            level_6: false,
            level_7: false,
            level_8: false,
            level_9: false,
            threads: None,
            memlimit_compress: None,
            memory: None,
            memlimit_decompress: None,
            memlimit_mt_decompress: None,
            no_adjust: false,
            extreme: false,
            format: None,
            check: None,
            lzma1: None,
            lzma2: None,
            filters: None,
            files_from_file: None,
            files0_from_file: None,
            robot: false,
            suffix: None,
            single_stream: false,
            ignore_check: false,
            no_sparse: false,
            no_sync: false,
            _long_help: None,
        }
    }

    /// Test operation mode detection
    #[test]
    fn test_operation_mode() {
        let opts = XzOpts {
            decompress: true,
            ..default_opts()
        };
        assert_eq!(opts.operation_mode(), OperationMode::Decompress);
        let config = opts.config().unwrap();
        assert_eq!(config.mode, OperationMode::Decompress);
        assert!(!config.force);

        let opts = XzOpts {
            test: true,
            ..default_opts()
        };
        assert_eq!(opts.operation_mode(), OperationMode::Test);
        let config = opts.config().unwrap();
        assert_eq!(config.mode, OperationMode::Test);
        assert!(!config.stdout);
    }

    /// Test compression level detection from preset flags
    #[test]
    fn test_compression_level() {
        let mut opts = default_opts();

        // Test no level set
        assert_eq!(opts.compression_level(), None);

        // Test each level
        opts.level_1 = true;
        assert_eq!(opts.compression_level(), Some(1));
        opts.level_1 = false;

        opts.level_5 = true;
        assert_eq!(opts.compression_level(), Some(5));
        opts.level_5 = false;

        opts.level_9 = true;
        assert_eq!(opts.compression_level(), Some(9));
    }

    #[test]
    fn parse_accepts_aliases() {
        let opts = match XzOpts::try_parse_from([
            "xz",
            "--uncompress",
            "--to-stdout",
            "--memlimit",
            "1M",
            "file.xz",
        ]) {
            Ok(v) => v,
            Err(e) => panic!("failed to parse aliases: {e}"),
        };

        assert!(opts.decompress);
        assert!(opts.stdout);
        assert_eq!(opts.config().unwrap().memory_limit, Some(1024 * 1024));
        assert_eq!(opts.files, [PathBuf::from("file.xz")]);
    }

    #[test]
    fn parse_accepts_upstream_memlimit_flags() {
        let opts = XzOpts::try_parse_from([
            "xz",
            "--memlimit-compress=48MiB",
            "--memlimit-decompress=5MiB",
            "--memlimit-mt-decompress=3MiB",
            "--no-adjust",
            "--threads=1",
            "file.txt",
        ])
        .unwrap_or_else(|e| panic!("failed to parse upstream memlimit flags: {e}"));

        assert!(opts.no_adjust);
        assert_eq!(opts.threads.as_deref(), Some("1"));

        let config = opts
            .config()
            .unwrap_or_else(|e| panic!("failed to build config: {e}"));
        assert_eq!(config.compression_memory_limit, Some(48 * 1024 * 1024));
        assert_eq!(config.memory_limit, Some(5 * 1024 * 1024));
        assert_eq!(config.mt_memory_limit, Some(3 * 1024 * 1024));
        assert_eq!(config.threads, Some(1));
        assert!(config.no_adjust);
    }

    #[test]
    fn parse_accepts_filters_chain() {
        let opts = XzOpts::try_parse_from([
            "xz",
            "--filters=delta:dist=4 lzma2:dict=64KiB,nice=32,mode=fast",
            "file.txt",
        ])
        .unwrap_or_else(|e| panic!("failed to parse --filters: {e}"));

        assert_eq!(
            opts.filters.as_deref(),
            Some("delta:dist=4 lzma2:dict=64KiB,nice=32,mode=fast")
        );
    }

    #[test]
    fn generic_memlimit_populates_compress_and_decompress_limits() {
        let opts = XzOpts::try_parse_from(["xz", "--memlimit", "1MiB", "file.txt"])
            .unwrap_or_else(|e| panic!("failed to parse --memlimit: {e}"));

        let config = opts
            .config()
            .unwrap_or_else(|e| panic!("failed to build config: {e}"));
        assert_eq!(config.compression_memory_limit, Some(1024 * 1024));
        assert_eq!(config.memory_limit, Some(1024 * 1024));
        assert_eq!(config.mt_memory_limit, Some(1024 * 1024));
    }

    /// Test `--lzma2[=OPTS]` is accepted and stored in CLI config.
    #[test]
    fn parse_accepts_lzma2_options() {
        let opts = XzOpts::try_parse_from(["xz", "--lzma2=preset=0", "file.txt"])
            .unwrap_or_else(|e| panic!("failed to parse --lzma2: {e}"));

        assert_eq!(opts.lzma2.as_deref(), Some("preset=0"));

        let config = opts
            .config()
            .unwrap_or_else(|e| panic!("failed to build config: {e}"));
        assert_eq!(config.lzma2.as_deref(), Some("preset=0"));
    }

    /// Test that `--verbose` may be given more than once, which makes `--list` show the
    /// details of each block.
    #[test]
    fn verbose_twice_is_very_verbose() {
        for (args, verbose, very_verbose) in [
            (&["xz", "file.xz"][..], false, false),
            (&["xz", "-v", "file.xz"][..], true, false),
            (&["xz", "-vv", "file.xz"][..], true, true),
            (&["xz", "--verbose", "-lv", "file.xz"][..], true, true),
        ] {
            let config = XzOpts::try_parse_from(args)
                .unwrap_or_else(|e| panic!("failed to parse {args:?}: {e}"))
                .config()
                .unwrap_or_else(|e| panic!("failed to build config: {e}"));
            assert_eq!(config.verbose, verbose, "{args:?}");
            assert_eq!(config.very_verbose, very_verbose, "{args:?}");
        }
    }
}
