//! Command line of `xz` and of the programs that are `xz` under another name, like `unxz`.
//!
//! Like upstream `xz` (`args.c`), all of these programs accept the same options, which are
//! parsed with the rules of `getopt_long()` (see [`crate::utils::getopt`]) and handled in
//! command line order as soon as they are read:
//!
//! - Of the options that override each other, the last one wins: `-d -t` tests, `-9 -1` uses
//!   the preset 1, and `-T2 -T1` uses one thread. Flags such as `-c` may be repeated.
//! - `-v` and `-q` raise and lower the verbosity, so that `-qv` cancels out.
//! - The first invalid option or value is reported, with the verbosity set by the options
//!   before it, and parsing stops there. `--help`, `--long-help`, `--version`,
//!   `--filters-help` and `--info-memory` print their text as soon as they are read.
//! - The options in the environment variables `XZ_DEFAULTS` and then `XZ_OPT` are parsed
//!   before those on the command line, where the operands in them are ignored.

mod help;
#[cfg(test)]
mod tests;

use std::ffi::{OsStr, OsString};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::time::Duration;

use xz_core::config::DecodeMode;
use xz_core::options::{BlockListEntry, FilterType, IntegrityCheck};

use crate::args::{
    parse_block_list, parse_block_size, parse_flush_timeout, Limits, MemlimitOption,
};
use crate::config::{CliConfig, OperationMode};
use crate::error::Error;
use crate::filters::{filters_help, FilterChains};
use crate::io::{print_message, validate_suffix};
use crate::utils::argfiles::{Delimiter, ListSource, NameList};
use crate::utils::getopt::{self, Arg, HasArg, LongOption, Parser, ShortOption};
use crate::utils::nonprint::{arg_text, mask_arg};

/// Environment variables with options that are parsed before those on the command line, in
/// this order.
const OPTION_VARIABLES: [&str; 2] = ["XZ_DEFAULTS", "XZ_OPT"];

/// Default verbosity, with which warnings and errors are reported.
const V_WARNING: u8 = 2;
/// Verbosity of `-v`, with which the progress of each file is reported.
const V_VERBOSE: u8 = 3;
/// Verbosity of `-vv`, with which debugging information is reported too.
const V_DEBUG: u8 = 4;

/// Program that `xz` runs as, which sets the defaults of the options like the name that
/// upstream `xz` is invoked with does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invocation {
    /// `xz`, which compresses by default.
    Xz,
    /// `unxz`, which is `xz --decompress`.
    Unxz,
    /// `xzcat`, which is `xz --decompress --stdout`.
    Xzcat,
    /// `lzma`, which is `xz --format=lzma`.
    Lzma,
    /// `unlzma`, which is `xz --format=lzma --decompress`.
    Unlzma,
    /// `lzcat`, which is `xz --format=lzma --decompress --stdout`.
    Lzcat,
}

impl Invocation {
    /// Returns the name of the program, which selects it (see [`Invocation::from_name`]).
    pub fn program_name(self) -> &'static str {
        match self {
            Invocation::Xz => "xz",
            Invocation::Unxz => "unxz",
            Invocation::Xzcat => "xzcat",
            Invocation::Lzma => "lzma",
            Invocation::Unlzma => "unlzma",
            Invocation::Lzcat => "lzcat",
        }
    }

    /// Returns the program that upstream `xz` runs as when it is invoked with the name
    /// `program` (see [`crate::progname`]).
    ///
    /// Like upstream, the file name of `program` is searched for the full names of the
    /// programs rather than for parts like `un` and `cat`, in the order `xzcat`, `unxz`,
    /// `lzcat`, `unlzma` and `lzma`, so that a link like `xz.unxz` or `lzcat2` works too.
    /// Any other name, like an empty one, is `xz`.
    pub fn from_name(program: &str) -> Self {
        const NAMES: [(&str, Invocation); 5] = [
            ("xzcat", Invocation::Xzcat),
            ("unxz", Invocation::Unxz),
            ("lzcat", Invocation::Lzcat),
            ("unlzma", Invocation::Unlzma),
            ("lzma", Invocation::Lzma),
        ];
        let file_name = program
            .rfind('/')
            .map_or(program, |separator| &program[separator + 1..]);
        NAMES
            .into_iter()
            .find(|(name, _)| file_name.contains(name))
            .map_or(Invocation::Xz, |(_, invocation)| invocation)
    }
}

