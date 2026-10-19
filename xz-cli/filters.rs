//! Filter chains given on the command line.
//!
//! Upstream `xz` builds the filter chain from the presets and the filter options, such as
//! `--x86` and `--lzma2=OPTS`, in command line order (`coder.c`), parsing the options of
//! each filter itself (`options.c`). Filter chains given as strings with `--filters` and
//! `--filters1` to `--filters9` are parsed by liblzma.
//!
//! Examples (CLI):
//!
//! - `xz --x86 --lzma2=preset=9e,dict=32MiB -k FILE`
//! - `xz --filters='delta:dist=4 lzma2:preset=1' -k FILE`
//! - `xz --format=lzma --lzma1=mode=fast,mf=hc4,nice=64,depth=128 -k FILE`

use std::collections::BTreeMap;

use xz_core::options::lzma1::{Lzma1Options, MatchFinder, Mode};
use xz_core::options::{
    encoder_filters_help, parse_filter_chain, BcjOptions, Compression, DeltaOptions, FilterConfig,
    FilterOptions, FilterType, LzmaOptions,
};

use crate::args::str_to_uint64;
use crate::error::Error;
use crate::utils::nonprint::{arg_len, mask_arg};

/// Largest number of filters in a filter chain (`LZMA_FILTERS_MAX`).
const MAX_FILTERS: usize = 4;

/// Largest dictionary size accepted by the `dict` option of LZMA1 and LZMA2, 1.5 GiB.
const MAX_DICT_SIZE: u64 = (1 << 30) + (1 << 29);

/// Introduction to the filter list of `--filters-help`, wrapped like upstream does.
const FILTERS_HELP_INTRO: &str = "\
Filter chains are set using the --filters=FILTERS or --filters1=FILTERS ...
--filters9=FILTERS options. Each filter in the chain can be separated by
spaces or '--'. Alternatively a preset <0-9>[e] can be specified instead of
a filter chain.

The supported filters and their options are:
";

/// The preset and the filter chains given on the command line, which upstream `xz` sets
/// from the options in command line order.
///
/// Like upstream, a preset option such as `-9` or `-e` makes the default filter chain be
/// forgotten, so that the preset is used. A filter option, such as `--lzma2`, adds a filter
/// to the chain and resets the preset to the default, so that for example `xz -9 --lzma2 -e`
/// is the same as `xz -6e`. `--filters` replaces the chain, and a filter option following it
/// starts a new chain.
#[derive(Debug, Clone, Default)]
pub struct FilterChains {
    /// Preset level, or `None` for the default
    level: Option<u32>,
    /// Whether the extreme variant of the preset is used
    extreme: bool,
    /// Default filter chain, or empty if the preset is used
    filters: Vec<FilterConfig>,
    /// Whether the default filter chain was set with `--filters`
    from_string: bool,
    /// Filter chains set with `--filters1` to `--filters9`, by number
    block_filters: BTreeMap<u32, Vec<FilterConfig>>,
}

impl FilterChains {
    /// Sets the preset level, like `-0` to `-9`, and forgets the default filter chain.
    pub fn set_preset(&mut self, level: u32) {
        self.level = Some(level);
        self.forget_filters();
    }

    /// Selects the extreme variant of the preset, like `-e`, and forgets the default filter
    /// chain.
    pub fn set_extreme(&mut self) {
        self.extreme = true;
        self.forget_filters();
    }

