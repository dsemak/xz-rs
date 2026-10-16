//! Outcomes of a decoding step.

use std::fmt;

/// Status of the decoder after a successful [`super::Decoder::process_with_status`] call.
///
/// Besides `LZMA_OK` and `LZMA_STREAM_END`, liblzma reports a few informational codes when
/// the decoder was created with the corresponding [`super::options::Flags`]. They are not
/// errors: decoding continues normally with the next call. With
/// [`super::options::Flags::CONCATENATED`], they are reported again for every Stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Decoding continues (`LZMA_OK`).
    Ok,

    /// The end of the input was reached and the decoder is finished (`LZMA_STREAM_END`).
    StreamEnd,

    /// The Stream has no integrity check (`LZMA_NO_CHECK`), reported with
    /// [`super::options::Flags::NO_CHECK`].
    ///
    /// The legacy `.lzma` format has no integrity check either, so the auto decoder reports
    /// this for such input too.
    NoCheck,

    /// The integrity check of the Stream isn't supported by liblzma and won't be verified
    /// (`LZMA_UNSUPPORTED_CHECK`), reported with [`super::options::Flags::UNSUPPORTED_CHECK`].
    UnsupportedCheck {
        /// Check ID from the Stream Header.
        check_id: u32,
    },

    /// The integrity check type of the Stream has become known (`LZMA_GET_CHECK`),
    /// reported with [`super::options::Flags::ANY_CHECK`].
    GetCheck {
        /// Check ID from the Stream Header (`LZMA_CHECK_NONE` for `.lzma` input and
        /// `LZMA_CHECK_CRC32` for `.lz` input).
        check_id: u32,
    },
}

impl Status {
    /// Returns the check ID of the Stream if this status reports it: `Some(0)`
    /// (`LZMA_CHECK_NONE`) for [`Status::NoCheck`], the reported ID for
    /// [`Status::UnsupportedCheck`] and [`Status::GetCheck`], and `None` otherwise.
    pub fn check_id(self) -> Option<u32> {
        match self {
            Status::NoCheck => Some(liblzma_sys::lzma_check_LZMA_CHECK_NONE),
            Status::UnsupportedCheck { check_id } | Status::GetCheck { check_id } => Some(check_id),
            Status::Ok | Status::StreamEnd => None,
        }
    }
}

/// Result of a successful [`super::Decoder::process_with_status`] or
/// [`super::RawDecoder::process_with_status`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// Number of input bytes consumed by the call.
    pub bytes_read: usize,

    /// Number of output bytes produced by the call.
    pub bytes_written: usize,

    /// Status of the decoder after the call.
    pub status: Status,
}

/// Error of a failed [`super::Decoder::process_with_status`] or
/// [`super::RawDecoder::process_with_status`] call, with the progress the call made before
/// liblzma detected the error.
///
/// liblzma may consume input and produce output in the same call that fails, e.g. decode the
/// data that precedes corrupt input or a complete Stream followed by invalid data. Upstream
/// `xz` writes that output before reporting the error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    /// Error reported by liblzma.
    pub error: crate::Error,

    /// Number of input bytes consumed by the call before the error.
    pub bytes_read: usize,

    /// Number of output bytes produced by the call before the error.
    pub bytes_written: usize,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for Failure {}

impl From<Failure> for crate::Error {
    fn from(failure: Failure) -> Self {
        failure.error
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that only the check-related statuses report a check ID.
    #[test]
    fn check_id_of_each_status() {
        assert_eq!(Status::Ok.check_id(), None);
        assert_eq!(Status::StreamEnd.check_id(), None);
        assert_eq!(Status::NoCheck.check_id(), Some(0));
        assert_eq!(Status::UnsupportedCheck { check_id: 2 }.check_id(), Some(2));
        assert_eq!(Status::GetCheck { check_id: 10 }.check_id(), Some(10));
    }
}
