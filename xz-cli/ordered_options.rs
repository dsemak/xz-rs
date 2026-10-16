//! Options that upstream `xz` parses as soon as it reads them.
//!
//! Upstream parses the command line with `getopt_long()` and handles each option when it
//! reads it (`args.c`): an invalid value is reported at once, so the first invalid option
//! on the command line is the one reported, and `--filters-help` shows the help at once. The
//! presets and the filter options build the filter chain in command line order. Of the
//! options that set the same memory usage limit or the number of threads, the last one wins.
//! The list of input file names given with `--files` or `--files0` is opened at once, so
//! that an error in opening it is reported before the errors of the options after it.
//! clap parses all of the command line first, so [`OrderedOptions`] keeps these options in
//! command line order to handle them like upstream afterwards.
//!
//! The options are found in the clap matches by the IDs of the fields of the options of the
//! `xz` binary, such as `memory` for `-M`/`--memory` and `level_9` for `-9`. A program that
//! doesn't define some of them, such as `lzma`, just doesn't get them.

use std::path::PathBuf;

use clap::parser::ValueSource;
use clap::ArgMatches;

use xz_core::config::DecodeMode;
use xz_core::options::{FilterType, IntegrityCheck};

use crate::args::{
    parse_block_list, parse_block_size, parse_flush_timeout, Limits, MemlimitOption,
};
use crate::error::{Error, IoErrorNoCode};
use crate::filters::{filters_help, FilterChains};
use crate::io::validate_suffix;
use crate::utils::argfiles::{Delimiter, NameList};

/// IDs of the preset options `-0` to `-9`, by level.
///
/// Like upstream, a preset option replaces the earlier ones, so they override each other.
pub const PRESET_IDS: [&str; 10] = [
    "level_0", "level_1", "level_2", "level_3", "level_4", "level_5", "level_6", "level_7",
    "level_8", "level_9",
];

/// IDs of the options that add a filter to the filter chain, with their filters.
const FILTER_OPTIONS: [(&str, FilterType); 11] = [
    ("x86", FilterType::X86),
    ("powerpc", FilterType::PowerPc),
    ("ia64", FilterType::Ia64),
    ("arm", FilterType::Arm),
    ("armthumb", FilterType::ArmThumb),
    ("arm64", FilterType::Arm64),
    ("sparc", FilterType::Sparc),
    ("riscv", FilterType::RiscV),
    ("delta", FilterType::Delta),
    ("lzma1", FilterType::Lzma1),
    ("lzma2", FilterType::Lzma2),
];

/// IDs of `--filters1` to `--filters9`, by the number of the filter chain minus one.
const BLOCK_FILTERS: [&str; 9] = [
    "filters1", "filters2", "filters3", "filters4", "filters5", "filters6", "filters7", "filters8",
    "filters9",
];

/// IDs of the options that set memory usage limits, with the options.
const MEMLIMIT_OPTIONS: [(&str, MemlimitOption); 4] = [
    ("memory", MemlimitOption::All),
    ("memlimit_compress", MemlimitOption::Compress),
    ("memlimit_decompress", MemlimitOption::Decompress),
    ("memlimit_mt_decompress", MemlimitOption::MtDecompress),
];

/// IDs of `--files` and `--files0`, with the delimiters of the names in their lists.
const FILE_LIST_OPTIONS: [(&str, Delimiter); 2] = [
    ("files_from_file", Delimiter::Line),
    ("files0_from_file", Delimiter::Nul),
];

/// IDs of the other options whose values upstream checks as soon as it reads them, with the
/// options.
const CHECKED_OPTIONS: [(&str, CheckedOption); 6] = [
    ("format", CheckedOption::Format),
    ("check", CheckedOption::Check),
    ("suffix", CheckedOption::Suffix),
    ("block_size", CheckedOption::BlockSize),
    ("block_list", CheckedOption::BlockList),
    ("flush_timeout", CheckedOption::FlushTimeout),
];

/// The options that upstream `xz` parses as soon as it reads them, in command line order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrderedOptions {
    /// The options in command line order
    events: Vec<OptionEvent>,
}

