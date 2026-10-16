//! Command line argument parsing for xz utility

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::builder::{OsStringValueParser, TypedValueParser};
use clap::{Args, CommandFactory, FromArgMatches, Parser};

use xz_cli::argfiles::{ListSource, NameList, STDIN_LIST_ARG};
use xz_cli::{
    parse_block_list, parse_block_size, parse_check, parse_flush_timeout, parse_format, CliConfig,
    Error, OperationMode, OrderedOptions, ParsedOptions, PRESET_IDS,
};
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

    /// Use at most this many threads
    #[arg(
        short = 'T',
        long = "threads",
        value_name = "NUM",
        allow_hyphen_values = true
    )]
    pub threads: Vec<String>,

    /// Memory usage limit for compression
    #[arg(
        long = "memlimit-compress",
        value_name = "LIMIT",
        allow_hyphen_values = true
    )]
    pub memlimit_compress: Vec<String>,

    /// Memory usage limit for compression and decompression
    #[arg(
        short = 'M',
        long = "memory",
        alias = "memlimit",
        value_name = "LIMIT",
        allow_hyphen_values = true
    )]
    pub memory: Vec<String>,

    /// Memory usage limit for decompression
    #[arg(
        long = "memlimit-decompress",
        value_name = "LIMIT",
        allow_hyphen_values = true
    )]
    pub memlimit_decompress: Vec<String>,

    /// Memory usage limit for multi-threaded decompression
    #[arg(
        long = "memlimit-mt-decompress",
        value_name = "LIMIT",
        allow_hyphen_values = true
    )]
    pub memlimit_mt_decompress: Vec<String>,

    /// Disable automatic memory limit adjustment
    #[arg(long = "no-adjust")]
    pub no_adjust: bool,

    /// Use extreme compression (slower but better compression)
    #[arg(short = 'e', long = "extreme", overrides_with = "extreme")]
    pub extreme: bool,

    /// File format to use
    #[arg(short = 'F', long = "format", value_name = "FORMAT")]
    pub format: Vec<String>,

    /// Integrity check type
    #[arg(short = 'C', long = "check", value_name = "TYPE")]
    pub check: Vec<String>,

    /// Options that set the filter chains
    #[command(flatten)]
    pub filter_args: FilterArgs,

    /// Start a new .xz block after every SIZE bytes of input; use this to set the block size
    /// for threaded compression
    #[arg(long = "block-size", value_name = "SIZE", allow_hyphen_values = true)]
    pub block_size: Vec<String>,

    /// Start a new .xz block after the given comma-separated intervals of uncompressed data;
    /// optionally, specify a filter chain number (0-9) followed by a ':' before the
    /// uncompressed data size
    #[arg(long = "block-list", value_name = "BLOCKS", allow_hyphen_values = true)]
    pub block_list: Vec<String>,

    /// When compressing, if more than NUM milliseconds has passed since the previous flush
    /// and reading more input would block, all pending data is flushed out
    #[arg(long = "flush-timeout", value_name = "NUM", allow_hyphen_values = true)]
    pub flush_timeout: Vec<String>,

    /// Read filenames from file (one per line)
    #[arg(
        long = "files",
        value_name = "FILE",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = STDIN_LIST_ARG,
        value_parser = list_source_parser(),
        conflicts_with = "files0_from_file"
    )]
    pub files_from_file: Option<ListSource>,

    /// Read filenames from file (null-terminated)
    #[arg(
        long = "files0",
        value_name = "FILE",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = STDIN_LIST_ARG,
        value_parser = list_source_parser(),
        conflicts_with = "files_from_file"
    )]
    pub files0_from_file: Option<ListSource>,

    /// Machine-readable output
    #[arg(long = "robot")]
    pub robot: bool,

    /// Use custom suffix on compressed files
    #[arg(short = 'S', long = "suffix", value_name = "SUFFIX")]
    pub suffix: Vec<String>,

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

    /// The options that upstream parses as soon as it reads them, in command line order
    #[arg(skip)]
    ordered_options: OrderedOptions,
}

