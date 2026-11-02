//! Clock configuration of the linked liblzma.
//!
//! The vendored liblzma has no configure step, so the build script must
//! define `HAVE_CLOCK_GETTIME` itself. It adds a clock ID to every condition
//! variable of the multithreaded encoder, which upstream's memory usage
//! figures include. Without it the encoder needs less memory than upstream's
//! and xz picks a different number of threads at the memory limit.

#![cfg(all(target_vendor = "apple", target_pointer_width = "64"))]

use lzma_safe::encoder::options::{Compression, IntegrityCheck};
use lzma_safe::encoder::Options;
use lzma_safe::Version;

/// The values reported by XZ Utils 5.8.4 built with its configure script
/// (Homebrew), whose structures have the same layout on every 64-bit Apple
/// target. A system liblzma of another version found by pkg-config may
/// allocate differently, so the figures are only checked against 5.8.4.
#[test]
fn mt_encoder_memusage_matches_upstream() {
    if Version::number() != 50_080_042 {
        return;
    }

    let memusage = |threads| {
        Options::default()
            .with_level(Compression::Level6)
            .with_check(IntegrityCheck::Crc64)
            .with_threads(threads)
            .memusage()
    };

    assert_eq!(memusage(1), Some(173_154_515));
    assert_eq!(memusage(2), Some(346_275_670));
}
