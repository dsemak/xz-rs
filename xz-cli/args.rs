//! Parsing of numeric command line option values.

use std::num::NonZeroU64;
use std::time::Duration;

use xz_pipeline::options::total_ram;
pub use xz_pipeline::options::BlockListEntry;

use crate::error::Error;
use crate::utils::nonprint::mask_arg;

/// Largest `--threads` value; the limit of liblzma's multi-threaded coders.
const MAX_THREADS: u32 = 16384;

/// Cap on the compression memory limit (other than `max`) in 32-bit builds. It leaves part
/// of the address space for the program itself, more so on MIPS.
const MAX_COMPRESS_LIMIT_32BIT: u64 = if cfg!(any(target_arch = "mips", target_arch = "mips32r6")) {
    2000 << 20
} else {
    4020 << 20
};

/// Memory limits in bytes and thread count from the command line; `None` if not given.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Memory usage limit for compression
    pub compress: Option<u64>,
    /// Memory usage limit for decompression
    pub decompress: Option<u64>,
    /// Memory usage limit for multi-threaded decompression
    pub mt_decompress: Option<u64>,
    /// Number of threads
    pub threads: Option<u32>,
    /// Whether the multi-threaded encoder is used even with one thread (`--threads=+1`)
    pub force_mt: bool,
}

impl Limits {
    /// Applies a memory limit option, overriding earlier values. The compression limit is
    /// capped in 32-bit builds.
    ///
    /// # Errors
    ///
    /// Returns an error if `value` is invalid.
    pub fn set_memlimit(&mut self, option: MemlimitOption, value: &str) -> Result<(), Error> {
        let limit = parse_memory_limit(option, value)?;
        let (compress, decompress, mt_decompress) = match option {
            MemlimitOption::All => (true, true, true),
            MemlimitOption::Compress => (true, false, false),
            MemlimitOption::Decompress => (false, true, false),
            MemlimitOption::MtDecompress => (false, false, true),
        };
        if compress {
            self.compress = Some(cap_compress_limit(limit));
        }
        if decompress {
            self.decompress = Some(limit);
        }
        if mt_decompress {
            self.mt_decompress = Some(limit);
        }
        Ok(())
    }

    /// Applies `-T`/`--threads`, overriding earlier values.
    ///
    /// # Errors
    ///
    /// Returns an error if `value` is invalid.
    pub(crate) fn set_threads(&mut self, value: &str) -> Result<(), Error> {
        let threads = parse_threads(value)?;
        self.threads = Some(threads.count);
        self.force_mt = threads.force_mt;
        Ok(())
    }
}

/// A command line option that sets memory usage limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemlimitOption {
    /// `-M`, `--memlimit` or `--memory`, which set all limits
    All,
    /// `--memlimit-compress`
    Compress,
    /// `--memlimit-decompress`
    Decompress,
    /// `--memlimit-mt-decompress`
    MtDecompress,
}

impl MemlimitOption {
    /// Returns the option name used in range error messages; the `%` variant for
    /// percentages.
    fn name(self, percentage: bool) -> &'static str {
        match (self, percentage) {
            (MemlimitOption::All, false) => "memlimit",
            (MemlimitOption::All, true) => "memlimit%",
            (MemlimitOption::Compress, false) => "memlimit-compress",
            (MemlimitOption::Compress, true) => "memlimit-compress%",
            (MemlimitOption::Decompress, false) => "memlimit-decompress",
            (MemlimitOption::Decompress, true) => "memlimit-decompress%",
            (MemlimitOption::MtDecompress, false) => "memlimit-mt-decompress",
            (MemlimitOption::MtDecompress, true) => "memlimit-mt-decompress%",
        }
    }
}