/// Options that set the filter chains.
///
/// Like upstream, the options that add a filter take their options only after `=`, as in
/// `--lzma2=preset=9e`.
#[derive(Args, Debug, Default)]
pub struct FilterArgs {
    /// Set the filter chain from a filter chain string, such as 'x86 lzma2:preset=9e', or a
    /// preset
    #[arg(long = "filters", value_name = "FILTERS")]
    pub filters: Vec<String>,

    /// Set filter chain 1 for --block-list
    #[arg(long = "filters1", value_name = "FILTERS")]
    pub filters1: Vec<String>,

    /// Set filter chain 2 for --block-list
    #[arg(long = "filters2", value_name = "FILTERS")]
    pub filters2: Vec<String>,

    /// Set filter chain 3 for --block-list
    #[arg(long = "filters3", value_name = "FILTERS")]
    pub filters3: Vec<String>,

    /// Set filter chain 4 for --block-list
    #[arg(long = "filters4", value_name = "FILTERS")]
    pub filters4: Vec<String>,

    /// Set filter chain 5 for --block-list
    #[arg(long = "filters5", value_name = "FILTERS")]
    pub filters5: Vec<String>,

    /// Set filter chain 6 for --block-list
    #[arg(long = "filters6", value_name = "FILTERS")]
    pub filters6: Vec<String>,

    /// Set filter chain 7 for --block-list
    #[arg(long = "filters7", value_name = "FILTERS")]
    pub filters7: Vec<String>,

    /// Set filter chain 8 for --block-list
    #[arg(long = "filters8", value_name = "FILTERS")]
    pub filters8: Vec<String>,

    /// Set filter chain 9 for --block-list
    #[arg(long = "filters9", value_name = "FILTERS")]
    pub filters9: Vec<String>,

    /// Display more information about filter chains and exit
    // Every occurrence is kept with its command line index, since upstream shows the help at
    // the first one.
    #[arg(
        long = "filters-help",
        action = clap::ArgAction::Append,
        num_args = 0,
        default_missing_value = "true"
    )]
    pub filters_help: Vec<bool>,

    /// Add the LZMA1 filter, used with --format=lzma and --format=raw
    #[arg(long = "lzma1", value_name = "OPTS", num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub lzma1: Vec<String>,

    /// Add the LZMA2 filter
    #[arg(long = "lzma2", value_name = "OPTS", num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub lzma2: Vec<String>,

    /// Add the x86 BCJ filter (32-bit and 64-bit)
    #[arg(long = "x86", value_name = "OPTS", num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub x86: Vec<String>,

    /// Add the PowerPC BCJ filter (big endian only)
    #[arg(long = "powerpc", value_name = "OPTS", num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub powerpc: Vec<String>,

    /// Add the IA-64 (Itanium) BCJ filter
    #[arg(long = "ia64", value_name = "OPTS", num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub ia64: Vec<String>,

    /// Add the ARM BCJ filter
    #[arg(long = "arm", value_name = "OPTS", num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub arm: Vec<String>,

    /// Add the ARM-Thumb BCJ filter
    #[arg(long = "armthumb", value_name = "OPTS", num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub armthumb: Vec<String>,

    /// Add the ARM64 BCJ filter
    #[arg(long = "arm64", value_name = "OPTS", num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub arm64: Vec<String>,

    /// Add the SPARC BCJ filter
    #[arg(long = "sparc", value_name = "OPTS", num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub sparc: Vec<String>,

    /// Add the RISC-V BCJ filter
    #[arg(long = "riscv", value_name = "OPTS", num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub riscv: Vec<String>,

    /// Add the Delta filter
    #[arg(long = "delta", value_name = "OPTS", num_args = 0..=1, require_equals = true, default_missing_value = "")]
    pub delta: Vec<String>,
}

impl XzOpts {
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

    /// Returns the text of `--filters-help` if it is given, or the error of an option given
    /// before it (see [`OrderedOptions::filters_help`]).
    pub fn filters_help(&self) -> Option<Result<String, Box<dyn std::error::Error>>> {
        self.ordered_options.filters_help()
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
        parse_format(self.format.last().map(String::as_str))
    }