impl OrderedOptions {
    /// Returns the options that upstream parses as soon as it reads them in `matches`, in
    /// command line order.
    ///
    /// Like upstream, only the first `--filters-help` matters, since it exits.
    pub fn from_matches(matches: &ArgMatches) -> Self {
        let mut events: Vec<(usize, OptionEvent)> = Vec::new();
        for (level, id) in (0..).zip(PRESET_IDS) {
            events
                .extend(flag_indices(matches, id).map(|index| (index, OptionEvent::Preset(level))));
        }
        events.extend(flag_indices(matches, "extreme").map(|index| (index, OptionEvent::Extreme)));
        for (id, filter_type) in FILTER_OPTIONS {
            events.extend(values_with_indices(matches, id).map(|(index, options)| {
                (index, OptionEvent::Filter(filter_type, options.to_string()))
            }));
        }
        events.extend(
            values_with_indices(matches, "filters")
                .map(|(index, filters)| (index, OptionEvent::Filters(filters.to_string()))),
        );
        for (chain, id) in (1..).zip(BLOCK_FILTERS) {
            events.extend(values_with_indices(matches, id).map(|(index, filters)| {
                (index, OptionEvent::BlockFilters(chain, filters.to_string()))
            }));
        }
        if let Some(index) = flag_indices(matches, "filters_help").min() {
            let robot = flag_indices(matches, "robot").any(|robot| robot < index);
            events.push((index, OptionEvent::FiltersHelp { robot }));
        }
        for (id, option) in MEMLIMIT_OPTIONS {
            events.extend(
                values_with_indices(matches, id).map(|(index, value)| {
                    (index, OptionEvent::Memlimit(option, value.to_string()))
                }),
            );
        }
        events.extend(
            values_with_indices(matches, "threads")
                .map(|(index, value)| (index, OptionEvent::Threads(value.to_string()))),
        );
        for (id, option) in CHECKED_OPTIONS {
            events
                .extend(values_with_indices(matches, id).map(|(index, value)| {
                    (index, OptionEvent::Checked(option, value.to_string()))
                }));
        }
        for (id, delimiter) in FILE_LIST_OPTIONS {
            events.extend(
                typed_values_with_indices::<PathBuf>(matches, id)
                    .map(|(index, path)| (index, OptionEvent::FileList(delimiter, path.clone()))),
            );
        }
        events.sort_by_key(|&(index, _)| index);
        Self {
            events: events.into_iter().map(|(_, event)| event).collect(),
        }
    }

    /// Returns the text of `--filters-help` if it is given, like upstream, which shows it
    /// as soon as the option has been parsed: without the introduction if `--robot` was
    /// given before it.
    ///
    /// # Errors
    ///
    /// Like upstream, the options given before `--filters-help` are parsed first, so that
    /// the error of the first invalid one is reported instead.
    pub fn filters_help(&self) -> Option<Result<String, Box<dyn std::error::Error>>> {
        let (help, robot) =
            self.events
                .iter()
                .enumerate()
                .find_map(|(index, event)| match event {
                    OptionEvent::FiltersHelp { robot } => Some((index, *robot)),
                    _ => None,
                })?;
        let mut parsed = ParsedOptions::default();
        for event in &self.events[..help] {
            if let Err(err) = event.apply(&mut parsed) {
                return Some(Err(err));
            }
        }
        Some(filters_help(robot).map_err(Into::into))
    }

    /// Parses the options in command line order, and returns the filter chains that the
    /// presets and the filter options set, the limits that the memory usage limit options
    /// and `-T`/`--threads` set, and the list of input file names opened for `--files` or
    /// `--files0`. `--filters-help` is ignored.
    ///
    /// # Errors
    ///
    /// Returns the error of the first invalid option, worded like upstream: the options of
    /// a filter or a filter chain string is invalid, the chain gets more than four filters,
    /// the value of another option such as `--memlimit` is invalid, or the list of input
    /// file names cannot be opened.
    pub fn parse(&self) -> Result<ParsedOptions, Box<dyn std::error::Error>> {
        let mut parsed = ParsedOptions::default();
        for event in &self.events {
            event.apply(&mut parsed)?;
        }
        Ok(parsed)
    }
}