/// Files to process and how to process them, as given on the command line.
#[derive(Debug)]
pub(crate) struct XzArgs {
    /// How to process the files
    pub(crate) config: CliConfig,
    /// Files named on the command line
    pub(crate) files: Vec<PathBuf>,
    /// List of further input file names given with `--files` or `--files0`, which is opened
    /// but not read yet
    pub(crate) file_list: Option<NameList>,
}

/// Why parsing the command line ended before any file is processed.
#[derive(Debug)]
pub(crate) enum Exit {
    /// `--help`, `--long-help`, `--version`, `--filters-help` or `--info-memory` asks for
    /// `text` to be printed to standard output.
    Print {
        /// Text to print
        text: String,
        /// Quiet level (see [`CliConfig::quiet`]) for reporting a write error
        quiet: u8,
    },
    /// Options are used wrongly. Like upstream, the error that `getopt_long()` reports is
    /// printed even with `-qq`, and a hint to try `--help` follows unless `-q` is given.
    Usage {
        /// Error found by `getopt_long()`, or `None` for an option that it accepts but that
        /// upstream doesn't handle (`-r`)
        error: Option<getopt::Error>,
        /// Quiet level (see [`CliConfig::quiet`])
        quiet: u8,
    },
    /// An option has an invalid value, or the options don't go together.
    Invalid {
        /// The error, worded like upstream
        error: Box<dyn std::error::Error>,
        /// Quiet level (see [`CliConfig::quiet`])
        quiet: u8,
    },
}

/// Identifiers of the options of `xz`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opt {
    /// `-0` to `-9`, `--fast` and `--best`
    Preset(u32),
    /// `-e`, `--extreme`
    Extreme,
    /// `-z`, `--compress`
    Compress,
    /// `-d`, `--decompress`, `--uncompress`
    Decompress,
    /// `-t`, `--test`
    Test,
    /// `-l`, `--list`
    List,
    /// `-k`, `--keep`
    Keep,
    /// `-f`, `--force`
    Force,
    /// `-c`, `--stdout`, `--to-stdout`
    Stdout,
    /// `--no-sync`
    NoSync,
    /// `--single-stream`
    SingleStream,
    /// `--no-sparse`
    NoSparse,
    /// `-S`, `--suffix`
    Suffix,
    /// `--files` and `--files0`, with the delimiter of the names in the list
    Files(Delimiter),
    /// `-F`, `--format`
    Format,
    /// `-C`, `--check`
    Check,
    /// `--ignore-check`
    IgnoreCheck,
    /// `--block-size`
    BlockSize,
    /// `--block-list`
    BlockList,
    /// `-M`, `--memlimit`, `--memory` and the options that set one memory usage limit
    Memlimit(MemlimitOption),
    /// `--no-adjust`
    NoAdjust,
    /// `-T`, `--threads`
    Threads,
    /// `--flush-timeout`
    FlushTimeout,
    /// `--filters`
    Filters,
    /// `--filters1` to `--filters9`, with the number of the chain
    BlockFilters(u32),
    /// `--filters-help`
    FiltersHelp,
    /// The options that add a filter to the chain, such as `--lzma2`
    Filter(FilterType),
    /// `-q`, `--quiet`
    Quiet,
    /// `-v`, `--verbose`
    Verbose,
    /// `-Q`, `--no-warn`
    NoWarn,
    /// `--robot`
    Robot,
    /// `--info-memory`
    InfoMemory,
    /// `-h`, `--help`
    Help,
    /// `-H`, `--long-help`
    LongHelp,
    /// `-V`, `--version`
    Version,
    /// `-r`, which upstream accepts in `getopt_long()` but doesn't handle, so that it fails
    /// with just the hint to try `--help`
    NotHandled,
}

