//! Legacy `.lzma` (`LZMA_Alone`) encoder.
//!
//! This encoder targets the historical `.lzma` file format. It exists for compatibility with
//! legacy tools and data sets.
//!
//! The format supports only LZMA1 and does not include an integrity check field. As a result,
//! only [`crate::Action::Run`] and [`crate::Action::Finish`] are supported.

use crate::encoder::options::Lzma1Options;
use crate::{Action, Error, Failure, Result, Stream};

use super::Progress;

/// Streaming encoder for the legacy `.lzma` (`LZMA_Alone`) container format.
///
/// This is a thin safe wrapper around `lzma_alone_encoder()` + `lzma_code()`.
pub struct AloneEncoder {
    options: Lzma1Options,
    stream: Option<Stream>,
    total_in: u64,
    total_out: u64,
}

impl AloneEncoder {
    /// Create a new `.lzma` encoder with the specified LZMA1 options.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::OptionsError`] if the options are invalid for the linked liblzma.
    pub fn new(options: Lzma1Options, mut stream: Stream) -> Result<Self> {
        crate::ffi::lzma_alone_encoder(options.as_raw(), &mut stream)?;
        Ok(Self {
            options,
            stream: Some(stream),
            total_in: 0,
            total_out: 0,
        })
    }

    /// Process input data through the encoder, producing `.lzma` output.
    ///
    /// Unconsumed input (`input[bytes_read..]`) is not retained and must be passed again on the
    /// next call.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ProgError`] if `action` isn't supported by the `.lzma` container
    /// or the stream has already finished.
    pub fn process(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        action: Action,
    ) -> Result<(usize, usize)> {
        self.process_with_status(input, output, action)
            .map(|progress| (progress.bytes_read, progress.bytes_written))
            .map_err(Error::from)
    }

    /// Processes input data like [`Self::process`], also returning whether the stream has
    /// ended, which [`Progress::completed`] reports once [`Action::Finish`] has been completed.
    ///
    /// # Errors
    ///
    /// Returns a [`Failure`] with the same errors as [`Self::process`], together with the
    /// input consumed and the output produced by the call before the error was detected.
    pub fn process_with_status(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        action: Action,
    ) -> std::result::Result<Progress, Failure> {
        if !matches!(action, Action::Run | Action::Finish) {
            return Err(Failure::without_progress(Error::ProgError));
        }

        let Some(mut stream) = self.stream.take() else {
            return Err(Failure::without_progress(Error::ProgError));
        };

        // Always replace the input window: `input` is only borrowed for this call, so a pointer
        // left over from a previous call may already be dangling.
        stream.set_next_input(input);
        stream.set_next_out(output);

        let input_before = stream.avail_in();
        let output_before = stream.avail_out();

        let result = crate::ffi::lzma_code(&mut stream, action);
        let bytes_read = input_before - stream.avail_in();
        let bytes_written = output_before - stream.avail_out();

        self.total_in = stream.total_in();
        self.total_out = stream.total_out();

        let completed = match result {
            Ok(()) => false,
            Err(Error::StreamEnd) => true,
            Err(error) => {
                self.stream = Some(stream);
                return Err(Failure {
                    error,
                    bytes_read,
                    bytes_written,
                });
            }
        };

        if completed {
            stream.finish();
        } else {
            self.stream = Some(stream);
        }

        Ok(Progress {
            bytes_read,
            bytes_written,
            completed,
        })
    }

    /// Whether the underlying stream has been closed.
    pub fn is_finished(&self) -> bool {
        self.stream.is_none()
    }

    /// Total number of input bytes consumed.
    pub fn total_in(&self) -> u64 {
        self.total_in
    }

    /// Total number of output bytes emitted.
    pub fn total_out(&self) -> u64 {
        self.total_out
    }

    /// Access to the LZMA1 options used by this encoder.
    pub fn options(&self) -> &Lzma1Options {
        &self.options
    }
}

impl Drop for AloneEncoder {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.finish();
        }
    }
}

// SAFETY: Like `Encoder`, this type owns an independent `lzma_stream`.
unsafe impl Send for AloneEncoder {}