    /// Adds a filter to the default filter chain, like the filter options `--x86` to
    /// `--delta`, `--lzma1` and `--lzma2` do, and resets the preset to the default.
    ///
    /// # Parameters
    ///
    /// * `filter_type` - The filter to add
    /// * `options` - The value of the option, a comma-separated list of the options of the
    ///   filter as `name=value` pairs, or `None` if it has no value
    ///
    /// # Errors
    ///
    /// Returns an error worded like upstream if the options are invalid or the chain already
    /// has four filters.
    pub fn add_filter(
        &mut self,
        filter_type: FilterType,
        options: Option<&str>,
    ) -> Result<(), Error> {
        let options = options.unwrap_or_default();
        let options = match filter_type {
            FilterType::Lzma1 | FilterType::Lzma1Ext | FilterType::Lzma2 => {
                FilterOptions::Lzma(LzmaOptions::from(&parse_lzma_options(options)?))
            }
            FilterType::Delta => FilterOptions::Delta(parse_delta_options(options)?),
            FilterType::X86
            | FilterType::PowerPc
            | FilterType::Ia64
            | FilterType::Arm
            | FilterType::ArmThumb
            | FilterType::Arm64
            | FilterType::Sparc
            | FilterType::RiscV => FilterOptions::Bcj(parse_bcj_options(options)?),
        };

        if self.filters.len() == MAX_FILTERS {
            return Err(Error::TooManyFilters);
        }
        if self.from_string {
            self.forget_filters();
        }
        self.filters.push(FilterConfig {
            filter_type,
            options: Some(options),
        });
        self.reset_preset();
        Ok(())
    }

    /// Sets the default filter chain from a filter chain string, like `--filters` does, and
    /// resets the preset to the default.
    ///
    /// Like upstream, the chain may use all filters, so that it can be used with the `.lzma`
    /// and raw formats too.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidFilterChain`] if the string is invalid.
    pub fn set_filters(&mut self, filters: &str) -> Result<(), Error> {
        self.filters = parse_chain(0, filters, true)?;
        self.from_string = true;
        self.reset_preset();
        Ok(())
    }

    /// Sets the filter chain `chain` (1-9) that `--block-list` can use from a filter chain
    /// string, like `--filters1` to `--filters9` do.
    ///
    /// Like upstream, only the filters that can be used in the `.xz` format are accepted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidFilterChain`] if the string is invalid.
    pub fn set_block_filters(&mut self, chain: u32, filters: &str) -> Result<(), Error> {
        let filters = parse_chain(chain, filters, false)?;
        self.block_filters.insert(chain, filters);
        Ok(())
    }

    /// Returns the preset level, or `None` for the default.
    pub fn level(&self) -> Option<u32> {
        self.level
    }

    /// Returns `true` if the extreme variant of the preset is used.
    pub fn extreme(&self) -> bool {
        self.extreme
    }

    /// Returns the default filter chain, which is empty if the preset is used, and the
    /// filter chains set with `--filters1` to `--filters9` by number.
    pub fn into_filters(self) -> (Vec<FilterConfig>, BTreeMap<u32, Vec<FilterConfig>>) {
        (self.filters, self.block_filters)
    }

    /// Forgets the default filter chain, so that the preset is used.
    fn forget_filters(&mut self) {
        self.filters.clear();
        self.from_string = false;
    }

    /// Resets the preset to the default, which a custom filter chain does like in upstream.
    fn reset_preset(&mut self) {
        self.level = None;
        self.extreme = false;
    }
}

/// Parses the filter chain string `filters` of `--filters` (`chain` 0) or `--filtersN`
/// (`chain` N), accepting all filters if `all_filters`.
///
/// Like upstream since 5.8.4, the string is reported with non-printable characters masked,
/// and the error with its position in the bytes of the argument.
fn parse_chain(chain: u32, filters: &str, all_filters: bool) -> Result<Vec<FilterConfig>, Error> {
    parse_filter_chain(filters, all_filters).map_err(|err| Error::InvalidFilterChain {
        chain,
        filters: mask_arg(filters),
        // The position is always at a character boundary of the text, so the fallback to
        // its offset in the text is never taken.
        position: filters.get(..err.position).map_or(err.position, arg_len),
        message: err.message,
    })
}

/// Returns the text of `--filters-help`: an introduction unless `robot`, followed by the
/// filters that the encoder supports with their options, one per line.
///
/// # Errors
///
/// Returns [`Error::InvalidOption`] if liblzma fails to describe the filters.
pub fn filters_help(robot: bool) -> Result<String, Error> {
    let filters = encoder_filters_help().map_err(|err| Error::InvalidOption {
        message: err.to_string(),
    })?;
    let intro = if robot { "" } else { FILTERS_HELP_INTRO };
    Ok(format!("{intro}{filters}\n"))
}