/// Returns the short option `name`.
const fn short(name: u8, has_arg: HasArg, id: Opt) -> ShortOption<Opt> {
    ShortOption { name, has_arg, id }
}

/// Returns the long option `name`.
const fn long(name: &'static str, has_arg: HasArg, id: Opt) -> LongOption<Opt> {
    LongOption { name, has_arg, id }
}

/// Short options, like upstream's `cC:defF:hHlkM:qQrS:tT:vVz0123456789`.
const SHORT_OPTIONS: &[ShortOption<Opt>] = &[
    short(b'c', HasArg::No, Opt::Stdout),
    short(b'C', HasArg::Required, Opt::Check),
    short(b'd', HasArg::No, Opt::Decompress),
    short(b'e', HasArg::No, Opt::Extreme),
    short(b'f', HasArg::No, Opt::Force),
    short(b'F', HasArg::Required, Opt::Format),
    short(b'h', HasArg::No, Opt::Help),
    short(b'H', HasArg::No, Opt::LongHelp),
    short(b'l', HasArg::No, Opt::List),
    short(b'k', HasArg::No, Opt::Keep),
    short(b'M', HasArg::Required, Opt::Memlimit(MemlimitOption::All)),
    short(b'q', HasArg::No, Opt::Quiet),
    short(b'Q', HasArg::No, Opt::NoWarn),
    short(b'r', HasArg::No, Opt::NotHandled),
    short(b'S', HasArg::Required, Opt::Suffix),
    short(b't', HasArg::No, Opt::Test),
    short(b'T', HasArg::Required, Opt::Threads),
    short(b'v', HasArg::No, Opt::Verbose),
    short(b'V', HasArg::No, Opt::Version),
    short(b'z', HasArg::No, Opt::Compress),
    short(b'0', HasArg::No, Opt::Preset(0)),
    short(b'1', HasArg::No, Opt::Preset(1)),
    short(b'2', HasArg::No, Opt::Preset(2)),
    short(b'3', HasArg::No, Opt::Preset(3)),
    short(b'4', HasArg::No, Opt::Preset(4)),
    short(b'5', HasArg::No, Opt::Preset(5)),
    short(b'6', HasArg::No, Opt::Preset(6)),
    short(b'7', HasArg::No, Opt::Preset(7)),
    short(b'8', HasArg::No, Opt::Preset(8)),
    short(b'9', HasArg::No, Opt::Preset(9)),
];

