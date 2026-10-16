//! Byte-size formatting helpers.

/// Convert a byte count to mebibytes, rounding up like upstream `round_up_to_mib()`.
pub(crate) fn round_up_to_mib(bytes: u64) -> u64 {
    const MIB: u64 = 1024 * 1024;

    bytes / MIB + u64::from(!bytes.is_multiple_of(MIB))
}

/// Formats a size like upstream `uint64_to_nicestr()` with units from B to TiB: in bytes
/// below 10000 B, and otherwise rounded to one decimal in the smallest unit in which it is
/// at most 9999.9 (or in TiB). With `also_bytes`, a size not shown in bytes is followed by
/// the exact number of bytes.
#[allow(clippy::cast_precision_loss)]
pub(crate) fn format_size(bytes: u64, also_bytes: bool) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];

    if bytes < 10_000 {
        return format!("{bytes} B");
    }

    let mut value = bytes as f64;
    let mut unit = 0;
    loop {
        value /= 1024.0;
        unit += 1;
        if value <= 9999.9 || unit == UNITS.len() - 1 {
            break;
        }
    }

    if also_bytes {
        format!("{value:.1} {} ({bytes} B)", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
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
}