/// The settings of the options that upstream `xz` parses as soon as it reads them.
#[derive(Debug, Default)]
pub struct ParsedOptions {
    /// The filter chains that the presets and the filter options set
    pub chains: FilterChains,
    /// The memory usage limits and the number of threads, where the last of the options
    /// that set the same limit wins, so that `-M` replaces an earlier
    /// `--memlimit-compress` and vice versa
    pub limits: Limits,
    /// The list of input file names given with `--files` or `--files0`, if any
    pub file_list: Option<NameList>,
}

/// An option that upstream `xz` parses as soon as it reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OptionEvent {
    /// `-0` to `-9`
    Preset(u32),
    /// `-e`
    Extreme,
    /// An option that adds a filter, such as `--lzma2=OPTS`, with its value
    Filter(FilterType, String),
    /// `--filters=FILTERS`
    Filters(String),
    /// `--filtersN=FILTERS`, with the number of the chain
    BlockFilters(u32, String),
    /// `--filters-help`, which shows the help without the introduction if `--robot` was
    /// given before it
    FiltersHelp {
        /// Whether `--robot` was given before `--filters-help`
        robot: bool,
    },
    /// An option that sets memory usage limits, with its value
    Memlimit(MemlimitOption, String),
    /// `-T`/`--threads`, with its value
    Threads(String),
    /// Another option whose value is checked as soon as it is read, with its value
    Checked(CheckedOption, String),
    /// `--files[=FILE]` or `--files0[=FILE]`, with the delimiter of the names in the list
    /// and the path of the list, `-` for standard input
    FileList(Delimiter, PathBuf),
}

impl OptionEvent {
    /// Applies the option to `parsed` (see [`ParsedOptions`]), or checks its value if it
    /// doesn't change it. `--filters-help` is ignored.
    ///
    /// # Errors
    ///
    /// Returns an error worded like upstream if the value of the option is invalid, a
    /// filter option would add a fifth filter to the chain, or the list of input file names
    /// cannot be opened.
    fn apply(&self, parsed: &mut ParsedOptions) -> Result<(), Box<dyn std::error::Error>> {
        let chains = &mut parsed.chains;
        match self {
            Self::Preset(level) => chains.set_preset(*level),
            Self::Extreme => chains.set_extreme(),
            Self::Filter(filter_type, options) => {
                chains.add_filter(*filter_type, Some(options))?;
            }
            Self::Filters(filters) => chains.set_filters(filters)?,
            Self::BlockFilters(chain, filters) => chains.set_block_filters(*chain, filters)?,
            Self::FiltersHelp { .. } => {}
            Self::Memlimit(option, value) => parsed.limits.set_memlimit(*option, value)?,
            Self::Threads(value) => parsed.limits.set_threads(value)?,
            Self::Checked(option, value) => option.check(value)?,
            Self::FileList(delimiter, path) => {
                let list =
                    NameList::open(path, *delimiter).map_err(|source| Error::OpenFileList {
                        path: path.clone(),
                        source: IoErrorNoCode::new(source),
                    })?;
                parsed.file_list = Some(list);
            }
        }
        Ok(())
    }
}

/// An option other than the filter options, the memory usage limit options and
/// `-T`/`--threads` whose value upstream `xz` checks as soon as it reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckedOption {
    /// `-F`/`--format`
    Format,
    /// `-C`/`--check`
    Check,
    /// `-S`/`--suffix`
    Suffix,
    /// `--block-size`
    BlockSize,
    /// `--block-list`
    BlockList,
    /// `--flush-timeout`
    FlushTimeout,
}

