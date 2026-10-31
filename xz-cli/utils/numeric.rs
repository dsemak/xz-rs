//! Formatting of numbers in the conventions of the locale, like upstream `xz` formats them
//! with `printf()` after `setlocale(LC_ALL, "")`.
//!
//! Like upstream, which formats integers and sizes with the `'` flag of `printf()`, their
//! digits are grouped with the thousands separator of the locale (`LC_NUMERIC`), as in
//! `1,974.0 KiB`, and every number with decimals has the decimal point of the locale, as in
//! `1 974,0 KiB` and `0,552`. [`init_numeric_locale`] selects the locale from the
//! environment; without it, and after [`use_c_numeric_locale`], which `--robot` calls like
//! upstream sets `LC_NUMERIC` to `C`, numbers are formatted as in the C locale: without
//! thousands separators and with `.` as the decimal point.
//!
//! The separators of the locale are used only if they are valid UTF-8, so that the output
//! stays valid UTF-8 in a locale whose character set isn't UTF-8, as it does with masking
//! non-printable characters (see [`crate::utils::nonprint`]); otherwise there is no
//! thousands separator, and the decimal point is `.`. On Windows, numbers are always
//! formatted as in the C locale: upstream built with MSVC or with MinGW-w64 without its own
//! stdio has no thousands separators either.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Conventions of a locale for formatting numbers, like those `localeconv()` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Conventions {
    /// Character between the integer part and the decimals
    decimal_point: String,
    /// Character between groups of digits, or empty if digits aren't grouped
    thousands_sep: String,
    /// Numbers of digits in the groups from the rightmost one, the last of which is repeated
    /// if `repeat_last` is `true`; no further digits are grouped otherwise
    grouping: Vec<usize>,
    /// Whether the last group of `grouping` is repeated for the remaining digits
    repeat_last: bool,
}

impl Conventions {
    /// Returns the conventions of the C locale.
    fn c() -> Self {
        Self {
            decimal_point: ".".to_string(),
            thousands_sep: String::new(),
            grouping: Vec::new(),
            repeat_last: false,
        }
    }

    /// Returns the conventions with the separators `decimal_point` and `thousands_sep` and
    /// the grouping string `grouping` of `localeconv()`, in which each byte is the number of
    /// digits in a group from the rightmost one, and the last is repeated for the remaining
    /// digits.
    ///
    /// Like `printf()` of the C library, a size that isn't from 1 to 126, such as `CHAR_MAX`,
    /// ends the grouping: where `char` is unsigned, the sizes from 127 to 254 would be valid,
    /// but no number shown has that many digits. A separator that isn't valid UTF-8 is
    /// replaced by that of the C locale.
    fn from_localeconv(decimal_point: &[u8], thousands_sep: &[u8], grouping: &[u8]) -> Self {
        let c = Self::c();
        let text = |bytes: &[u8], default: String| {
            std::str::from_utf8(bytes)
                .ok()
                .filter(|text| !text.is_empty())
                .map_or(default, str::to_string)
        };
        let sizes: Vec<usize> = grouping
            .iter()
            .take_while(|&&size| (1..127).contains(&size))
            .map(|&size| usize::from(size))
            .collect();
        Self {
            decimal_point: text(decimal_point, c.decimal_point),
            thousands_sep: text(thousands_sep, c.thousands_sep),
            repeat_last: sizes.len() == grouping.len(),
            grouping: sizes,
        }
    }

    /// Returns the ASCII `digits` with the thousands separator between their groups.
    fn group(&self, digits: &str) -> String {
        if self.thousands_sep.is_empty() {
            return digits.to_string();
        }

        // The positions of the separators, from the rightmost one.
        let mut cuts = Vec::new();
        let mut end = digits.len();
        let mut sizes = self.grouping.iter().copied();
        let mut size = 0;
        loop {
            size = match sizes.next() {
                Some(next) => next,
                None if self.repeat_last && size > 0 => size,
                None => break,
            };
            if size >= end {
                break;
            }
            end -= size;
            cuts.push(end);
        }

        let mut grouped = String::with_capacity(digits.len() + cuts.len() * 3);
        let mut start = 0;
        for &cut in cuts.iter().rev() {
            grouped.push_str(&digits[start..cut]);
            grouped.push_str(&self.thousands_sep);
            start = cut;
        }
        grouped.push_str(&digits[start..]);
        grouped
    }