    /// Parse the check type from the check string
    pub fn check_type_for_format(
        &self,
        format: DecodeMode,
    ) -> Result<IntegrityCheck, Box<dyn std::error::Error>> {
        match (format, self.check.last().map(String::as_str)) {
            (DecodeMode::Lzma | DecodeMode::Raw, Some("none") | None) => Ok(IntegrityCheck::None),
            (DecodeMode::Lzma, Some(other)) => {
                Err(format!("{other}: Integrity checks are not supported in .lzma format").into())
            }
            (DecodeMode::Raw, Some(other)) => {
                Err(format!("{other}: Integrity checks are not supported in raw format").into())
            }
            (_, Some(check)) => parse_check(check),
            (_, None) => Ok(IntegrityCheck::Crc64),
        }
    }

    /// Returns `true` if `--block-list` is given but ignored because the operation isn't
    /// compressing to the `.xz` format, which upstream `xz` warns about.
    pub fn block_list_ignored(&self) -> bool {
        let compressing_to_xz = self.operation_mode() == OperationMode::Compress
            && matches!(self.file_format(), Ok(DecodeMode::Auto | DecodeMode::Xz));
        !self.block_list.is_empty() && !compressing_to_xz
    }

    /// Build CLI configuration from the parsed options, and return it with the list of
    /// input file names given with `--files` or `--files0`, if any
    ///
    /// Like upstream, the list is opened when its option is parsed (see
    /// [`OrderedOptions::parse`]), but it is read only later. `--block-list` is dropped if
    /// it is ignored (see [`Self::block_list_ignored`]). Otherwise using a filter chain
    /// other than the default one in it is an error unless the chain is set with
    /// `--filters1` to `--filters9`.
    pub fn config(&self) -> Result<(CliConfig, Option<NameList>), Box<dyn std::error::Error>> {
        // Like upstream, the error of the first invalid option on the command line is
        // reported. The values parsed in order are valid then.
        let ParsedOptions {
            chains,
            limits,
            file_list,
        } = self.ordered_options.parse()?;
        let format = self.file_format()?;
        let block_size = parse_last(&self.block_size, parse_block_size)?;
        let block_list = parse_last(&self.block_list, parse_block_list)?;
        let flush_timeout = parse_last(&self.flush_timeout, parse_flush_timeout)?;
        let block_list = block_list
            .filter(|_| !self.block_list_ignored())
            .unwrap_or_default();
        let (level, extreme) = (chains.level(), chains.extreme());
        let (filters, block_filters) = chains.into_filters();
        let config = CliConfig {
            mode: self.operation_mode(),
            force: self.force,
            keep: self.keep,
            stdout: self.stdout,
            verbose: self.verbose > 0,
            very_verbose: self.verbose > 1,
            quiet: self.quiet,
            no_warn: self.no_warn,
            level,
            threads: limits.threads,
            force_mt: limits.force_mt,
            compression_memory_limit: limits.compress,
            memory_limit: limits.decompress,
            mt_memory_limit: limits.mt_decompress,
            extreme,
            format,
            check: self.check_type_for_format(format)?,
            filters,
            block_filters,
            block_size: block_size.flatten(),
            block_list,
            flush_timeout: flush_timeout.flatten(),
            robot: self.robot,
            suffix: self.suffix.last().cloned(),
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

        // Like upstream, the lowest number of a filter chain that isn't specified is reported.
        if let Some(chain) = config
            .block_list
            .iter()
            .map(|entry| entry.chain)
            .filter(|&chain| chain != 0 && !config.block_filters.contains_key(&chain))
            .min()
        {
            return Err(Error::BlockListChainNotSpecified { chain }.into());
        }

        Ok((config, file_list))
    }
}

/// Parses each of the `values` of an option given more than once with `parse`, and returns
/// the last one, or `None` if the option isn't given.
///
/// Like upstream, every value must be valid, but only the last one is used.
fn parse_last<T>(
    values: &[String],
    parse: fn(&str) -> Result<T, Error>,
) -> Result<Option<T>, Error> {
    let mut last = None;
    for value in values {
        last = Some(parse(value)?);
    }
    Ok(last)
}

/// Returns the parser of the source of the list given with `--files` or `--files0`.
///
/// Like upstream, which declares these options with an optional argument, the list is read
/// from standard input only if no `=FILE` is given, so `--files=-` names a file. Unlike
/// clap's default parser of paths, it accepts an empty path, so that like upstream
/// `--files=` fails to open the list instead of being a usage error.
fn list_source_parser() -> impl TypedValueParser<Value = ListSource> {
    OsStringValueParser::new().map(ListSource::from_arg)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;
    use std::time::Duration;

    use xz_cli::{filters_help, format_option_error, BlockListEntry};
    use xz_core::options::{FilterConfig, FilterOptions, FilterType, LzmaOptions};

    use super::*;

    /// Returns the configuration for the command line arguments `args`, which don't include
    /// the program name.
    fn config(args: &[&str]) -> CliConfig {
        XzOpts::try_parse_from([&["xz"], args].concat())
            .unwrap_or_else(|e| panic!("failed to parse {args:?}: {e}"))
            .config()
            .unwrap_or_else(|e| panic!("failed to build config for {args:?}: {e}"))
            .0
    }

    /// Returns the message of the error of the configuration for the command line arguments
    /// `args`, which don't include the program name.
    fn config_error(args: &[&str]) -> String {
        match XzOpts::try_parse_from([&["xz"], args].concat())
            .unwrap_or_else(|e| panic!("failed to parse {args:?}: {e}"))
            .config()
        {
            Ok(config) => panic!("{args:?} was accepted: {config:?}"),
            Err(err) => format_option_error("xz", &*err),
        }
    }

    /// Returns the filter types of `filters`.
    fn filter_types(filters: &[FilterConfig]) -> Vec<FilterType> {
        filters.iter().map(|filter| filter.filter_type).collect()
    }

    /// Returns the dictionary size of the LZMA filter `filter`.
    fn dict_size(filter: &FilterConfig) -> u32 {
        match &filter.options {
            Some(FilterOptions::Lzma(options)) => options.dict_size,
            other => panic!("not LZMA options: {other:?}"),
        }
    }

    /// Returns the dictionary size of the preset `level`.
    fn preset_dict_size(level: u32) -> u32 {
        let preset = xz_core::options::Compression::try_from(level).unwrap();
        let options = xz_core::options::lzma1::Lzma1Options::from_preset(preset).unwrap();
        LzmaOptions::from(&options).dict_size
    }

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
            threads: Vec::new(),
            memlimit_compress: Vec::new(),
            memory: Vec::new(),
            memlimit_decompress: Vec::new(),
            memlimit_mt_decompress: Vec::new(),
            no_adjust: false,
            extreme: false,
            format: Vec::new(),
            check: Vec::new(),
            filter_args: FilterArgs::default(),
            block_size: Vec::new(),
            block_list: Vec::new(),
            flush_timeout: Vec::new(),
            files_from_file: None,
            files0_from_file: None,
            robot: false,
            suffix: Vec::new(),
            single_stream: false,
            ignore_check: false,
            no_sparse: false,
            no_sync: false,
            _long_help: None,
            ordered_options: OrderedOptions::default(),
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
        let config = opts.config().unwrap().0;
        assert_eq!(config.mode, OperationMode::Decompress);
        assert!(!config.force);

        let opts = XzOpts {
            test: true,
            ..default_opts()
        };
        assert_eq!(opts.operation_mode(), OperationMode::Test);
        let config = opts.config().unwrap().0;
        assert_eq!(config.mode, OperationMode::Test);
        assert!(!config.stdout);
    }

