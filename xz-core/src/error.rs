//! Error types and result handling for XZ compression and decompression operations.

use std::fmt;

use crate::config::DecodeMode;
use crate::options::MemlimitAdjustment;

pub use lzma_safe::Error as BackendError;

/// Result alias using the crate-level [`Error`] type.
pub type Result<T> = std::result::Result<T, Error>;

/// Comprehensive error type covering all failure modes in XZ operations.
#[derive(Debug)]
pub enum Error {
    /// Failure returned by the safe liblzma wrapper.
    Backend(BackendError),

    /// I/O failure other than reading the input or writing the output, e.g. of creating a
    /// thread.
    Io(std::io::Error),

    /// Reading the input failed.
    Read(std::io::Error),

    /// Writing the output failed.
    Write(std::io::Error),

    /// Threading is not supported for the selected decoder mode.
    ThreadingUnsupported {
        /// Number of threads requested by the user
        requested: u32,
        /// Decoder mode that doesn't support threading
        mode: DecodeMode,
    },

    /// Invalid option supplied by the caller.
    InvalidOption(String),

    /// The linked liblzma version is known to be compromised.
    CompromisedBackend {
        /// Version string of the compromised liblzma library
        version: String,
    },

    /// The memory usage limit is too low for the compression settings, or for the filter
    /// chain of raw decompression.
    MemlimitTooLow {
        /// Memory usage of the encoder in bytes with the settings closest to the limit, or of
        /// the raw decoder
        required: u64,
        /// Memory usage limit in bytes
        limit: u64,
        /// Adjustments made to the compression settings before the limit turned out to be
        /// impossible to meet, which upstream `xz` reports before the error
        adjustments: Vec<MemlimitAdjustment>,
    },

    /// The memory usage limit for decompression was reached while decoding.
    MemlimitExceeded {
        /// Memory usage reported by the decoder in bytes when the limit was reached, which
        /// upstream `xz` reports as the amount of memory required. The multi-threaded
        /// decoder reports only the memory it has allocated so far, which can be lower than
        /// the limit.
        required: u64,
        /// Memory usage limit in bytes
        limit: u64,
    },

    /// Requested buffer could not be allocated.
    AllocationFailed {
        /// Size in bytes of the buffer that failed to allocate
        capacity: usize,
    },

    /// The `.xz` encoder failed to change to the filter chain of the next Block of the
    /// Block list (see [`crate::options::CompressionOptions::with_block_list`]).
    ///
    /// Upstream `xz` treats this as a fatal error and exits right away, without writing out
    /// the output that the encoder has produced since the output buffer was last written.
    FilterChainChange {
        /// Number of the filter chain, where 0 is the default filter chain
        chain: u32,
        /// Error reported by liblzma
        source: BackendError,
    },

    /// Compression or decompression was stopped by the callback set with
    /// [`crate::options::CompressionOptions::with_abort_check`] or
    /// [`crate::options::DecompressionOptions::with_abort_check`].
    Aborted,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Backend(err) => write!(f, "liblzma backend error: {err}"),
            Error::Io(err) => write!(f, "I/O error: {err}"),
            Error::Read(err) => write!(f, "read error: {err}"),
            Error::Write(err) => write!(f, "write error: {err}"),
            Error::ThreadingUnsupported { requested, mode } => write!(
                f,
                "threading with {requested} workers is not supported for decoder mode {mode:?}",
            ),
            Error::InvalidOption(message) => write!(f, "invalid option: {message}"),
            Error::CompromisedBackend { version } => write!(
                f,
                "refusing to use compromised liblzma release {version}; update your system",
            ),
            Error::MemlimitTooLow {
                required, limit, ..
            } => write!(
                f,
                "memory usage limit of {limit} bytes is too low for the given filter setup, \
                 {required} bytes are required",
            ),
            Error::MemlimitExceeded { required, limit } => write!(
                f,
                "memory usage limit of {limit} bytes was reached, the decoder reported a memory \
                 usage of {required} bytes",
            ),
            Error::AllocationFailed { capacity } => {
                write!(f, "unable to allocate temporary buffer of {capacity} bytes")
            }
            Error::FilterChainChange { chain, source } => {
                write!(f, "changing to filter chain {chain} failed: {source}")
            }
            Error::Aborted => f.write_str("operation aborted"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Backend(err) | Error::FilterChainChange { source: err, .. } => Some(err),
            Error::Io(err) | Error::Read(err) | Error::Write(err) => Some(err),
            _ => None,
        }
    }
}

impl From<BackendError> for Error {
    fn from(err: BackendError) -> Self {
        Error::Backend(err)
    }
}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Error::Io(err)
    }
}