/// Long options, in the order of upstream, in which GNU `getopt_long()` lists the
/// possibilities of an ambiguous abbreviation.
const LONG_OPTIONS: &[LongOption<Opt>] = &[
    long("compress", HasArg::No, Opt::Compress),
    long("decompress", HasArg::No, Opt::Decompress),
    long("uncompress", HasArg::No, Opt::Decompress),
    long("test", HasArg::No, Opt::Test),
    long("list", HasArg::No, Opt::List),
    long("keep", HasArg::No, Opt::Keep),
    long("force", HasArg::No, Opt::Force),
    long("stdout", HasArg::No, Opt::Stdout),
    long("to-stdout", HasArg::No, Opt::Stdout),
    long("no-sync", HasArg::No, Opt::NoSync),
    long("single-stream", HasArg::No, Opt::SingleStream),
    long("no-sparse", HasArg::No, Opt::NoSparse),
    long("suffix", HasArg::Required, Opt::Suffix),
    long("files", HasArg::Optional, Opt::Files(Delimiter::Line)),
    long("files0", HasArg::Optional, Opt::Files(Delimiter::Nul)),
    long("format", HasArg::Required, Opt::Format),
    long("check", HasArg::Required, Opt::Check),
    long("ignore-check", HasArg::No, Opt::IgnoreCheck),
    long("block-size", HasArg::Required, Opt::BlockSize),
    long("block-list", HasArg::Required, Opt::BlockList),
    long(
        "memlimit-compress",
        HasArg::Required,
        Opt::Memlimit(MemlimitOption::Compress),
    ),
    long(
        "memlimit-decompress",
        HasArg::Required,
        Opt::Memlimit(MemlimitOption::Decompress),
    ),
    long(
        "memlimit-mt-decompress",
        HasArg::Required,
        Opt::Memlimit(MemlimitOption::MtDecompress),
    ),
    long(
        "memlimit",
        HasArg::Required,
        Opt::Memlimit(MemlimitOption::All),
    ),
    long(
        "memory",
        HasArg::Required,
        Opt::Memlimit(MemlimitOption::All),
    ),
    long("no-adjust", HasArg::No, Opt::NoAdjust),
    long("threads", HasArg::Required, Opt::Threads),
    long("flush-timeout", HasArg::Required, Opt::FlushTimeout),
    long("extreme", HasArg::No, Opt::Extreme),
    long("fast", HasArg::No, Opt::Preset(0)),
    long("best", HasArg::No, Opt::Preset(9)),
    long("filters", HasArg::Required, Opt::Filters),
    long("filters1", HasArg::Required, Opt::BlockFilters(1)),
    long("filters2", HasArg::Required, Opt::BlockFilters(2)),
    long("filters3", HasArg::Required, Opt::BlockFilters(3)),
    long("filters4", HasArg::Required, Opt::BlockFilters(4)),
    long("filters5", HasArg::Required, Opt::BlockFilters(5)),
    long("filters6", HasArg::Required, Opt::BlockFilters(6)),
    long("filters7", HasArg::Required, Opt::BlockFilters(7)),
    long("filters8", HasArg::Required, Opt::BlockFilters(8)),
    long("filters9", HasArg::Required, Opt::BlockFilters(9)),
    long("filters-help", HasArg::No, Opt::FiltersHelp),
    long("lzma1", HasArg::Optional, Opt::Filter(FilterType::Lzma1)),
    long("lzma2", HasArg::Optional, Opt::Filter(FilterType::Lzma2)),
    long("x86", HasArg::Optional, Opt::Filter(FilterType::X86)),
    long(
        "powerpc",
        HasArg::Optional,
        Opt::Filter(FilterType::PowerPc),
    ),
    long("ia64", HasArg::Optional, Opt::Filter(FilterType::Ia64)),
    long("arm", HasArg::Optional, Opt::Filter(FilterType::Arm)),
    long(
        "armthumb",
        HasArg::Optional,
        Opt::Filter(FilterType::ArmThumb),
    ),
    long("arm64", HasArg::Optional, Opt::Filter(FilterType::Arm64)),
    long("sparc", HasArg::Optional, Opt::Filter(FilterType::Sparc)),
    long("riscv", HasArg::Optional, Opt::Filter(FilterType::RiscV)),
    long("delta", HasArg::Optional, Opt::Filter(FilterType::Delta)),
    long("quiet", HasArg::No, Opt::Quiet),
    long("verbose", HasArg::No, Opt::Verbose),
    long("no-warn", HasArg::No, Opt::NoWarn),
    long("robot", HasArg::No, Opt::Robot),
    long("info-memory", HasArg::No, Opt::InfoMemory),
    long("help", HasArg::No, Opt::Help),
    long("long-help", HasArg::No, Opt::LongHelp),
    long("version", HasArg::No, Opt::Version),
];

