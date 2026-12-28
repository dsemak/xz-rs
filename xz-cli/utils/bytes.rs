//! Byte-size formatting helpers.

use crate::utils::numeric::{format_fixed_grouped, format_int};

/// Converts a byte count to MiB, rounding up.
pub(crate) fn round_up_to_mib(bytes: u64) -> u64 {
    const MIB: u64 = 1024 * 1024;

    bytes / MIB + u64::from(!bytes.is_multiple_of(MIB))
}

/// The units of [`format_size`].
const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];

/// Index of MiB in [`UNITS`].
const MIB_UNIT: usize = 2;

/// Formats a size in B to TiB: plain bytes below 10000 B, otherwise one decimal in the
/// smallest unit keeping it at most 9999.9. With `also_bytes`, the exact byte count follows.
///
/// Numbers follow the locale's conventions (see [`crate::utils::numeric`]).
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

/// Formats a size in MiB to TiB with one decimal, as the live progress line does.
pub(crate) fn format_size_in_mib(bytes: u64) -> String {
    format_scaled(bytes, MIB_UNIT)
}

/// Formats `bytes` with one decimal in the smallest unit from `UNITS[min_unit..]` that keeps
/// it at most 9999.9, or in TiB. `min_unit` must be at least 1.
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

    /// Test plain bytes below 10000 B and one-decimal scaling above.
    #[test]
    fn format_size_units() {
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

    /// Test sizes in MiB or larger units.
    #[test]
    fn format_size_in_mib_units() {
        assert_eq!(format_size_in_mib(0), "0.0 MiB");
        assert_eq!(format_size_in_mib(840), "0.0 MiB");
        assert_eq!(format_size_in_mib(1 << 20), "1.0 MiB");
        assert_eq!(format_size_in_mib(10_485_655_142), "9999.9 MiB");
        assert_eq!(format_size_in_mib(10_485_760_000), "9.8 GiB");
        assert_eq!(format_size_in_mib(u64::MAX), "16777216.0 TiB");
    }
}