    /// Returns `value` with `precision` decimals and the decimal point of the locale, and
    /// with the digits of its integer part grouped if `grouped` is `true`.
    fn fixed(&self, value: f64, precision: usize, grouped: bool) -> String {
        let text = format!("{value:.precision$}");
        let (integer, decimals) = text.split_once('.').unwrap_or((&text, ""));
        let mut formatted = if grouped {
            self.group(integer)
        } else {
            integer.to_string()
        };
        if !decimals.is_empty() {
            formatted.push_str(&self.decimal_point);
            formatted.push_str(decimals);
        }
        formatted
    }
}

/// Conventions of the locale selected by [`init_numeric_locale`], if it isn't the C locale.
static CONVENTIONS: OnceLock<Option<Conventions>> = OnceLock::new();

/// Whether numbers are formatted as in the C locale after [`use_c_numeric_locale`].
static C_NUMERIC: AtomicBool = AtomicBool::new(false);

/// Selects the locale for formatting numbers from the environment (`LC_ALL`, `LC_NUMERIC`
/// and `LANG`), like upstream `setlocale(LC_ALL, "")` does. Without it, numbers are
/// formatted as in the C locale.
///
/// [`init_locale`](crate::utils::nonprint::init_locale) calls it if the locale of every
/// category in the environment exists, at the start of the program, before other threads
/// are started: it calls `setlocale()` and `localeconv()`, which aren't thread-safe. Only
/// the first call selects the locale.
pub(crate) fn init_numeric_locale() {
    CONVENTIONS.get_or_init(locale_conventions);
}

/// Makes numbers formatted as in the C locale from now on, like upstream `--robot` does with
/// `setlocale(LC_NUMERIC, "C")`, so that their format doesn't depend on the locale.
pub(crate) fn use_c_numeric_locale() {
    C_NUMERIC.store(true, Ordering::Relaxed);
}

/// Selects the locale for formatting numbers from the environment and returns its
/// conventions, or `None` if they are those of the C locale.
#[cfg(unix)]
fn locale_conventions() -> Option<Conventions> {
    // SAFETY: the locale name is a valid C string, and like upstream, the locale is selected
    // once at the start of the program, when no other thread uses it.
    if unsafe { libc::setlocale(libc::LC_NUMERIC, c"".as_ptr()) }.is_null() {
        // The locale of the environment doesn't exist, so the C locale is kept.
        return None;
    }

    // SAFETY: localeconv() returns a valid structure whose strings are valid C strings, which
    // are copied before the locale can change again.
    let conventions = unsafe {
        let lconv = &*libc::localeconv();
        let bytes = |text: *const libc::c_char| std::ffi::CStr::from_ptr(text).to_bytes();
        Conventions::from_localeconv(
            bytes(lconv.decimal_point),
            bytes(lconv.thousands_sep),
            bytes(lconv.grouping),
        )
    };
    (conventions != Conventions::c()).then_some(conventions)
}

/// Returns `None`: on Windows, numbers are formatted as in the C locale (see the
/// [module documentation](self)).
#[cfg(not(unix))]
fn locale_conventions() -> Option<Conventions> {
    None
}

/// Runs `format` with the conventions for formatting numbers: those of the locale selected
/// by [`init_numeric_locale`], or those of the C locale if none has been selected or after
/// [`use_c_numeric_locale`].
fn with_conventions<T>(format: impl FnOnce(&Conventions) -> T) -> T {
    match CONVENTIONS.get() {
        Some(Some(conventions)) if !C_NUMERIC.load(Ordering::Relaxed) => format(conventions),
        _ => format(&Conventions::c()),
    }
}

/// Returns `value` with its digits grouped like upstream `uint64_to_str()` formats it with
/// `printf("%'" PRIu64)`.
pub(crate) fn format_int(value: u64) -> String {
    with_conventions(|conventions| conventions.group(&value.to_string()))
}

