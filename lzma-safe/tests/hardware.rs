//! Hardware detection of the linked liblzma.
//!
//! liblzma has no configure step when built from the vendored sources, so the
//! build script must select the physical memory and CPU core detection
//! methods itself. Without them both functions silently report 0.

#[test]
fn physmem_is_detected() {
    assert!(lzma_safe::lzma_physmem() > 0);
}

#[test]
fn cputhreads_is_detected() {
    // SAFETY: `lzma_cputhreads` takes no arguments and has no preconditions.
    let threads = unsafe { liblzma_sys::lzma_cputhreads() };
    assert!(threads > 0);
}
