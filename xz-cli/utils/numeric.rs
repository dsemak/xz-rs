//! Locale-aware number formatting, matching C's `printf()` under `setlocale(LC_ALL, "")`.
//!
//! Integers and sizes get the locale's thousands separator (as with `printf("%'d")`), and
//! decimals use its decimal point: `1,974.0 KiB`, `1 974,0 KiB`, `0,552`. Until
//! [`init_numeric_locale`] runs, and after [`use_c_numeric_locale`] (`--robot`), the C locale
//! is used: no grouping and `.` as the decimal point.
//!
//! Separators that aren't valid UTF-8 fall back to the C ones, so the output stays UTF-8
//! (as with masking, see [`crate::utils::nonprint`]). Windows always uses the C conventions,
//! as typical Windows builds of XZ Utils do.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Number formatting conventions of a locale, as returned by `localeconv()`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Conventions {
    /// Character between the integer part and the decimals
    decimal_point: String,
    /// Character between groups of digits, or empty if digits aren't grouped
    thousands_sep: String,
    /// Group sizes from the rightmost group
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

    /// Builds conventions from raw `localeconv()` fields. Each `grouping` byte is a group
    /// size from the right, and the last one repeats.
    ///
    /// As in C's `printf()`, a size outside 1-126 (e.g. `CHAR_MAX`) ends the grouping. Sizes
    /// 127-254 could be valid where `char` is unsigned, but no number shown is that long.
    /// Non-UTF-8 separators are replaced with the C ones.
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

    /// Inserts the thousands separator into ASCII `digits`.
    fn group(&self, digits: &str) -> String {
        if self.thousands_sep.is_empty() {
            return digits.to_string();
        }

        // Separator positions, from the right.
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

    /// Formats `value` with `precision` decimals, grouping the integer part if `grouped`.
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

/// Conventions selected by [`init_numeric_locale`]; `None` for the C locale.
static CONVENTIONS: OnceLock<Option<Conventions>> = OnceLock::new();

/// Set by [`use_c_numeric_locale`] to force the C conventions.
static C_NUMERIC: AtomicBool = AtomicBool::new(false);

/// Selects the numeric locale from the environment (`LC_ALL`, `LC_NUMERIC`, `LANG`). Only the
/// first call has an effect.
///
/// Must run before other threads start, since `setlocale()` and `localeconv()` aren't
/// thread-safe; [`init_locale`](crate::utils::nonprint::init_locale) calls it at startup.
pub(crate) fn init_numeric_locale() {
    CONVENTIONS.get_or_init(locale_conventions);
}

/// Switches to the C conventions for good, so `--robot` output doesn't depend on the
/// locale.
pub(crate) fn use_c_numeric_locale() {
    C_NUMERIC.store(true, Ordering::Relaxed);
}

/// Selects the environment's numeric locale and returns its conventions, or `None` if they
/// match the C locale.
#[cfg(unix)]
fn locale_conventions() -> Option<Conventions> {
    // SAFETY: the locale name is a valid C string, and this runs once at startup, before
    // other threads exist.
    if unsafe { libc::setlocale(libc::LC_NUMERIC, c"".as_ptr()) }.is_null() {
        // The requested locale doesn't exist; keep the C locale.
        return None;
    }

    // SAFETY: localeconv() returns a valid structure of C strings, copied before the locale
    // can change.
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

/// Always `None`: non-Unix platforms use the C conventions.
#[cfg(not(unix))]
fn locale_conventions() -> Option<Conventions> {
    None
}

/// Runs `format` with the active conventions: the selected locale's, or C's if none was
/// selected or after [`use_c_numeric_locale`].
fn with_conventions<T>(format: impl FnOnce(&Conventions) -> T) -> T {
    match CONVENTIONS.get() {
        Some(Some(conventions)) if !C_NUMERIC.load(Ordering::Relaxed) => format(conventions),
        _ => format(&Conventions::c()),
    }
}

/// Formats `value` with grouped digits, like `printf("%'" PRIu64)`.
pub(crate) fn format_int(value: u64) -> String {
    with_conventions(|conventions| conventions.group(&value.to_string()))
}

/// Formats `value` like `printf("%.*f")`.
pub(crate) fn format_fixed(value: f64, precision: usize) -> String {
    with_conventions(|conventions| conventions.fixed(value, precision, false))
}

/// Formats `value` like `printf("%'.*f")`.
pub(crate) fn format_fixed_grouped(value: f64, precision: usize) -> String {
    with_conventions(|conventions| conventions.fixed(value, precision, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds conventions from string separators and a grouping string.
    fn conventions(decimal_point: &str, thousands_sep: &str, grouping: &[u8]) -> Conventions {
        Conventions::from_localeconv(decimal_point.as_bytes(), thousands_sep.as_bytes(), grouping)
    }

    /// Test grouping like `printf("%'u")`: the last size repeats, and there is no grouping
    /// without a separator or sizes.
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

    /// Test the locale decimal point and optional grouping of the integer part.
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

    /// Test that non-UTF-8 separators fall back to the C ones.
    #[test]
    fn invalid_separators_are_replaced() {
        let latin1 = Conventions::from_localeconv(b",", b"\xa0", &[3]);
        assert_eq!(latin1.fixed(1234.5, 1, true), "1234,5");
        let latin1 = Conventions::from_localeconv(b"\xb7", b".", &[3]);
        assert_eq!(latin1.fixed(1234.5, 1, true), "1.234.5");
    }

    /// Test that the C conventions apply when no locale was selected (as in unit tests).
    #[test]
    fn c_locale_by_default() {
        assert_eq!(format_int(17_179_869_184), "17179869184");
        assert_eq!(format_fixed(0.55234, 3), "0.552");
        assert_eq!(format_fixed_grouped(3066.6, 1), "3066.6");
    }
}
