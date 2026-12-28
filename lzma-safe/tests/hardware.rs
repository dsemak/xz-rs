//! Hardware detection.
//!
//! The bundled build of `liblzma-sys` doesn't enable the detection of liblzma on Unix, where
//! both functions of liblzma report 0, so `lzma-safe` has to detect the hardware itself.

/// Test that the amount of RAM is detected.
#[test]
fn physmem_is_detected() {
    assert!(lzma_safe::lzma_physmem() > 0);
}

/// Test that the number of CPU threads is detected.
#[test]
fn cputhreads_is_detected() {
    assert!(lzma_safe::lzma_cputhreads() > 0);
}
