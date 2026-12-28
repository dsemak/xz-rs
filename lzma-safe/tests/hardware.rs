//! Hardware detection of the linked liblzma.
//!
//! The vendored build has no configure step, so the build script must select
//! the RAM and CPU core detection methods itself; without them both functions
//! silently report 0.

/// Test that the amount of RAM is detected.
#[test]
fn physmem_is_detected() {
    assert!(lzma_safe::lzma_physmem() > 0);
}

/// Test that the number of CPU threads is detected.
#[test]
fn cputhreads_is_detected() {
    // SAFETY: `lzma_cputhreads` takes no arguments and has no preconditions.
    let threads = unsafe { liblzma_sys::lzma_cputhreads() };
    assert!(threads > 0);
}