/// Parses the options of the LZMA1 or LZMA2 filter like upstream `options_lzma()`.
///
/// The options start as those of the default preset 6, and are applied in order: `preset`
/// replaces all options with those of the preset `0`-`9`, optionally followed by `e` for its
/// extreme variant, while the other options (`dict`, `lc`, `lp`, `pb`, `mode`, `nice`, `mf`
/// and `depth`) set one option each.
///
/// # Errors
///
/// Returns an error worded like upstream if an option is invalid or `lc` and `lp` add up to
/// more than 4.
pub(crate) fn parse_lzma_options(options: &str) -> Result<Lzma1Options, Error> {
    let mut lzma = lzma_preset(Compression::Level6)?;
    for_each_option(options, |name, value| {
        lzma = match name {
            "preset" => lzma_preset(parse_lzma_preset(value)?)?,
            "dict" => {
                let dict = str_to_uint64("dict", value, 4096, MAX_DICT_SIZE)?;
                // The range check guarantees that the value fits.
                lzma.clone()
                    .with_dict_size(u32::try_from(dict).unwrap_or(u32::MAX))
            }
            "lc" => lzma.clone().with_lc(parse_u32("lc", value, 0, 4)?),
            "lp" => lzma.clone().with_lp(parse_u32("lp", value, 0, 4)?),
            "pb" => lzma.clone().with_pb(parse_u32("pb", value, 0, 4)?),
            "mode" => lzma.clone().with_mode(match value {
                "fast" => Mode::Fast,
                "normal" => Mode::Normal,
                _ => return Err(invalid_value(value)),
            }),
            "nice" => lzma
                .clone()
                .with_nice_len(parse_u32("nice", value, 2, 273)?),
            "mf" => lzma.clone().with_match_finder(match value {
                "hc3" => MatchFinder::Hc3,
                "hc4" => MatchFinder::Hc4,
                "bt2" => MatchFinder::Bt2,
                "bt3" => MatchFinder::Bt3,
                "bt4" => MatchFinder::Bt4,
                _ => return Err(invalid_value(value)),
            }),
            "depth" => lzma
                .clone()
                .with_depth(parse_u32("depth", value, 0, u32::MAX)?),
            _ => return Err(invalid_name(name)),
        };
        Ok(())
    })?;

    let options = LzmaOptions::from(&lzma);
    if options.lc + options.lp > 4 {
        return Err(Error::LcLpSumTooLarge);
    }
    Ok(lzma)
}

/// Parses the options of a BCJ filter like upstream `options_bcj()`: `start`, the start
/// offset of the conversions, which is 0 by default.
///
/// # Errors
///
/// Returns an error worded like upstream if an option is invalid.
fn parse_bcj_options(options: &str) -> Result<BcjOptions, Error> {
    let mut bcj = BcjOptions::default();
    for_each_option(options, |name, value| {
        match name {
            "start" => bcj.start_offset = parse_u32("start", value, 0, u32::MAX)?,
            _ => return Err(invalid_name(name)),
        }
        Ok(())
    })?;
    Ok(bcj)
}

/// Parses the options of the Delta filter like upstream `options_delta()`: `dist`, the
/// distance in the range 1-256, which is 1 by default.
///
/// # Errors
///
/// Returns an error worded like upstream if an option is invalid.
fn parse_delta_options(options: &str) -> Result<DeltaOptions, Error> {
    let mut delta = DeltaOptions::default();
    for_each_option(options, |name, value| {
        match name {
            "dist" => delta.distance = parse_u32("dist", value, 1, 256)?,
            _ => return Err(invalid_name(name)),
        }
        Ok(())
    })?;
    Ok(delta)
}