/// Returns `value` with `precision` decimals and the decimal point of the locale, like
/// `printf("%.*f")` formats it.
pub(crate) fn format_fixed(value: f64, precision: usize) -> String {
    with_conventions(|conventions| conventions.fixed(value, precision, false))
}

/// Returns `value` with `precision` decimals, the decimal point of the locale and the digits
/// of its integer part grouped, like `printf("%'.*f")` formats it.
pub(crate) fn format_fixed_grouped(value: f64, precision: usize) -> String {
    with_conventions(|conventions| conventions.fixed(value, precision, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the conventions of `localeconv()` with the separators `decimal_point` and
    /// `thousands_sep` and the grouping string `grouping`.
    fn conventions(decimal_point: &str, thousands_sep: &str, grouping: &[u8]) -> Conventions {
        Conventions::from_localeconv(decimal_point.as_bytes(), thousands_sep.as_bytes(), grouping)
    }

    /// Test that the digits are grouped like `printf("%'u")` groups them: with the sizes of
    /// the grouping string, the last of which is repeated, and not at all without a
    /// separator or a grouping.
    #[test]
    fn group_like_printf() {
        let en = conventions(".", ",", &[3, 3]);
        assert_eq!(en.group("0"), "0");
        assert_eq!(en.group("999"), "999");
        assert_eq!(en.group("1000"), "1,000");
        assert_eq!(en.group("17179869184"), "17,179,869,184");
        assert_eq!(
            en.group(&u64::MAX.to_string()),
            "18,446,744,073,709,551,615"
        );

        let ru = conventions(",", "\u{a0}", &[3]);
        assert_eq!(ru.group("1234567"), "1\u{a0}234\u{a0}567");

        // Like in the Indian locales, the first group differs from the others.
        let hi = conventions(".", ",", &[3, 2]);
        assert_eq!(hi.group("12345678"), "1,23,45,678");

        // CHAR_MAX ends the grouping.
        let once = conventions(".", ",", &[3, 127]);
        assert_eq!(once.group("12345678"), "12345,678");
        let once = conventions(".", ",", &[3, 255]);
        assert_eq!(once.group("12345678"), "12345,678");

        assert_eq!(conventions(".", "", &[3]).group("12345"), "12345");
        assert_eq!(conventions(".", ",", &[]).group("12345"), "12345");
    }

    /// Test that numbers with decimals have the decimal point of the locale and their
    /// integer part grouped only if requested, like `printf("%'.*f")` and `printf("%.*f")`.
    #[test]
    fn fixed_like_printf() {
        let de = conventions(",", ".", &[3, 3]);
        assert_eq!(de.fixed(3066.6, 1, true), "3.066,6");
        assert_eq!(de.fixed(3066.6, 1, false), "3066,6");
        assert_eq!(de.fixed(0.55234, 3, false), "0,552");
        assert_eq!(de.fixed(16_777_216.0, 1, true), "16.777.216,0");
        assert_eq!(de.fixed(99.4, 0, false), "99");

        let c = Conventions::c();
        assert_eq!(c.fixed(3066.6, 1, true), "3066.6");
        assert_eq!(c.fixed(0.55234, 3, false), "0.552");
    }

    /// Test that the separators of the C locale replace those that aren't valid UTF-8, as in
    /// a locale whose character set isn't UTF-8.
    #[test]
    fn invalid_separators_are_replaced() {
        let latin1 = Conventions::from_localeconv(b",", b"\xa0", &[3]);
        assert_eq!(latin1.fixed(1234.5, 1, true), "1234,5");
        let latin1 = Conventions::from_localeconv(b"\xb7", b".", &[3]);
        assert_eq!(latin1.fixed(1234.5, 1, true), "1.234.5");
    }

    /// Test that numbers are formatted as in the C locale if no locale has been selected,
    /// which is the case in the unit tests.
    #[test]
    fn c_locale_by_default() {
        assert_eq!(format_int(17_179_869_184), "17179869184");
        assert_eq!(format_fixed(0.55234, 3), "0.552");
        assert_eq!(format_fixed_grouped(3066.6, 1), "3066.6");
    }
}
