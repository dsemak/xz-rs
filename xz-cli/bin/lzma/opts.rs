//! Command line argument parsing for the lzma utility.

use std::path::PathBuf;

use clap::{CommandFactory, FromArgMatches, Parser};

use xz_cli::{validate_suffix, CliConfig, LimitArgs, OperationMode, OrderedOptions, PRESET_IDS};

/// LZMA compression utility.
///
/// This is conceptually equivalent to `xz --format=lzma`.
#[derive(Parser, Debug)]
#[command(
    name = "lzma",
    version = "0.1.1",
    about = "Compress or decompress .lzma files",
    long_about = "lzma is equivalent to 'xz --format=lzma'. It supports streaming \
                 compression and decompression using the legacy .lzma container format."
)]
#[allow(clippy::struct_excessive_bools)]
pub struct LzmaOpts {
    /// Files to process
    #[arg(value_name = "FILE")]
    pub files: Vec<PathBuf>,

    /// Force compression
    #[arg(short = 'z', long = "compress", conflicts_with_all = ["decompress", "test"])]
    pub compress: bool,

    /// Force decompression
    #[arg(
        short = 'd',
        long = "decompress",
        alias = "uncompress",
        conflicts_with_all = ["compress", "test"]
    )]
    pub decompress: bool,

    /// Test compressed file integrity
    #[arg(short = 't', long = "test", conflicts_with_all = ["compress", "decompress"])]
    pub test: bool,

    /// Write to standard output and don't delete input files
    #[arg(short = 'c', long = "stdout", alias = "to-stdout")]
    pub stdout: bool,

    /// Force overwrite of output file
    #[arg(short = 'f', long = "force")]
    pub force: bool,

    /// Keep (don't delete) input files
    #[arg(short = 'k', long = "keep")]
    pub keep: bool,

    /// Verbose mode
    #[arg(short = 'v', long = "verbose", conflicts_with = "quiet")]
    pub verbose: bool,

    /// Quiet mode (suppress warnings). Use twice to suppress errors too.
    #[arg(short = 'q', long = "quiet", conflicts_with = "verbose", action = clap::ArgAction::Count)]
    pub quiet: u8,

    /// Compression preset level 0 (no compression, fastest)
    #[arg(short = '0', overrides_with_all = PRESET_IDS)]
    pub level_0: bool,

    /// Compression preset level 1 (fastest)
    #[arg(short = '1', overrides_with_all = PRESET_IDS)]
    pub level_1: bool,

    /// Compression preset level 2
    #[arg(short = '2', overrides_with_all = PRESET_IDS)]
    pub level_2: bool,

    /// Compression preset level 3
    #[arg(short = '3', overrides_with_all = PRESET_IDS)]
    pub level_3: bool,

    /// Compression preset level 4
    #[arg(short = '4', overrides_with_all = PRESET_IDS)]
    pub level_4: bool,

    /// Compression preset level 5
    #[arg(short = '5', overrides_with_all = PRESET_IDS)]
    pub level_5: bool,

    /// Compression preset level 6 (default)
    #[arg(short = '6', overrides_with_all = PRESET_IDS)]
    pub level_6: bool,

    /// Compression preset level 7
    #[arg(short = '7', overrides_with_all = PRESET_IDS)]
    pub level_7: bool,

    /// Compression preset level 8
    #[arg(short = '8', overrides_with_all = PRESET_IDS)]
    pub level_8: bool,

    /// Compression preset level 9 (best)
    #[arg(short = '9', overrides_with_all = PRESET_IDS)]
    pub level_9: bool,

    /// Use extreme compression (slower but better compression)
    #[arg(short = 'e', long = "extreme", overrides_with = "extreme")]
    pub extreme: bool,

    /// LZMA1 encoder options.
    // Like upstream, the options are given only after `=`, as in `--lzma1=preset=9e`.
    #[arg(
        long = "lzma1",
        value_name = "OPTS",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = ""
    )]
    pub lzma1: Vec<String>,

    /// Use custom suffix on compressed files
    #[arg(short = 'S', long = "suffix", value_name = "SUFFIX")]
    pub suffix: Option<String>,

    /// Use at most this many threads (ignored for .lzma; kept for CLI compatibility)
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

    /// Decompress only the first stream, ignore remaining input
    #[arg(long = "single-stream")]
    pub single_stream: bool,

    /// Don't verify the integrity check when decompressing
    #[arg(long = "ignore-check")]
    pub ignore_check: bool,

    /// Don't create sparse files when decompressing.
    #[arg(long = "no-sparse")]
    pub no_sparse: bool,

    /// Don't synchronize the output file to the storage device before removing the input file
    #[arg(long = "no-sync")]
    pub no_sync: bool,

    /// The options that upstream parses as soon as it reads them, in command line order
    #[arg(skip)]
    ordered_options: OrderedOptions,
}

impl LzmaOpts {
    /// Parses the command line arguments, exiting with a usage error if they are invalid.
    pub fn parse() -> Self {
        let matches = Self::command().get_matches();
        let mut opts = Self::from_arg_matches(&matches).unwrap_or_else(|err| err.exit());
        opts.ordered_options = OrderedOptions::from_matches(&matches);
        opts
    }

    fn operation_mode(&self) -> OperationMode {
        if self.decompress {
            OperationMode::Decompress
        } else if self.test {
            OperationMode::Test
        } else {
            OperationMode::Compress
        }
    }

    /// Build CLI configuration from the parsed options.
    ///
    /// # Errors
    ///
    /// Returns an error if a memory usage limit, the number of threads, `--suffix` or the
    /// options of `--lzma1` are invalid. Like upstream, the error of the first invalid one
    /// on the command line is reported.
    pub fn config(&self) -> Result<CliConfig, Box<dyn std::error::Error>> {
        // Like upstream, the options apply in command line order, so that `--lzma1` resets
        // the preset to the default and a later preset or `-e` forgets the filter chain.
        let chains = self.ordered_options.parse()?;
        let limits = LimitArgs {
            memlimit: self.memory.as_deref(),
            memlimit_compress: self.memlimit_compress.as_deref(),
            memlimit_decompress: self.memlimit_decompress.as_deref(),
            memlimit_mt_decompress: self.memlimit_mt_decompress.as_deref(),
            threads: self.threads.as_deref(),
        }
        .parse()?;
        if let Some(suffix) = self.suffix.as_deref() {
            validate_suffix(suffix)?;
        }
        let (level, extreme) = (chains.level(), chains.extreme());
        let (filters, block_filters) = chains.into_filters();

        Ok(CliConfig {
            mode: self.operation_mode(),
            force: self.force,
            keep: self.keep,
            stdout: self.stdout,
            verbose: self.verbose,
            very_verbose: false,
            quiet: self.quiet,
            no_warn: false,
            level,
            threads: limits.threads,
            force_mt: limits.force_mt,
            compression_memory_limit: limits.compress,
            memory_limit: limits.decompress,
            mt_memory_limit: limits.mt_decompress,
            extreme,
            format: xz_core::config::DecodeMode::Lzma,
            check: xz_core::options::IntegrityCheck::None,
            filters,
            block_filters,
            block_size: None,
            block_list: Vec::new(),
            flush_timeout: None,
            robot: false,
            suffix: self.suffix.clone(),
            single_stream: self.single_stream,
            ignore_check: self.ignore_check,
            no_adjust: self.no_adjust,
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