/// Calls `set` with the name and the value of each `name=value` pair of the comma-separated
/// `options` in turn, like upstream `parse_options()` does. Empty elements are skipped.
///
/// # Errors
///
/// Returns an error if an element has no value, or the first error returned by `set`.
fn for_each_option(
    options: &str,
    mut set: impl FnMut(&str, &str) -> Result<(), Error>,
) -> Result<(), Error> {
    for element in options.split(',').filter(|element| !element.is_empty()) {
        match element.split_once('=') {
            Some((name, value)) if !value.is_empty() => set(name, value)?,
            _ => {
                return Err(Error::FilterOptionsNotPairs {
                    options: mask_arg(options),
                })
            }
        }
    }
    Ok(())
}

/// Parses the value of the filter option `name` as a number in the range `min..=max` like
/// upstream `str_to_uint64()`.
fn parse_u32(name: &'static str, value: &str, min: u32, max: u32) -> Result<u32, Error> {
    let number = str_to_uint64(name, value, min.into(), max.into())?;
    // The range check guarantees that the value fits.
    Ok(u32::try_from(number).unwrap_or(max))
}

/// Parses the value of the `preset` option of LZMA1 and LZMA2: a digit optionally followed
/// by `e`.
fn parse_lzma_preset(value: &str) -> Result<Compression, Error> {
    let unsupported = || Error::UnsupportedLzmaPreset {
        preset: mask_arg(value),
    };
    let (level, extreme) = match value.as_bytes() {
        [digit @ b'0'..=b'9'] => (digit - b'0', false),
        [digit @ b'0'..=b'9', b'e'] => (digit - b'0', true),
        _ => return Err(unsupported()),
    };
    if extreme {
        Ok(Compression::Extreme(level))
    } else {
        Compression::try_from(u32::from(level)).map_err(|_| unsupported())
    }
}

/// Returns the LZMA1 options of `preset`.
fn lzma_preset(preset: Compression) -> Result<Lzma1Options, Error> {
    Lzma1Options::from_preset(preset).map_err(|_| Error::UnsupportedLzmaPreset {
        preset: preset.to_preset().to_string(),
    })
}

/// Returns the error about the unknown filter option `name`.
fn invalid_name(name: &str) -> Error {
    Error::InvalidFilterOptionName {
        name: mask_arg(name),
    }
}