impl CheckedOption {
    /// Checks `value` of the option like upstream does when it reads the option.
    ///
    /// # Errors
    ///
    /// Returns an error worded like upstream if the value is invalid.
    fn check(self, value: &str) -> Result<(), Box<dyn std::error::Error>> {
        match self {
            Self::Format => parse_format(Some(value)).map(drop),
            Self::Check => parse_check(value).map(drop),
            Self::Suffix => Ok(validate_suffix(value)?),
            Self::BlockSize => Ok(parse_block_size(value).map(drop)?),
            Self::BlockList => Ok(parse_block_list(value).map(drop)?),
            Self::FlushTimeout => Ok(parse_flush_timeout(value).map(drop)?),
        }
    }
}

/// Parses the value of `-F`/`--format`, where `None` means the default `auto`.
///
/// # Errors
///
/// Returns an error worded like upstream if the format is unknown.
pub fn parse_format(format: Option<&str>) -> Result<DecodeMode, Box<dyn std::error::Error>> {
    match format {
        Some("xz") => Ok(DecodeMode::Xz),
        Some("lzma") => Ok(DecodeMode::Lzma),
        Some("raw") => Ok(DecodeMode::Raw),
        Some("auto") | None => Ok(DecodeMode::Auto),
        Some(invalid) => Err(format!("{invalid}: Unknown file format type").into()),
    }
}

/// Parses the value of `-C`/`--check`.
///
/// # Errors
///
/// Returns an error worded like upstream if the type of integrity check is unknown.
pub fn parse_check(check: &str) -> Result<IntegrityCheck, Box<dyn std::error::Error>> {
    match check {
        "none" => Ok(IntegrityCheck::None),
        "crc32" => Ok(IntegrityCheck::Crc32),
        "crc64" => Ok(IntegrityCheck::Crc64),
        "sha256" => Ok(IntegrityCheck::Sha256),
        invalid => Err(format!("{invalid}: Unsupported integrity check type").into()),
    }
}

/// Returns whether the program of `matches` defines the option `id` and the option is
/// present, possibly with a default value.
///
/// clap panics in debug builds if the matches are asked about an option that the program
/// doesn't define.
fn present(matches: &ArgMatches, id: &str) -> bool {
    matches.ids().any(|present| present.as_str() == id)
}

/// Returns the command line indices of the occurrences of the flag `id` in `matches`.
fn flag_indices<'a>(matches: &'a ArgMatches, id: &str) -> impl Iterator<Item = usize> + 'a {
    let given = present(matches, id) && matches.value_source(id) == Some(ValueSource::CommandLine);
    given
        .then(|| matches.indices_of(id))
        .flatten()
        .into_iter()
        .flatten()
}