/// Parses the command line arguments `args` (without the program name) of `invocation`,
/// whose messages are prefixed with the name `program`, after the options in the
/// environment variables `XZ_DEFAULTS` and `XZ_OPT`, whose values `var` returns.
///
/// Like upstream, the options of each variable are split at whitespace, without any quoting,
/// and the operands in them are ignored. Like `getopt_long()`, the options end at the first
/// operand if `POSIXLY_CORRECT` is set.
///
/// # Errors
///
/// Returns why processing ends before any file: an option asks for a text to be printed,
/// an option is unknown, lacks its argument or has an invalid one, or the options don't go
/// together.
pub(crate) fn parse_args(
    invocation: Invocation,
    program: &str,
    args: Vec<OsString>,
    var: impl Fn(&str) -> Option<OsString>,
) -> Result<XzArgs, Exit> {
    let stop_at_operand = var("POSIXLY_CORRECT").is_some();
    let mut state = State::new(invocation, program);
    for name in OPTION_VARIABLES {
        if let Some(value) = var(name) {
            let parser = Parser::new(
                SHORT_OPTIONS,
                LONG_OPTIONS,
                split_environment(&value),
                stop_at_operand,
            );
            state.parse(parser, false)?;
        }
    }
    let parser = Parser::new(SHORT_OPTIONS, LONG_OPTIONS, args, stop_at_operand);
    state.parse(parser, true)?;
    state.finish()
}

/// Splits the value of an environment variable with options into arguments at whitespace,
/// like upstream `xz` does with `isspace()` in the C locale.
fn split_environment(value: &OsStr) -> Vec<OsString> {
    value
        .as_encoded_bytes()
        .split(|&byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r'))
        .filter(|arg| !arg.is_empty())
        // SAFETY: The arguments come from `value`, split at ASCII characters, which are never
        // part of a longer encoded character.
        .map(|arg| unsafe { OsStr::from_encoded_bytes_unchecked(arg) }.to_owned())
        .collect()
}

/// Settings of `xz` while its options are parsed, which mirror the global state of upstream
/// `xz`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug)]
struct State<'a> {
    /// Name of the program
    program: &'a str,
    /// Operation mode, set by `-z`, `-d`, `-t` and `-l`
    mode: OperationMode,
    /// File format, set by `--format`
    format: DecodeMode,
    /// Whether to write to standard output (`--stdout`)
    stdout: bool,
    /// Whether to overwrite files and process links (`--force`)
    force: bool,
    /// Whether to keep the input files (`--keep`)
    keep: bool,
    /// Whether to synchronize output files before removing the input files (no
    /// `--no-sync`)
    synchronous: bool,
    /// Whether to decompress only the first stream (`--single-stream`)
    single_stream: bool,
    /// Whether to create sparse files (no `--no-sparse`)
    sparse: bool,
    /// Whether to skip verifying the integrity checks (`--ignore-check`)
    ignore_check: bool,
    /// Whether to fail instead of adjusting the settings to the memory usage limit
    /// (`--no-adjust`)
    no_adjust: bool,
    /// Whether warnings keep the exit status 0 (`--no-warn`)
    no_warn: bool,
    /// Whether to use machine-parsable messages (`--robot`)
    robot: bool,
    /// Verbosity, from 0 (silent, `-qq`) to [`V_DEBUG`]
    verbosity: u8,
    /// The preset and the filter chains
    chains: FilterChains,
    /// The memory usage limits and the number of threads
    limits: Limits,
    /// Integrity check type (`--check`), or `None` for the default
    check: Option<IntegrityCheck>,
    /// Suffix of compressed files (`--suffix`)
    suffix: Option<String>,
    /// Size of the Blocks (`--block-size`), or `None` for the default
    block_size: Option<NonZeroU64>,
    /// Sizes and filter chains of the Blocks (`--block-list`), if given
    block_list: Option<Vec<BlockListEntry>>,
    /// Timeout of flushing the output (`--flush-timeout`), or `None` if disabled
    flush_timeout: Option<Duration>,
    /// List of further input file names (`--files` or `--files0`)
    file_list: Option<NameList>,
    /// Files named on the command line
    files: Vec<PathBuf>,
}