/// Parses a memory limit: `1%`-`100%` of physical RAM, or a byte count accepted by
/// [`str_to_uint64`] (`max` means no limit, zero means the default).
///
/// # Returns
///
/// The limit in bytes.
///
/// # Errors
///
/// Returns an error if the value is not a valid number or percentage.
fn parse_memory_limit(option: MemlimitOption, value: &str) -> Result<u64, Error> {
    let Some(percentage) = value.strip_suffix('%') else {
        return str_to_uint64(option.name(false), value, 0, u64::MAX);
    };

    let percentage = str_to_uint64(option.name(true), percentage, 1, 100)?;
    let limit = u128::from(percentage) * u128::from(total_ram()) / 100;
    Ok(u64::try_from(limit).unwrap_or(u64::MAX))
}

/// Caps the compression memory limit in 32-bit builds, so that e.g. `90%` on a large host
/// picks settings that might fit in the address space. `max` is kept as is.
fn cap_compress_limit(limit: u64) -> u64 {
    if cfg!(target_pointer_width = "32") && limit != u64::MAX {
        limit.min(MAX_COMPRESS_LIMIT_32BIT)
    } else {
        limit
    }
}

/// The number of threads given with `-T`/`--threads`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Threads {
    /// Number of threads, where zero means as many as there are processors
    count: u32,
    /// Whether the multi-threaded encoder is used even with one thread
    force_mt: bool,
}

/// Parses `-T`/`--threads`: an optional `+` and a number in 0-16384 (`max` is 16384, zero
/// means one per processor). `+1` forces the multi-threaded encoder with one thread.
///
/// # Errors
///
/// Returns an error if the value is not a valid number of threads.
fn parse_threads(value: &str) -> Result<Threads, Error> {
    let (plus, digits) = match value.strip_prefix('+') {
        Some(digits) => (true, digits),
        None => (false, value),
    };
    let count = str_to_uint64("threads", digits, 0, MAX_THREADS.into())?;
    // The range check above guarantees that the value fits.
    let count = u32::try_from(count).unwrap_or(MAX_THREADS);
    Ok(Threads {
        count,
        force_mt: plus && count == 1,
    })
}

/// Largest `--block-size`: the maximum `.xz` variable-length integer (`LZMA_VLI_MAX`).
const MAX_BLOCK_SIZE: u64 = i64::MAX as u64;

/// Parses `--block-size`, a byte count up to 2^63 - 1.
///
/// # Returns
///
/// The Block size, or `None` for zero (the default).
///
/// # Errors
///
/// Returns an error if the value is not a valid Block size.
pub fn parse_block_size(value: &str) -> Result<Option<NonZeroU64>, Error> {
    str_to_uint64("block-size", value, 0, MAX_BLOCK_SIZE).map(NonZeroU64::new)
}

/// Parses `--block-list`: comma-separated Block sizes, each optionally prefixed with a filter
/// chain number and a colon (`2:1MiB`). An empty element repeats the previous one; only the
/// last may be zero, meaning "the rest of the input".
///
/// # Errors
///
/// Returns an error if the value is not a valid list.
pub fn parse_block_list(value: &str) -> Result<Vec<BlockListEntry>, Error> {
    let invalid = || Error::InvalidBlockList {
        value: mask_arg(value),
    };
    if value.is_empty() || value.starts_with(',') {
        return Err(invalid());
    }

    let count = value.split(',').count();
    let mut list: Vec<BlockListEntry> = Vec::with_capacity(count);
    for (index, element) in value.split(',').enumerate() {
        let (chain, size) = match element.as_bytes() {
            [digit @ b'0'..=b'9', b':', ..] => (Some(*digit), &element[2..]),
            _ => (None, element),
        };

        let entry = match (chain, size) {
            (Some(digit), "") => {
                return Err(Error::BlockListSizeMissing {
                    chain: char::from(digit),
                });
            }
            // The first element is not empty, so there is a previous one to repeat.
            (None, "") => *list.last().ok_or_else(invalid)?,
            (chain, size) => {
                let size = str_to_uint64("block-list", size, 0, u64::MAX)?;
                let size = match NonZeroU64::new(size) {
                    Some(size) => size,
                    None if index + 1 == count => NonZeroU64::MAX,
                    None => return Err(Error::BlockListZeroNotLast),
                };
                BlockListEntry {
                    chain: chain.map_or(0, |digit| u32::from(digit - b'0')),
                    size,
                }
            }
        };
        list.push(entry);
    }
    Ok(list)
}