/// Returns the values of the option `id` in `matches` with their command line indices.
fn values_with_indices<'a>(
    matches: &'a ArgMatches,
    id: &str,
) -> impl Iterator<Item = (usize, &'a str)> + 'a {
    typed_values_with_indices::<String>(matches, id).map(|(index, value)| (index, value.as_str()))
}

/// Returns the values of type `T` of the option `id` in `matches` with their command line
/// indices.
fn typed_values_with_indices<'a, T: Clone + Send + Sync + 'static>(
    matches: &'a ArgMatches,
    id: &str,
) -> impl Iterator<Item = (usize, &'a T)> + 'a {
    let present = present(matches, id);
    let indices = present
        .then(|| matches.indices_of(id))
        .flatten()
        .into_iter()
        .flatten();
    let values = present
        .then(|| matches.get_many::<T>(id))
        .flatten()
        .into_iter()
        .flatten();
    indices.zip(values)
}

#[cfg(test)]
mod tests {
    use clap::{Arg, ArgAction, Command};

    use super::*;

    /// Returns the options of the command line arguments `args`, which don't include the
    /// program name, for a program that defines only some of the options, like `lzma`.
    fn ordered(args: &[&str]) -> OrderedOptions {
        let command = Command::new("lzma")
            .arg(Arg::new("level_1").short('1').action(ArgAction::SetTrue))
            .arg(Arg::new("level_9").short('9').action(ArgAction::SetTrue))
            .arg(Arg::new("extreme").short('e').action(ArgAction::SetTrue))
            .arg(
                Arg::new("lzma1")
                    .long("lzma1")
                    .action(ArgAction::Append)
                    .num_args(0..=1)
                    .require_equals(true)
                    .default_missing_value(""),
            )
            .arg(Arg::new("threads").short('T').action(ArgAction::Append))
            .arg(Arg::new("memory").short('M').action(ArgAction::Append))
            .arg(
                Arg::new("memlimit_compress")
                    .long("memlimit-compress")
                    .action(ArgAction::Append),
            );
        let matches = command
            .try_get_matches_from([&["lzma"], args].concat())
            .unwrap();
        OrderedOptions::from_matches(&matches)
    }

    /// Test that the options that a program defines are found in command line order, and
    /// that the others are ignored.
    #[test]
    fn options_of_program_follow_command_line_order() {
        let chains = ordered(&["-9", "--lzma1=preset=1"]).parse().unwrap().chains;
        assert_eq!((chains.level(), chains.extreme()), (None, false));
        let (filters, _) = chains.into_filters();
        assert_eq!(filters.len(), 1);
        assert_eq!(filters[0].filter_type, FilterType::Lzma1);

        let chains = ordered(&["--lzma1=preset=1", "-1", "-e"])
            .parse()
            .unwrap()
            .chains;
        assert_eq!((chains.level(), chains.extreme()), (Some(1), true));
        assert!(chains.into_filters().0.is_empty());

        assert!(ordered(&["-1"]).filters_help().is_none());
    }

    /// Test that the last of the options that set the same memory usage limit or the number
    /// of threads wins, like upstream.
    #[test]
    fn last_limit_option_wins() {
        const MIB: u64 = 1 << 20;
        let limits = |args: &[&str]| ordered(args).parse().unwrap().limits;

        let given = limits(&["--memlimit-compress=1MiB", "-M", "2MiB"]);
        assert_eq!(
            (given.compress, given.decompress, given.mt_decompress),
            (Some(2 * MIB), Some(2 * MIB), Some(2 * MIB))
        );
        let given = limits(&["-M", "2MiB", "--memlimit-compress=1MiB"]);
        assert_eq!(
            (given.compress, given.decompress, given.mt_decompress),
            (Some(MIB), Some(2 * MIB), Some(2 * MIB))
        );
        let given = limits(&["-M", "1MiB", "-M", "0"]);
        assert_eq!(
            (given.compress, given.decompress, given.mt_decompress),
            (Some(0), Some(0), Some(0))
        );
        let given = limits(&["-T1", "-T+1"]);
        assert_eq!((given.threads, given.force_mt), (Some(1), true));
        let given = limits(&["-T+1", "-T2"]);
        assert_eq!((given.threads, given.force_mt), (Some(2), false));
    }

    /// Test that the error of the first invalid option on the command line is reported.
    #[test]
    fn first_invalid_option_is_reported() {
        for (args, expected) in [
            (
                &["--lzma1=foo", "-T", "x"][..],
                "foo: Options must be 'name=value' pairs separated with commas",
            ),
            (
                &["-T", "x", "--lzma1=foo"],
                "x: Value is not a non-negative decimal integer",
            ),
            (
                &["-M", "x", "-M", "1MiB", "-T", "y"],
                "x: Value is not a non-negative decimal integer",
            ),
        ] {
            let err = ordered(args).parse().unwrap_err();
            assert_eq!(err.to_string(), expected, "{args:?}");
        }
    }

    /// Test that the values of `-F` and `-C` are parsed like upstream.
    #[test]
    fn parse_format_and_check() {
        assert_eq!(parse_format(None).unwrap(), DecodeMode::Auto);
        assert_eq!(parse_format(Some("raw")).unwrap(), DecodeMode::Raw);
        assert_eq!(
            parse_format(Some("bar")).unwrap_err().to_string(),
            "bar: Unknown file format type"
        );
        assert_eq!(parse_check("sha256").unwrap(), IntegrityCheck::Sha256);
        assert_eq!(
            parse_check("bar").unwrap_err().to_string(),
            "bar: Unsupported integrity check type"
        );
    }
}