impl<'a> State<'a> {
    /// Returns the defaults of `invocation`, whose name is `program`.
    fn new(invocation: Invocation, program: &'a str) -> Self {
        let (mode, format, stdout) = match invocation {
            Invocation::Xz => (OperationMode::Compress, DecodeMode::Auto, false),
            Invocation::Unxz => (OperationMode::Decompress, DecodeMode::Auto, false),
            Invocation::Xzcat => (OperationMode::Decompress, DecodeMode::Auto, true),
            Invocation::Lzma => (OperationMode::Compress, DecodeMode::Lzma, false),
            Invocation::Unlzma => (OperationMode::Decompress, DecodeMode::Lzma, false),
            Invocation::Lzcat => (OperationMode::Decompress, DecodeMode::Lzma, true),
        };
        Self {
            program,
            mode,
            format,
            stdout,
            force: false,
            keep: false,
            synchronous: true,
            single_stream: false,
            sparse: true,
            ignore_check: false,
            no_adjust: false,
            no_warn: false,
            robot: false,
            verbosity: V_WARNING,
            chains: FilterChains::default(),
            limits: Limits::default(),
            check: None,
            suffix: None,
            block_size: None,
            block_list: None,
            flush_timeout: None,
            file_list: None,
            files: Vec::new(),
        }
    }

    /// Returns the quiet level (see [`CliConfig::quiet`]) of the current verbosity.
    fn quiet(&self) -> u8 {
        V_WARNING.saturating_sub(self.verbosity)
    }

    /// Returns the exit that prints `text`.
    fn print(&self, text: String) -> Exit {
        Exit::Print {
            text,
            quiet: self.quiet(),
        }
    }

    /// Returns the exit for the invalid option or value `error`.
    fn invalid(&self, error: impl Into<Box<dyn std::error::Error>>) -> Exit {
        Exit::Invalid {
            error: error.into(),
            quiet: self.quiet(),
        }
    }

    /// Applies the options of `parser`, and keeps the operands as file names if `operands`
    /// is `true`.
    fn parse(&mut self, parser: Parser<'_, Opt>, operands: bool) -> Result<(), Exit> {
        for arg in parser {
            match arg {
                Ok(Arg::Option(opt, value)) => self.apply(opt, value)?,
                Ok(Arg::Operand(file)) => {
                    if operands {
                        self.files.push(PathBuf::from(file));
                    }
                }
                Err(error) => {
                    return Err(Exit::Usage {
                        error: Some(error),
                        quiet: self.quiet(),
                    })
                }
            }
        }
        Ok(())
    }