/// Parses `--flush-timeout` in milliseconds.
///
/// # Returns
///
/// The timeout, or `None` for zero (disabled).
///
/// # Errors
///
/// Returns an error if the value is not a valid number.
pub fn parse_flush_timeout(value: &str) -> Result<Option<Duration>, Error> {
    let millis = str_to_uint64("flush-timeout", value, 0, u64::MAX)?;
    Ok((millis != 0).then(|| Duration::from_millis(millis)))
}

/// Parses a non-negative decimal integer with an optional binary multiplier suffix.
///
/// Leading blanks are skipped, and the word `max` yields `max`. The suffix is `k`, `m` or
/// `g` in either case, optionally followed by `i`, `iB` or `B` (`K`, `KiB` and `kB` all mean
/// 1024).
///
/// # Parameters
///
/// * `name` - Option name for the out-of-range message
/// * `value` - Argument text, as returned by [`arg_text`]
///
/// # Errors
///
/// Returns an error if the value doesn't start with a digit, has an invalid suffix, or is
/// out of `min..=max`. The offending text is masked with [`mask_arg`].
///
/// [`arg_text`]: crate::utils::nonprint::arg_text
pub(crate) fn str_to_uint64(
    name: &'static str,
    value: &str,
    min: u64,
    max: u64,
) -> Result<u64, Error> {
    let value = value.trim_start_matches([' ', '\t']);
    if value == "max" {
        return Ok(max);
    }

    let digits_len = value
        .bytes()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(value.len());
    if digits_len == 0 {
        return Err(Error::NotNonNegativeInteger {
            value: mask_arg(value),
        });
    }

    let (digits, suffix) = value.split_at(digits_len);
    let out_of_range = || Error::OptionValueOutOfRange { name, min, max };
    // The digits are all ASCII digits, so parsing fails only if the number is too large.
    let number: u64 = digits.parse().map_err(|_| out_of_range())?;
    let number = if suffix.is_empty() {
        number
    } else {
        number
            .checked_mul(multiplier(suffix)?)
            .ok_or_else(out_of_range)?
    };

    if (min..=max).contains(&number) {
        Ok(number)
    } else {
        Err(out_of_range())
    }
}

