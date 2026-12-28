//! Thread count configuration for XZ compression/decompression.

/// Thread configuration options for compression and decompression operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Threading {
    /// Use as many worker threads as there are processor threads (see [`cpu_threads`]).
    ///
    /// The `.xz` encoder is then always the multi-threaded one, even with one thread, so the
    /// output doesn't depend on the number of processor threads.
    #[default]
    Auto,
    /// Use an explicit number of worker threads.
    ///
    /// The count is used as is, apart from being reduced to meet a memory usage limit;
    /// liblzma rejects counts above 16384. `Exact(0)` means `Auto`.
    Exact(u32),
}

impl Threading {
    /// Returns `true` for [`Self::Auto`] and `Exact(0)`.
    pub(crate) fn is_automatic(self) -> bool {
        matches!(self, Self::Auto | Self::Exact(0))
    }

    /// Returns the number of threads to use, at least one.
    pub(crate) fn count(self) -> u32 {
        match self {
            Self::Auto | Self::Exact(0) => cpu_threads(),
            Self::Exact(requested) => requested,
        }
    }
}

/// Returns the number of processor threads that liblzma detects, or 1 if it cannot tell.
pub fn cpu_threads() -> u32 {
    lzma_safe::lzma_cputhreads().max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that an automatic number of threads is the number of processor threads.
    #[test]
    fn automatic_count_is_cpu_threads() {
        for threads in [Threading::Auto, Threading::Exact(0)] {
            assert!(threads.is_automatic(), "{threads:?}");
            assert_eq!(threads.count(), cpu_threads(), "{threads:?}");
        }
        assert!(cpu_threads() >= 1);
    }

    /// Test that an explicit number of threads is used as is.
    #[test]
    fn explicit_count_is_not_limited() {
        for requested in [1, 2, 64, 16384, u32::MAX] {
            let threads = Threading::Exact(requested);
            assert!(!threads.is_automatic(), "{threads:?}");
            assert_eq!(threads.count(), requested);
        }
    }

    #[test]
    /// Test Threading enum default behavior.
    fn threading_default_is_auto() {
        assert_eq!(Threading::default(), Threading::Auto);
    }

    #[test]
    /// Test Threading enum equality and debug formatting.
    fn threading_traits() {
        let auto1 = Threading::Auto;
        let auto2 = Threading::Auto;
        let exact1 = Threading::Exact(4);
        let exact2 = Threading::Exact(4);
        let exact3 = Threading::Exact(8);

        assert_eq!(auto1, auto2);
        assert_eq!(exact1, exact2);
        assert_ne!(auto1, exact1);
        assert_ne!(exact1, exact3);

        let _debug_auto = format!("{auto1:?}");
        let _debug_exact = format!("{exact1:?}");
    }
}