    /// Applies the option `opt` with the argument `value`, if any.
    ///
    /// Like upstream, the arguments are text, except for the name of the list of `--files`
    /// and `--files0`. The others are parsed as the text that [`arg_text`] returns, in which
    /// bytes that aren't valid UTF-8 make an invalid value but are reported as they are,
    /// except for `--suffix`, which would change the names of the output files and so is
    /// refused instead. Upstream uses the bytes of such a suffix as they are.
    fn apply(&mut self, opt: Opt, value: Option<OsString>) -> Result<(), Exit> {
        let text = value.as_deref().map(arg_text);
        // The argument of an option that requires one.
        let arg = text.as_deref().unwrap_or_default();
        match opt {
            Opt::Preset(level) => self.chains.set_preset(level),
            Opt::Extreme => self.chains.set_extreme(),
            Opt::Filter(filter_type) => self
                .chains
                .add_filter(filter_type, text.as_deref())
                .map_err(|err| self.invalid(err))?,
            Opt::Filters => self
                .chains
                .set_filters(arg)
                .map_err(|err| self.invalid(err))?,
            Opt::BlockFilters(chain) => self
                .chains
                .set_block_filters(chain, arg)
                .map_err(|err| self.invalid(err))?,
            Opt::FiltersHelp => {
                let help = filters_help(self.robot).map_err(|err| self.invalid(err))?;
                return Err(self.print(help));
            }
            Opt::Memlimit(option) => self
                .limits
                .set_memlimit(option, arg)
                .map_err(|err| self.invalid(err))?,
            Opt::Threads => self
                .limits
                .set_threads(arg)
                .map_err(|err| self.invalid(err))?,
            Opt::Compress => self.mode = OperationMode::Compress,
            Opt::Decompress => self.mode = OperationMode::Decompress,
            Opt::Test => self.mode = OperationMode::Test,
            Opt::List => self.mode = OperationMode::List,
            Opt::Keep => self.keep = true,
            Opt::Force => self.force = true,
            Opt::Stdout => self.stdout = true,
            Opt::NoSync => self.synchronous = false,
            Opt::SingleStream => {
                // Like upstream since 5.7.1alpha, `--single-stream` implies `--keep`.
                self.single_stream = true;
                self.keep = true;
            }
            Opt::NoSparse => self.sparse = false,
            Opt::IgnoreCheck => self.ignore_check = true,
            Opt::NoAdjust => self.no_adjust = true,
            Opt::NoWarn => self.no_warn = true,
            Opt::Robot => self.robot = true,
            Opt::Quiet => self.verbosity = self.verbosity.saturating_sub(1),
            Opt::Verbose => self.verbosity = (self.verbosity + 1).min(V_DEBUG),
            Opt::Suffix => {
                let suffix = value.as_deref().and_then(OsStr::to_str).ok_or_else(|| {
                    self.invalid(Error::InvalidSuffix {
                        suffix: mask_arg(arg),
                    })
                })?;
                validate_suffix(suffix).map_err(|err| self.invalid(err))?;
                self.suffix = Some(suffix.to_owned());
            }
            Opt::Files(delimiter) => {
                if self.file_list.is_some() {
                    return Err(self.invalid(Error::MultipleFileLists));
                }
                let source = value.map_or(ListSource::Stdin, |path| {
                    ListSource::File(PathBuf::from(path))
                });
                let list = NameList::open(&source, delimiter).map_err(|err| self.invalid(err))?;
                self.file_list = Some(list);
            }
            Opt::Format => self.format = parse_format(arg).map_err(|err| self.invalid(err))?,
            Opt::Check => self.check = Some(parse_check(arg).map_err(|err| self.invalid(err))?),
            Opt::BlockSize => {
                self.block_size = parse_block_size(arg).map_err(|err| self.invalid(err))?;
            }
            Opt::BlockList => {
                self.block_list = Some(parse_block_list(arg).map_err(|err| self.invalid(err))?);
            }
            Opt::FlushTimeout => {
                self.flush_timeout = parse_flush_timeout(arg).map_err(|err| self.invalid(err))?;
            }
            Opt::InfoMemory => return Err(self.print(help::info_memory(&self.limits, self.robot))),
            Opt::Help | Opt::LongHelp => {
                return Err(self.print(help::help(self.program, opt == Opt::LongHelp)));
            }
            Opt::Version => return Err(self.print(help::version(self.robot))),
            Opt::NotHandled => {
                return Err(Exit::Usage {
                    error: None,
                    quiet: self.quiet(),
                })
            }
        }
        Ok(())
    }