    /// Test that the presets may be given more than once, the last one being used like in
    /// upstream.
    #[test]
    fn test_compression_level() {
        for (args, level, extreme) in [
            (&[][..], None, false),
            (&["-1"], Some(1), false),
            (&["-1", "-9"], Some(9), false),
            (&["-9", "-1", "-9"], Some(9), false),
            (&["-5e"], Some(5), true),
            (&["-e", "-3", "--extreme", "-e"], Some(3), true),
        ] {
            let config = config(args);
            assert_eq!((config.level, config.extreme), (level, extreme), "{args:?}");
            assert!(config.filters.is_empty(), "{args:?}");
        }
    }

    /// Test that the filter options build the filter chain in command line order, that a
    /// filter option resets the preset and a later preset forgets the chain, and that
    /// `--filters` replaces the chain, like upstream.
    #[test]
    fn filter_options_build_chain_in_order() {
        let parsed = config(&["-9", "--x86", "--delta=dist=4", "--lzma2=preset=1", "-e"]);
        assert_eq!((parsed.level, parsed.extreme), (None, true));
        assert!(parsed.filters.is_empty());

        let parsed = config(&[
            "-9e",
            "--x86=start=16",
            "--delta=dist=4",
            "--lzma2=preset=1",
        ]);
        assert_eq!((parsed.level, parsed.extreme), (None, false));
        assert_eq!(
            filter_types(&parsed.filters),
            [FilterType::X86, FilterType::Delta, FilterType::Lzma2]
        );
        assert_eq!(dict_size(&parsed.filters[2]), preset_dict_size(1));

        for (args, expected) in [
            (
                &["--powerpc", "--ia64", "--arm", "--lzma2"][..],
                &[
                    FilterType::PowerPc,
                    FilterType::Ia64,
                    FilterType::Arm,
                    FilterType::Lzma2,
                ][..],
            ),
            (
                &["--armthumb", "--sparc", "--riscv", "--lzma1"],
                &[
                    FilterType::ArmThumb,
                    FilterType::Sparc,
                    FilterType::RiscV,
                    FilterType::Lzma1,
                ],
            ),
            (
                &["--x86", "--filters=delta lzma2", "--arm64", "--lzma2"],
                &[FilterType::Arm64, FilterType::Lzma2],
            ),
            (
                &["--x86", "--filters=delta lzma2"],
                &[FilterType::Delta, FilterType::Lzma2],
            ),
        ] {
            assert_eq!(filter_types(&config(args).filters), expected, "{args:?}");
        }
    }