/// Returns the multiplier for a non-empty number suffix.
///
/// # Errors
///
/// Returns [`Error::InvalidMultiplierSuffix`] if the suffix is not valid.
fn multiplier(suffix: &str) -> Result<u64, Error> {
    let mut chars = suffix.chars();
    let shift = match chars.next() {
        Some('k' | 'K') => Some(10),
        Some('m' | 'M') => Some(20),
        Some('g' | 'G') => Some(30),
        _ => None,
    };
    let shift = shift.filter(|_| matches!(chars.as_str(), "" | "i" | "iB" | "B"));
    shift
        .map(|shift| 1 << shift)
        .ok_or_else(|| Error::InvalidMultiplierSuffix {
            suffix: mask_arg(suffix),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;

    /// Parses `value` as the value of `--memlimit`.
    fn memlimit(value: &str) -> Result<u64, Error> {
        parse_memory_limit(MemlimitOption::All, value)
    }

    /// Returns the message of the error of parsing `value` as the value of `option`.
    fn memlimit_error(option: MemlimitOption, value: &str) -> String {
        match parse_memory_limit(option, value) {
            Ok(limit) => panic!("{value:?} was accepted as {limit}"),
            Err(err) => err.to_string(),
        }
    }

    /// Test numbers without a suffix and with each multiplier.
    #[test]
    fn parse_memory_limit_basic_units() {
        assert_eq!(memlimit("1024").unwrap(), 1024);
        assert_eq!(memlimit("1K").unwrap(), KIB);
        assert_eq!(memlimit("1M").unwrap(), MIB);
        assert_eq!(memlimit("1G").unwrap(), GIB);
        assert_eq!(memlimit("16G").unwrap(), 16 * GIB);
    }

    /// Test all accepted spellings of the multiplier suffixes.
    #[test]
    fn parse_memory_limit_accepts_all_suffix_spellings() {
        for suffix in ["k", "K", "Ki", "KiB", "kB", "KB", "ki", "kiB"] {
            assert_eq!(
                memlimit(&format!("5{suffix}")).unwrap(),
                5 * KIB,
                "{suffix}"
            );
        }
        for suffix in ["m", "M", "Mi", "MiB", "mB", "MB"] {
            assert_eq!(
                memlimit(&format!("5{suffix}")).unwrap(),
                5 * MIB,
                "{suffix}"
            );
        }
        for suffix in ["g", "G", "Gi", "GiB", "gB", "GB"] {
            assert_eq!(
                memlimit(&format!("5{suffix}")).unwrap(),
                5 * GIB,
                "{suffix}"
            );
        }
    }

    /// Test that leading blanks are skipped.
    #[test]
    fn parse_memory_limit_skips_leading_blanks() {
        assert_eq!(memlimit(" \t7M").unwrap(), 7 * MIB);
    }

    /// Test that zero, which means the default limit, is accepted.
    #[test]
    fn parse_memory_limit_zero() {
        assert_eq!(memlimit("0").unwrap(), 0);
        assert_eq!(memlimit("0K").unwrap(), 0);
    }

    /// Test that `max` means no limit.
    #[test]
    fn parse_memory_limit_max() {
        assert_eq!(memlimit("max").unwrap(), u64::MAX);
        assert_eq!(memlimit("18446744073709551615").unwrap(), u64::MAX);
    }

    /// Test limits given as a percentage of the physical memory.
    #[test]
    fn parse_memory_limit_percentage() {
        let total = total_ram();
        assert_eq!(memlimit("100%").unwrap(), total);
        assert_eq!(memlimit("max%").unwrap(), total);
        assert_eq!(
            memlimit("30%").unwrap(),
            u64::try_from(u128::from(total) * 30 / 100).unwrap()
        );
    }

    /// Test values that don't start with a digit.
    #[test]
    fn parse_memory_limit_rejects_non_integers() {
        for (value, shown) in [
            ("bogus", "bogus"),
            ("", ""),
            ("-1", "-1"),
            ("+1", "+1"),
            ("Max", "Max"),
            (" x", "x"),
            ("abc%", "abc"),
            ("%", ""),
        ] {
            assert_eq!(
                memlimit_error(MemlimitOption::All, value),
                format!("{shown}: Value is not a non-negative decimal integer")
            );
        }
    }

    /// Test invalid multiplier suffixes, which are reported from their first character.
    #[test]
    fn parse_memory_limit_rejects_invalid_suffixes() {
        for (value, suffix) in [
            ("1T", "T"),
            ("1x", "x"),
            ("5Kib", "Kib"),
            ("5KiBB", "KiBB"),
            ("7M ", "M "),
            ("5 K", " K"),
            ("1.5M", ".5M"),
        ] {
            let err = memlimit(value).unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("{suffix}: Invalid multiplier suffix")
            );
            assert_eq!(
                err.detail(),
                ["Valid suffixes are 'KiB' (2^10), 'MiB' (2^20), and 'GiB' (2^30)."]
            );
        }
    }

    /// Test values too large for [`u64`].
    #[test]
    fn parse_memory_limit_rejects_overflow() {
        let expected = "Value of the option 'memlimit' must be in the range \
                        [0, 18446744073709551615]";
        assert_eq!(
            memlimit_error(MemlimitOption::All, "18446744073709551616"),
            expected
        );
        assert_eq!(
            memlimit_error(MemlimitOption::All, "17179869184G"),
            expected
        );
    }

    /// Test percentages out of range, which are reported with the name of the option.
    #[test]
    fn parse_memory_limit_rejects_percentages_out_of_range() {
        for (option, name) in [
            (MemlimitOption::All, "memlimit%"),
            (MemlimitOption::Compress, "memlimit-compress%"),
            (MemlimitOption::Decompress, "memlimit-decompress%"),
            (MemlimitOption::MtDecompress, "memlimit-mt-decompress%"),
        ] {
            let expected = format!("Value of the option '{name}' must be in the range [1, 100]");
            for value in ["0%", "101%", "7K%"] {
                assert_eq!(memlimit_error(option, value), expected);
            }
        }
    }

    /// Parses `value` as the value of `--threads` and returns the number of threads.
    fn thread_count(value: &str) -> u32 {
        let threads = parse_threads(value).unwrap();
        assert!(!threads.force_mt, "{value:?}");
        threads.count
    }

    /// Test numbers of threads, including a leading `+` and `max`.
    #[test]
    fn parse_threads_accepts_plus_and_max() {
        assert_eq!(thread_count("0"), 0);
        assert_eq!(thread_count("+0"), 0);
        assert_eq!(thread_count("1"), 1);
        assert_eq!(thread_count("4"), 4);
        assert_eq!(thread_count("+4"), 4);
        assert_eq!(thread_count(" 3"), 3);
        assert_eq!(thread_count("16K"), 16384);
        assert_eq!(thread_count("max"), 16384);
        assert_eq!(thread_count("+max"), 16384);
    }

    /// Test that `+1` selects the multi-threaded encoder with one thread.
    #[test]
    fn parse_threads_plus_one_forces_mt() {
        for value in ["+1", "+ 1", "+1K"] {
            let expected = match value {
                "+1K" => 1024,
                _ => 1,
            };
            let threads = parse_threads(value).unwrap();
            assert_eq!(threads.count, expected, "{value:?}");
            assert_eq!(threads.force_mt, expected == 1, "{value:?}");
        }
    }

    /// Test invalid numbers of threads.
    #[test]
    fn parse_threads_rejects_invalid_values() {
        let out_of_range = "Value of the option 'threads' must be in the range [0, 16384]";
        assert_eq!(
            parse_threads("16385").unwrap_err().to_string(),
            out_of_range
        );
        assert_eq!(parse_threads("17K").unwrap_err().to_string(), out_of_range);
        assert_eq!(
            parse_threads("++1").unwrap_err().to_string(),
            "+1: Value is not a non-negative decimal integer"
        );
        assert_eq!(
            parse_threads("-1").unwrap_err().to_string(),
            "-1: Value is not a non-negative decimal integer"
        );
    }

    /// Test that `--memlimit` sets all the limits, that `-T` sets the number of threads,
    /// and that a later value replaces an earlier one.
    #[test]
    fn set_memlimit_and_threads() {
        let mut limits = Limits::default();
        limits.set_memlimit(MemlimitOption::All, "1MiB").unwrap();
        limits.set_threads("+1").unwrap();
        assert_eq!(
            limits,
            Limits {
                compress: Some(MIB),
                decompress: Some(MIB),
                mt_decompress: Some(MIB),
                threads: Some(1),
                force_mt: true,
            }
        );

        limits.set_memlimit(MemlimitOption::All, "0").unwrap();
        limits.set_threads("2").unwrap();
        assert_eq!(
            limits,
            Limits {
                compress: Some(0),
                decompress: Some(0),
                mt_decompress: Some(0),
                threads: Some(2),
                force_mt: false,
            }
        );

        let err = Limits::default()
            .set_memlimit(MemlimitOption::All, "foo")
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "foo: Value is not a non-negative decimal integer"
        );
    }

    /// Test that each memlimit option overrides the limits set by earlier ones.
    #[test]
    fn later_memlimit_options_replace_earlier_ones() {
        let mut limits = Limits::default();
        limits
            .set_memlimit(MemlimitOption::Compress, "2MiB")
            .unwrap();
        limits.set_memlimit(MemlimitOption::All, "1MiB").unwrap();
        assert_eq!(
            (limits.compress, limits.decompress, limits.mt_decompress),
            (Some(MIB), Some(MIB), Some(MIB))
        );

        limits
            .set_memlimit(MemlimitOption::Decompress, "3MiB")
            .unwrap();
        limits
            .set_memlimit(MemlimitOption::MtDecompress, "4MiB")
            .unwrap();
        assert_eq!(
            (limits.compress, limits.decompress, limits.mt_decompress),
            (Some(MIB), Some(3 * MIB), Some(4 * MIB))
        );
    }

    /// Test that only 32-bit builds cap the limit for compression, and never `max`.
    #[test]
    fn cap_compress_limit_only_on_32_bit() {
        assert_eq!(cap_compress_limit(u64::MAX), u64::MAX);
        assert_eq!(cap_compress_limit(MIB), MIB);
        let expected = if cfg!(target_pointer_width = "32") {
            MAX_COMPRESS_LIMIT_32BIT
        } else {
            16 * GIB
        };
        assert_eq!(cap_compress_limit(16 * GIB), expected);
    }

    /// Builds a `--block-list` entry.
    fn entry(chain: u32, size: u64) -> BlockListEntry {
        BlockListEntry {
            chain,
            size: NonZeroU64::new(size).unwrap(),
        }
    }

    /// Test sizes with suffixes and filter chain numbers, repeated empty elements and a
    /// final zero, which means the rest of the input.
    #[test]
    fn parse_block_list_valid_lists() {
        assert_eq!(parse_block_list("5").unwrap(), [entry(0, 5)]);
        assert_eq!(
            parse_block_list("2:1MiB,1:5k,,8M,0:0").unwrap(),
            [
                entry(2, MIB),
                entry(1, 5 * KIB),
                entry(1, 5 * KIB),
                entry(0, 8 * MIB),
                entry(0, u64::MAX),
            ]
        );
        assert_eq!(
            parse_block_list("100,0").unwrap(),
            [entry(0, 100), entry(0, u64::MAX)]
        );
        assert_eq!(
            parse_block_list("100,").unwrap(),
            [entry(0, 100), entry(0, 100)]
        );
    }

    /// Test the error messages for invalid lists.
    #[test]
    fn parse_block_list_rejects_invalid_lists() {
        for (value, message) in [
            ("", ": Invalid argument to --block-list"),
            (",5", ",5: Invalid argument to --block-list"),
            (
                "0,5",
                "0 can only be used as the last element in --block-list",
            ),
            (
                "5,0,",
                "0 can only be used as the last element in --block-list",
            ),
            (
                "1,7:",
                "In --block-list, block size is missing after filter chain number '7:'",
            ),
            ("10:5", ":5: Invalid multiplier suffix"),
            ("x", "x: Value is not a non-negative decimal integer"),
            (
                "18446744073709551616",
                "Value of the option 'block-list' must be in the range [0, 18446744073709551615]",
            ),
        ] {
            let err = parse_block_list(value).unwrap_err();
            assert_eq!(err.to_string(), message, "{value:?}");
        }
    }

    /// Test that zero means the default and sizes beyond the `.xz` limit are rejected.
    #[test]
    fn parse_block_size_range() {
        assert_eq!(parse_block_size("0").unwrap(), None);
        assert_eq!(parse_block_size("4MiB").unwrap(), NonZeroU64::new(4 * MIB));
        assert_eq!(
            parse_block_size("max").unwrap(),
            NonZeroU64::new(MAX_BLOCK_SIZE)
        );
        assert_eq!(
            parse_block_size("9223372036854775808")
                .unwrap_err()
                .to_string(),
            "Value of the option 'block-size' must be in the range [0, 9223372036854775807]"
        );
    }

    /// Test that zero disables the flush timeout.
    #[test]
    fn parse_flush_timeout_zero_disables() {
        assert_eq!(parse_flush_timeout("0").unwrap(), None);
        assert_eq!(
            parse_flush_timeout("1k").unwrap(),
            Some(Duration::from_millis(1024))
        );
        assert_eq!(
            parse_flush_timeout("max").unwrap(),
            Some(Duration::from_millis(u64::MAX))
        );
    }
}