/// Returns the error about the invalid value `value` of a filter option that accepts only
/// certain words.
fn invalid_value(value: &str) -> Error {
    Error::InvalidFilterOptionValue {
        value: mask_arg(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the LZMA options of the filter `filter`.
    fn lzma_options(filter: &FilterConfig) -> &LzmaOptions {
        match &filter.options {
            Some(FilterOptions::Lzma(options)) => options,
            other => panic!("not LZMA options: {other:?}"),
        }
    }

    /// Returns the LZMA options of `preset`.
    fn preset(preset: Compression) -> LzmaOptions {
        LzmaOptions::from(&Lzma1Options::from_preset(preset).unwrap())
    }

    /// Returns the message of the error of parsing `options` as LZMA options.
    fn lzma_error(options: &str) -> String {
        match parse_lzma_options(options) {
            Ok(parsed) => panic!("{options:?} was accepted as {parsed:?}"),
            Err(err) => err.to_string(),
        }
    }

    /// Test that the LZMA options start as those of preset 6 and are applied in order, so
    /// that a later preset replaces the earlier options.
    #[test]
    fn lzma_options_are_applied_in_order() {
        let options = LzmaOptions::from(&parse_lzma_options("").unwrap());
        assert_eq!(options.dict_size, preset(Compression::Level6).dict_size);

        let options = LzmaOptions::from(
            &parse_lzma_options("preset=9e,dict=1MiB,lc=1,lp=3,pb=0,nice=273,depth=max").unwrap(),
        );
        let extreme = preset(Compression::Extreme(9));
        assert_eq!(options.dict_size, 1 << 20);
        assert_eq!((options.lc, options.lp, options.pb), (1, 3, 0));
        assert_eq!(options.nice_len, 273);
        assert_eq!(options.depth, u32::MAX);
        assert_eq!(options.mode, extreme.mode);

        let options = LzmaOptions::from(&parse_lzma_options(",dict=1MiB,,preset=1,").unwrap());
        assert_eq!(options.dict_size, preset(Compression::Level1).dict_size);

        let lzma1 = parse_lzma_options("mode=fast,mf=bt2").unwrap();
        let reference = Lzma1Options::from_preset(Compression::Level6)
            .unwrap()
            .with_mode(Mode::Fast)
            .with_match_finder(MatchFinder::Bt2);
        assert_eq!(format!("{lzma1:?}"), format!("{reference:?}"));
    }

    /// Test that invalid LZMA options are reported like upstream does.
    #[test]
    fn lzma_option_errors_match_upstream() {
        assert_eq!(
            lzma_error("dict=1MiB,foo"),
            "dict=1MiB,foo: Options must be 'name=value' pairs separated with commas"
        );
        assert_eq!(
            lzma_error("lc="),
            "lc=: Options must be 'name=value' pairs separated with commas"
        );
        assert_eq!(lzma_error("foo=1"), "foo: Invalid option name");
        assert_eq!(lzma_error("mode=slow"), "slow: Invalid option value");
        assert_eq!(lzma_error("mf=bt5"), "bt5: Invalid option value");
        assert_eq!(
            lzma_error("preset=10"),
            "Unsupported LZMA1/LZMA2 preset: 10"
        );
        assert_eq!(
            lzma_error("preset=6x"),
            "Unsupported LZMA1/LZMA2 preset: 6x"
        );
        assert_eq!(
            lzma_error("preset=6ee"),
            "Unsupported LZMA1/LZMA2 preset: 6ee"
        );
        assert_eq!(
            lzma_error("dict=1k"),
            "Value of the option 'dict' must be in the range [4096, 1610612736]"
        );
        assert_eq!(
            lzma_error("nice=1"),
            "Value of the option 'nice' must be in the range [2, 273]"
        );
        assert_eq!(
            lzma_error("depth=x"),
            "x: Value is not a non-negative decimal integer"
        );
        assert_eq!(
            lzma_error("lc=3,lp=2"),
            "The sum of lc and lp must not exceed 4"
        );
        assert_eq!(lzma_error("a\tb=1"), "a?b: Invalid option name");
    }

    /// Test the options of the BCJ and Delta filters.
    #[test]
    fn bcj_and_delta_options() {
        assert_eq!(parse_bcj_options("").unwrap().start_offset, 0);
        assert_eq!(parse_bcj_options("start=16").unwrap().start_offset, 16);
        assert_eq!(
            parse_bcj_options("start=max").unwrap().start_offset,
            u32::MAX
        );
        assert_eq!(
            parse_bcj_options("dist=4").unwrap_err().to_string(),
            "dist: Invalid option name"
        );

        assert_eq!(parse_delta_options("").unwrap().distance, 1);
        assert_eq!(parse_delta_options("dist=256").unwrap().distance, 256);
        assert_eq!(
            parse_delta_options("dist=0").unwrap_err().to_string(),
            "Value of the option 'dist' must be in the range [1, 256]"
        );
    }

    /// Test that the filter options and the presets build the filter chain in command line
    /// order like upstream.
    #[test]
    fn chain_follows_command_line_order() {
        let mut chains = FilterChains::default();
        chains.set_preset(9);
        chains.set_extreme();
        chains.add_filter(FilterType::X86, None).unwrap();
        chains
            .add_filter(FilterType::Lzma2, Some("preset=1"))
            .unwrap();
        // A custom filter chain resets the preset.
        assert_eq!((chains.level(), chains.extreme()), (None, false));
        let (filters, _) = chains.clone().into_filters();
        let types: Vec<_> = filters.iter().map(|filter| filter.filter_type).collect();
        assert_eq!(types, [FilterType::X86, FilterType::Lzma2]);
        assert_eq!(
            lzma_options(&filters[1]).dict_size,
            preset(Compression::Level1).dict_size
        );

        // A preset forgets the chain.
        chains.set_preset(3);
        assert_eq!(chains.level(), Some(3));
        assert!(chains.clone().into_filters().0.is_empty());

        // `--filters` replaces the chain, and a filter option after it starts a new one.
        chains.add_filter(FilterType::Delta, None).unwrap();
        chains.set_filters("arm64 lzma1").unwrap();
        let types: Vec<_> = chains
            .clone()
            .into_filters()
            .0
            .iter()
            .map(|filter| filter.filter_type)
            .collect();
        assert_eq!(types, [FilterType::Arm64, FilterType::Lzma1]);
        chains.add_filter(FilterType::Lzma2, None).unwrap();
        let types: Vec<_> = chains
            .into_filters()
            .0
            .iter()
            .map(|filter| filter.filter_type)
            .collect();
        assert_eq!(types, [FilterType::Lzma2]);
    }

    /// Test that a chain has at most four filters, which is checked after the options of
    /// the filter like upstream.
    #[test]
    fn chain_has_at_most_four_filters() {
        let mut chains = FilterChains::default();
        for _ in 0..4 {
            chains.add_filter(FilterType::Delta, None).unwrap();
        }
        assert_eq!(
            chains
                .add_filter(FilterType::Delta, Some("foo=1"))
                .unwrap_err()
                .to_string(),
            "foo: Invalid option name"
        );
        assert_eq!(
            chains
                .add_filter(FilterType::Lzma2, None)
                .unwrap_err()
                .to_string(),
            "Maximum number of filters is four"
        );
    }

    /// Test that errors in filter chain strings are reported with the option, the string,
    /// a caret under the error and liblzma's message, and that `--filtersN` accepts only
    /// the filters of the `.xz` format.
    #[test]
    fn filter_chain_string_errors() {
        let mut chains = FilterChains::default();
        let err = chains.set_filters("lzma2:foo=1").unwrap_err();
        assert_eq!(err.to_string(), "Error in --filters=FILTERS option:");
        assert_eq!(
            err.detail(),
            ["lzma2:foo=1", "      ^", "Unknown option name"]
        );

        // Like upstream since 5.8.4, non-printable characters in the string are masked, which
        // in the C locale are all bytes of non-ASCII characters.
        let err = chains.set_filters("lzma2:\u{85}foo=1\nx").unwrap_err();
        assert_eq!(
            err.detail(),
            ["lzma2:??foo=1?x", "      ^", "Unknown option name"]
        );
        let err = chains.set_filters("lzma2:dict=1\t").unwrap_err();
        assert_eq!(
            err.detail(),
            [
                "lzma2:dict=1?",
                "            ^",
                "Invalid multiplier suffix (KiB, MiB, or GiB)"
            ]
        );

        let err = chains.set_block_filters(3, "lzma1").unwrap_err();
        assert_eq!(err.to_string(), "Error in --filters3=FILTERS option:");
        assert_eq!(
            err.detail(),
            ["lzma1", "^", "This filter cannot be used in the .xz format"]
        );

        chains.set_block_filters(3, "x86--lzma2").unwrap();
        chains.set_block_filters(3, "9e").unwrap();
        let (_, block_filters) = chains.into_filters();
        let filters = &block_filters[&3];
        assert_eq!(
            lzma_options(&filters[0]).dict_size,
            preset(Compression::Extreme(9)).dict_size
        );
    }

    /// Test that `--filters-help` lists the filters after an introduction unless `--robot`
    /// is used.
    #[test]
    fn filters_help_lists_filters() {
        let help = filters_help(false).unwrap();
        assert!(help.starts_with("Filter chains are set using the --filters=FILTERS or"));
        assert!(help.contains("\n\nThe supported filters and their options are:\nlzma2:"));
        assert!(help.ends_with("\ndelta:dist=<1-256>\n"));

        let robot = filters_help(true).unwrap();
        assert!(robot.starts_with("lzma2:preset=<0-9[e]>,"));
        assert!(help.ends_with(&robot));
    }
}