    /// Test that the filter options take their options only after `=` like upstream, so that
    /// the next argument is a file.
    #[test]
    fn filter_options_require_equals() {
        let opts = XzOpts::try_parse_from(["xz", "--lzma2", "dict=1MiB", "--x86="]).unwrap();
        assert_eq!(opts.files, [PathBuf::from("dict=1MiB")]);
        let config = opts.config().unwrap().0;
        assert_eq!(
            filter_types(&config.filters),
            [FilterType::Lzma2, FilterType::X86]
        );
        assert_eq!(dict_size(&config.filters[0]), preset_dict_size(6));
    }

    /// Test that invalid filter options are reported like upstream.
    #[test]
    fn filter_option_errors() {
        assert_eq!(
            config_error(&["--lzma2=foo"]),
            "xz: foo: Options must be 'name=value' pairs separated with commas"
        );
        assert_eq!(
            config_error(&["--x86", "--x86", "--x86", "--x86", "--lzma2"]),
            "xz: Maximum number of filters is four"
        );
        assert_eq!(
            config_error(&["--filters=lzma2:foo=1"]),
            "xz: Error in --filters=FILTERS option:\nxz: lzma2:foo=1\nxz:       ^\n\
             xz: Unknown option name"
        );
        assert_eq!(
            config_error(&["--filters9=lzma1"]),
            "xz: Error in --filters9=FILTERS option:\nxz: lzma1\nxz: ^\n\
             xz: This filter cannot be used in the .xz format"
        );
    }

    /// Test that the error of the first invalid option on the command line is reported like
    /// upstream, whatever the kind of the options, and that a filter chain string with a
    /// newline is printed as is.
    #[test]
    fn first_invalid_option_is_reported() {
        let not_integer = "xz: foo: Value is not a non-negative decimal integer";
        let not_pairs = "xz: foo: Options must be 'name=value' pairs separated with commas";
        for (args, expected) in [
            (&["-T", "foo", "--lzma2=foo"][..], not_integer),
            (&["--lzma2=foo", "-T", "foo"], not_pairs),
            (&["-M", "foo", "--x86=start=foo"], not_integer),
            (
                &["--format=bar", "--lzma2=foo"],
                "xz: bar: Unknown file format type",
            ),
            (&["--lzma2=foo", "--format=bar"], not_pairs),
            (
                &["-C", "bar", "-F", "lzma"],
                "xz: bar: Unsupported integrity check type",
            ),
            (
                &["-S", "a/b", "--filters=foo"],
                "xz: a/b: Invalid filename suffix",
            ),
            (&["--flush-timeout=foo", "--block-size=bar"], not_integer),
        ] {
            assert_eq!(config_error(args), expected, "{args:?}");
        }

        assert_eq!(
            config_error(&["--filters=x86\nlzma2"]),
            "xz: Error in --filters=FILTERS option:\nxz: x86\nlzma2\nxz: ^\n\
             xz: Unknown filter name"
        );
    }

