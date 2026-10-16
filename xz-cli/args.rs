//! Parsing of the values of numeric command line options like upstream `xz`.

use xz_core::options::total_ram;

use crate::error::Error;

/// Largest number of threads accepted by `--threads`, the limit of liblzma's multi-threaded
/// coders.
const MAX_THREADS: u32 = 16384;

/// Largest memory usage limit for compression in 32-bit builds other than `max`, like in
/// upstream `xz`, which leaves some of the address space for the program itself, and even
/// more on MIPS.
const MAX_COMPRESS_LIMIT_32BIT: u64 = if cfg!(any(target_arch = "mips", target_arch = "mips32r6")) {
    2000 << 20
} else {
    4020 << 20
};

/// Values of the memory usage limit options and of `-T`/`--threads` as given on the command
/// line.
#[derive(Debug, Default, Clone, Copy)]
pub struct LimitArgs<'a> {
    /// Value of `-M`, `--memlimit` or `--memory`
    pub memlimit: Option<&'a str>,
    /// Value of `--memlimit-compress`
    pub memlimit_compress: Option<&'a str>,
    /// Value of `--memlimit-decompress`
    pub memlimit_decompress: Option<&'a str>,
    /// Value of `--memlimit-mt-decompress`
    pub memlimit_mt_decompress: Option<&'a str>,
    /// Value of `-T`/`--threads`
    pub threads: Option<&'a str>,
}

/// Memory usage limits in bytes and number of threads parsed from [`LimitArgs`], each `None`
/// if not given.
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

impl LimitArgs<'_> {
    /// Parses the values like upstream `xz` (see [`parse_memory_limit`] and
    /// [`parse_threads`]).
    ///
    /// A specific limit, such as `--memlimit-compress`, takes precedence over `--memlimit`.
    /// Upstream instead applies the options in command line order, so that the last one
    /// wins.
    ///
    /// # Errors
    ///
    /// Returns an error worded like upstream if a value is invalid.
    pub fn parse(&self) -> Result<Limits, Error> {
        let parse = |option, value: Option<&str>| {
            value
                .map(|value| parse_memory_limit(option, value))
                .transpose()
        };
        let memlimit = parse(MemlimitOption::All, self.memlimit)?;
        let threads = self.threads.map(parse_threads).transpose()?;
        Ok(Limits {
            compress: parse(MemlimitOption::Compress, self.memlimit_compress)?
                .or(memlimit)
                .map(cap_compress_limit),
            decompress: parse(MemlimitOption::Decompress, self.memlimit_decompress)?.or(memlimit),
            mt_decompress: parse(MemlimitOption::MtDecompress, self.memlimit_mt_decompress)?
                .or(memlimit),
            threads: threads.map(|threads| threads.count),
            force_mt: threads.is_some_and(|threads| threads.force_mt),
        })
    }
}

/// A command line option that sets memory usage limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemlimitOption {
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
    /// Returns the name of the option that upstream `xz` uses in messages about a number of
    /// bytes, or about a percentage if `percentage` is `true`.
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

/// Parses the value of a memory usage limit option like upstream `parse_memlimit()`.
///
/// The value is either a percentage of the physical memory (see [`total_ram`]) in the range
/// 1-100 followed by `%`, or a number of bytes as accepted by [`str_to_uint64`], where
/// `max` means no limit. Zero means the default limit.
///
/// # Parameters
///
/// * `option` - The option whose value is parsed
/// * `value` - The value of the option
///
/// # Returns
///
/// The memory usage limit in bytes.
///
/// # Errors
///
/// Returns an error worded like upstream if the value is not a valid number or percentage.
fn parse_memory_limit(option: MemlimitOption, value: &str) -> Result<u64, Error> {
    let Some(percentage) = value.strip_suffix('%') else {
        return str_to_uint64(option.name(false), value, 0, u64::MAX);
    };

    let percentage = str_to_uint64(option.name(true), percentage, 1, 100)?;
    let limit = u128::from(percentage) * u128::from(total_ram()) / 100;
    Ok(u64::try_from(limit).unwrap_or(u64::MAX))
}

/// Caps a memory usage limit for compression in 32-bit builds like upstream
/// `hardware_memlimit_set()`, so that a limit such as `90%` on a host with a lot of memory
/// lowers the compression settings to something that might fit in the address space.
///
/// No limit (`max`) is kept as is.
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

/// Parses the value of `-T`/`--threads` like upstream `xz`.
///
/// The value is a number in the range 0-16384 as accepted by [`str_to_uint64`], where `max`
/// means 16384, optionally preceded by `+`. Zero means as many threads as there are
/// processors. The `+` only matters for one thread, which then uses the multi-threaded
/// encoder anyway.
///
/// # Errors
///
/// Returns an error worded like upstream if the value is not a valid number of threads.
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

/// Parses a non-negative decimal integer with an optional binary multiplier suffix like
/// upstream `str_to_uint64()`.
///
/// Leading spaces and tabs are skipped. The special value `max` stands for the largest valid
/// value. The suffix starts with `k`, `m` or `g` in either case and may be followed by `i`,
/// `iB` or `B`, for example `K`, `Ki`, `KiB` or `kB`, which all mean a multiplier of 1024.
///
/// # Parameters
///
/// * `name` - Name of the option used in the message about a value out of range
/// * `value` - The value to parse
/// * `min` - The smallest valid value
/// * `max` - The largest valid value
///
/// # Errors
///
/// Returns an error if the value doesn't start with a digit, has an invalid suffix, or is
/// out of range (including too large for [`u64`]).
fn str_to_uint64(name: &'static str, value: &str, min: u64, max: u64) -> Result<u64, Error> {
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
            value: value.to_string(),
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

/// Returns the multiplier of the non-empty `suffix` of a number for [`str_to_uint64`].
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
            suffix: suffix.to_string(),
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

    /// Test all the spellings of the suffixes that upstream accepts.
    #[test]
    fn parse_memory_limit_accepts_upstream_suffix_spellings() {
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
                err.detail().as_deref(),
                Some("Valid suffixes are 'KiB' (2^10), 'MiB' (2^20), and 'GiB' (2^30).")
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
    fn parse_threads_accepts_upstream_syntax() {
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

    /// Test that `--memlimit` sets all the limits and that the values are parsed.
    #[test]
    fn limit_args_parse() {
        let limits = LimitArgs {
            memlimit: Some("1MiB"),
            threads: Some("+1"),
            ..LimitArgs::default()
        }
        .parse()
        .unwrap();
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

        let limits = LimitArgs {
            memlimit_compress: Some("2MiB"),
            memlimit_decompress: Some("3MiB"),
            memlimit_mt_decompress: Some("4MiB"),
            threads: Some("2"),
            ..LimitArgs::default()
        }
        .parse()
        .unwrap();
        assert_eq!(
            limits,
            Limits {
                compress: Some(2 * MIB),
                decompress: Some(3 * MIB),
                mt_decompress: Some(4 * MIB),
                threads: Some(2),
                force_mt: false,
            }
        );

        assert_eq!(LimitArgs::default().parse().unwrap(), Limits::default());
    }

    /// Test that only 32-bit builds cap the limit for compression, and never `max`.
    #[test]
    fn cap_compress_limit_like_upstream() {
        assert_eq!(cap_compress_limit(u64::MAX), u64::MAX);
        assert_eq!(cap_compress_limit(MIB), MIB);
        let expected = if cfg!(target_pointer_width = "32") {
            MAX_COMPRESS_LIMIT_32BIT
        } else {
            16 * GIB
        };
        assert_eq!(cap_compress_limit(16 * GIB), expected);
    }
}