    /// Returns the files to process and how to process them.
    ///
    /// Like upstream, `--block-list` is ignored with a warning unless compressing to the
    /// `.xz` format.
    ///
    /// # Errors
    ///
    /// Returns an error if the lzip format is used to compress, if the raw format is used to
    /// compress or decompress files without `--suffix`, or if `--block-list` uses a filter
    /// chain that isn't set with `--filters1` to `--filters9`, of which the lowest number is
    /// reported.
    fn finish(self) -> Result<XzArgs, Exit> {
        let quiet = self.quiet();
        let invalid = |err: Error| Exit::Invalid {
            error: err.into(),
            quiet,
        };

        // Like upstream, the lzip format can only be decompressed, which is checked first.
        if self.mode == OperationMode::Compress && self.format == DecodeMode::Lzip {
            return Err(invalid(Error::LzipCompressionUnsupported));
        }

        let compressing_to_xz = self.mode == OperationMode::Compress
            && matches!(self.format, DecodeMode::Auto | DecodeMode::Xz);
        let block_list = match self.block_list {
            Some(_) if !compressing_to_xz => {
                if self.verbosity >= V_WARNING {
                    print_message(&format!(
                        "{}: --block-list is ignored unless compressing to the .xz format",
                        self.program
                    ));
                }
                Vec::new()
            }
            block_list => block_list.unwrap_or_default(),
        };

        let (level, extreme) = (self.chains.level(), self.chains.extreme());
        let (filters, block_filters) = self.chains.into_filters();
        let config = CliConfig {
            mode: self.mode,
            force: self.force,
            keep: self.keep,
            stdout: self.stdout,
            verbose: self.verbosity >= V_VERBOSE,
            very_verbose: self.verbosity >= V_DEBUG,
            quiet,
            no_warn: self.no_warn,
            level,
            threads: self.limits.threads,
            force_mt: self.limits.force_mt,
            compression_memory_limit: self.limits.compress,
            memory_limit: self.limits.decompress,
            mt_memory_limit: self.limits.mt_decompress,
            extreme,
            format: self.format,
            // Like upstream, the integrity check is used only in the `.xz` format.
            check: match self.format {
                DecodeMode::Auto | DecodeMode::Xz => self.check.unwrap_or(IntegrityCheck::Crc64),
                DecodeMode::Lzma | DecodeMode::Lzip | DecodeMode::Raw => IntegrityCheck::None,
            },
            filters,
            block_filters,
            block_size: self.block_size,
            block_list,
            flush_timeout: self.flush_timeout,
            robot: self.robot,
            suffix: self.suffix,
            single_stream: self.single_stream,
            ignore_check: self.ignore_check,
            no_adjust: self.no_adjust,
            sparse: self.sparse,
            synchronous: self.synchronous,
            refuse_terminal: true,
            leave_format_to_decoder: false,
        };

        // Like upstream, this is refused before anything is processed if any input other
        // than standard input is named on the command line or in a list.
        let names_files =
            self.file_list.is_some() || self.files.iter().any(|file| file != Path::new("-"));
        if names_files && config.raw_format_requires_suffix() {
            return Err(invalid(Error::RawFormatRequiresSuffix));
        }

        if let Some(chain) = config
            .block_list
            .iter()
            .map(|entry| entry.chain)
            .filter(|&chain| chain != 0 && !config.block_filters.contains_key(&chain))
            .min()
        {
            return Err(invalid(Error::BlockListChainNotSpecified { chain }));
        }

        Ok(XzArgs {
            config,
            files: self.files,
            file_list: self.file_list,
        })
    }
}

/// Parses the value of `-F`/`--format`.
///
/// # Errors
///
/// Returns an error worded like upstream if the format is unknown, which is reported with
/// non-printable characters masked.
fn parse_format(format: &str) -> Result<DecodeMode, String> {
    match format {
        "auto" => Ok(DecodeMode::Auto),
        "xz" => Ok(DecodeMode::Xz),
        // Like upstream, `alone` is accepted too, which LZMA Utils used.
        "lzma" | "alone" => Ok(DecodeMode::Lzma),
        "lzip" => Ok(DecodeMode::Lzip),
        "raw" => Ok(DecodeMode::Raw),
        invalid => Err(format!("{}: Unknown file format type", mask_arg(invalid))),
    }
}

/// Parses the value of `-C`/`--check`.
///
/// # Errors
///
/// Returns an error worded like upstream if the type of integrity check is unknown, which is
/// reported with non-printable characters masked.
fn parse_check(check: &str) -> Result<IntegrityCheck, String> {
    match check {
        "none" => Ok(IntegrityCheck::None),
        "crc32" => Ok(IntegrityCheck::Crc32),
        "crc64" => Ok(IntegrityCheck::Crc64),
        "sha256" => Ok(IntegrityCheck::Sha256),
        invalid => Err(format!(
            "{}: Unsupported integrity check type",
            mask_arg(invalid)
        )),
    }
}