    /// Test that `--filters-help` is shown with the introduction unless `--robot` is given
    /// before it, and that errors in the options before it are reported instead, but not
    /// those after it, like upstream, which shows the help at the first `--filters-help`.
    #[test]
    fn filters_help_follows_command_line_order() {
        let help = |args: &[&str]| {
            XzOpts::try_parse_from([&["xz"], args].concat())
                .unwrap()
                .filters_help()
        };
        assert!(help(&["-9"]).is_none());

        let intro = filters_help(false).unwrap();
        let robot = filters_help(true).unwrap();
        for (args, expected) in [
            (&["--filters-help"][..], &intro),
            (&["--filters-help", "--robot"], &intro),
            (&["--robot", "--filters-help"], &robot),
            (&["--filters-help", "--lzma2=foo"], &intro),
            (&["--filters-help", "-T", "foo"], &intro),
            (&["--filters-help", "--lzma2=foo", "--filters-help"], &intro),
            (&["--robot", "--filters-help", "--filters-help"], &robot),
        ] {
            assert_eq!(help(args).unwrap().unwrap(), *expected, "{args:?}");
        }
        for (args, expected) in [
            (
                &["--lzma2=foo", "--filters-help"][..],
                "foo: Options must be 'name=value' pairs separated with commas",
            ),
            (
                &["-M", "foo", "--filters-help"],
                "foo: Value is not a non-negative decimal integer",
            ),
            (
                &["-T", "foo", "--filters-help", "--filters-help"],
                "foo: Value is not a non-negative decimal integer",
            ),
        ] {
            assert_eq!(
                help(args).unwrap().unwrap_err().to_string(),
                expected,
                "{args:?}"
            );
        }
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
        assert_eq!(opts.config().unwrap().0.memory_limit, Some(1024 * 1024));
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
        assert_eq!(opts.threads, ["1"]);

        let config = opts
            .config()
            .unwrap_or_else(|e| panic!("failed to build config: {e}"))
            .0;
        assert_eq!(config.compression_memory_limit, Some(48 * 1024 * 1024));
        assert_eq!(config.memory_limit, Some(5 * 1024 * 1024));
        assert_eq!(config.mt_memory_limit, Some(3 * 1024 * 1024));
        assert_eq!(config.threads, Some(1));
        assert!(config.no_adjust);
    }

    #[test]
    fn parse_accepts_filters_chain() {
        let config = config(&[
            "--filters=delta:dist=4 lzma2:dict=64KiB,nice=32,mode=fast",
            "--filters3=x86--lzma2:preset=1",
            "file.txt",
        ]);

        assert_eq!(
            filter_types(&config.filters),
            [FilterType::Delta, FilterType::Lzma2]
        );
        assert_eq!(dict_size(&config.filters[1]), 64 << 10);
        assert_eq!(
            config.block_filters.keys().copied().collect::<Vec<_>>(),
            [3]
        );
        assert_eq!(
            filter_types(&config.block_filters[&3]),
            [FilterType::X86, FilterType::Lzma2]
        );
    }

    #[test]
    fn generic_memlimit_populates_compress_and_decompress_limits() {
        let opts = XzOpts::try_parse_from(["xz", "--memlimit", "1MiB", "file.txt"])
            .unwrap_or_else(|e| panic!("failed to parse --memlimit: {e}"));

        let config = opts
            .config()
            .unwrap_or_else(|e| panic!("failed to build config: {e}"))
            .0;
        assert_eq!(config.compression_memory_limit, Some(1024 * 1024));
        assert_eq!(config.memory_limit, Some(1024 * 1024));
        assert_eq!(config.mt_memory_limit, Some(1024 * 1024));
    }

    /// Test `--lzma2[=OPTS]` is accepted and stored in CLI config.
    #[test]
    fn parse_accepts_lzma2_options() {
        let config = config(&["--lzma2=preset=0", "file.txt"]);

        assert_eq!(filter_types(&config.filters), [FilterType::Lzma2]);
        assert_eq!(dict_size(&config.filters[0]), preset_dict_size(0));
    }

