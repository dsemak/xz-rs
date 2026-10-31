//! Byte-size formatting helpers.

use crate::utils::numeric::{format_fixed_grouped, format_int};

/// Convert a byte count to mebibytes, rounding up like upstream `round_up_to_mib()`.
pub(crate) fn round_up_to_mib(bytes: u64) -> u64 {
    const MIB: u64 = 1024 * 1024;

    bytes / MIB + u64::from(!bytes.is_multiple_of(MIB))
}

/// The units of [`format_size`].
const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];

/// Index of MiB in [`UNITS`].
const MIB_UNIT: usize = 2;

/// Formats a size like upstream `uint64_to_nicestr()` with units from B to TiB: in bytes
/// below 10000 B, and otherwise rounded to one decimal in the smallest unit in which it is
/// at most 9999.9 (or in TiB). With `also_bytes`, a size not shown in bytes is followed by
/// the exact number of bytes.
///
/// Like upstream, the numbers are formatted in the conventions of the locale (see
/// [`crate::utils::numeric`]).
pub(crate) fn format_size(bytes: u64, also_bytes: bool) -> String {
    if bytes < 10_000 {
        return format!("{} B", format_int(bytes));
    }

    let scaled = format_scaled(bytes, 1);
    if also_bytes {
        format!("{scaled} ({} B)", format_int(bytes))
    } else {
        scaled
    }
}

/// Formats a size like upstream `uint64_to_nicestr()` with units from MiB to TiB, which the
/// progress indicator uses while a file is processed: rounded to one decimal in MiB, or in
/// the smallest larger unit in which it is at most 9999.9 (or in TiB).
pub(crate) fn format_size_in_mib(bytes: u64) -> String {
    format_scaled(bytes, MIB_UNIT)
}

/// Formats `bytes` rounded to one decimal in the smallest unit of [`UNITS`], from the one at
/// index `min_unit` (at least 1), in which it is at most 9999.9 (or in TiB).
#[allow(clippy::cast_precision_loss)]
fn format_scaled(bytes: u64, min_unit: usize) -> String {
    let mut value = bytes as f64;
    let mut unit = 0;
    loop {
        value /= 1024.0;
        unit += 1;
        if unit >= min_unit && (value <= 9999.9 || unit == UNITS.len() - 1) {
            break;
        }
    }

    format!("{} {}", format_fixed_grouped(value, 1), UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that sizes are shown like upstream: in bytes below 10000 B, and otherwise
    /// rounded to one decimal in the smallest unit in which they are at most 9999.9.
    #[test]
    fn format_size_like_upstream() {
        assert_eq!(format_size(0, false), "0 B");
        assert_eq!(format_size(9999, false), "9999 B");
        assert_eq!(format_size(9999, true), "9999 B");
        assert_eq!(format_size(10_000, false), "9.8 KiB");
        assert_eq!(format_size(10_000, true), "9.8 KiB (10000 B)");
        assert_eq!(format_size(108_906, false), "106.4 KiB");
        assert_eq!(format_size(10_239_897, false), "9999.9 KiB");
        assert_eq!(format_size(10_239_898, false), "9.8 MiB");
        assert_eq!(format_size(12_000_000, true), "11.4 MiB (12000000 B)");
        assert_eq!(format_size(u64::MAX, false), "16777216.0 TiB");
    }

    /// Test that sizes are shown in MiB or larger units like upstream shows them while a file
    /// is processed (`NICESTR_MIB`).
    #[test]
    fn format_size_in_mib_like_upstream() {
        assert_eq!(format_size_in_mib(0), "0.0 MiB");
        assert_eq!(format_size_in_mib(840), "0.0 MiB");
        assert_eq!(format_size_in_mib(1 << 20), "1.0 MiB");
        assert_eq!(format_size_in_mib(10_485_655_142), "9999.9 MiB");
        assert_eq!(format_size_in_mib(10_485_760_000), "9.8 GiB");
        assert_eq!(format_size_in_mib(u64::MAX), "16777216.0 TiB");
    }
}