    /// Test that the block and flush options are stored in the configuration, and that
    /// `--block-list` is dropped unless compressing to `.xz`.
    #[test]
    fn parse_block_and_flush_options() {
        let block_list = |sizes: &[u64]| -> Vec<BlockListEntry> {
            sizes
                .iter()
                .map(|&size| BlockListEntry {
                    chain: 0,
                    size: NonZeroU64::new(size).unwrap(),
                })
                .collect()
        };
        let parsed = config(&[
            "--block-size=1MiB",
            "--block-list=0:5,7,0",
            "--flush-timeout=50",
        ]);
        assert_eq!(parsed.block_size, NonZeroU64::new(1 << 20));
        assert_eq!(parsed.block_list, block_list(&[5, 7, u64::MAX]));
        assert_eq!(parsed.flush_timeout, Some(Duration::from_millis(50)));

        let parsed = config(&["--block-size=0", "--flush-timeout=0"]);
        assert_eq!(parsed.block_size, None);
        assert_eq!(parsed.flush_timeout, None);

        for args in [
            &["-d", "--block-list=5"][..],
            &["-t", "--block-list=5"],
            &["-F", "lzma", "--block-list=1:5"],
        ] {
            let opts = XzOpts::try_parse_from([&["xz"], args].concat()).unwrap();
            assert!(opts.block_list_ignored(), "{args:?}");
            assert!(config(args).block_list.is_empty(), "{args:?}");
        }
        let opts = XzOpts::try_parse_from(["xz", "-F", "xz", "--block-list=5"]).unwrap();
        assert!(!opts.block_list_ignored());
    }

    /// Test that the last value of the block and flush options is used when they are given
    /// more than once, like in upstream, so that a filter chain in an earlier `--block-list`
    /// doesn't matter, but that every value must be valid.
    #[test]
    fn repeated_block_and_flush_options_use_last_value() {
        let config = XzOpts::try_parse_from([
            "xz",
            "--block-size=5",
            "--block-list=1:5",
            "--flush-timeout=0",
            "--block-size=7",
            "--block-list=3000",
            "--flush-timeout=50",
        ])
        .unwrap()
        .config()
        .unwrap()
        .0;
        assert_eq!(config.block_size, NonZeroU64::new(7));
        assert_eq!(
            config.block_list,
            [BlockListEntry {
                chain: 0,
                size: NonZeroU64::new(3000).unwrap()
            }]
        );
        assert_eq!(config.flush_timeout, Some(Duration::from_millis(50)));

        for args in [
            ["--block-size=bogus", "--block-size=7"],
            ["--block-list=,5", "--block-list=5"],
            ["--flush-timeout=bogus", "--flush-timeout=50"],
        ] {
            let opts = XzOpts::try_parse_from([&["xz"][..], &args].concat()).unwrap();
            assert!(opts.config().is_err(), "{args:?}");
        }
    }

    /// Test that a filter chain other than the default one in `--block-list` is an error
    /// like in upstream unless it is set with `--filters1` to `--filters9`, reporting the
    /// lowest number, and that the Blocks keep their chains.
    #[test]
    fn block_list_filter_chain_is_not_specified() {
        assert_eq!(
            config_error(&["--block-list=3:5,0:6,2:7"]),
            "xz: filter chain 2 used by --block-list but not specified with --filters2="
        );
        assert_eq!(
            config_error(&["--block-list=3:5,0:6,2:7", "--filters2=lzma2"]),
            "xz: filter chain 3 used by --block-list but not specified with --filters3="
        );

        let parsed = config(&[
            "--block-list=3:5,0:6,2:7",
            "--filters3=1",
            "--filters2=lzma2",
            "--filters5=lzma2",
        ]);
        let chains: Vec<u32> = parsed.block_list.iter().map(|entry| entry.chain).collect();
        assert_eq!(chains, [3, 0, 2]);
        assert_eq!(
            parsed.block_filters.keys().copied().collect::<Vec<_>>(),
            [2, 3, 5]
        );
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
                .unwrap_or_else(|e| panic!("failed to build config: {e}"))
                .0;
            assert_eq!(config.verbose, verbose, "{args:?}");
            assert_eq!(config.very_verbose, very_verbose, "{args:?}");
        }
    }
}
