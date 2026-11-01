//! Raw encoder.
//!
//! This encoder targets raw liblzma filter streams without any container header or footer.

use crate::encoder::options::{FilterConfig, FilterType, Lzma1Options, RawFilters};
use crate::{Action, Error, Failure, Result, Stream};

use super::Progress;

/// Streaming encoder for raw filter output.
pub struct RawEncoder {
    stream: Option<Stream>,
    total_in: u64,
    total_out: u64,
    _filters: RawFilters,
}

impl RawEncoder {
    /// Creates a new raw encoder with the given filter chain.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::OptionsError`] if the linked liblzma rejects the filter chain.
    pub fn new(filters: &[FilterConfig], mut stream: Stream) -> Result<Self> {
        let filters = crate::encoder::options::prepare_filters(filters);
        crate::ffi::lzma_raw_encoder(&filters, &mut stream)?;
        Ok(Self::with_stream(filters, stream))
    }

    /// Creates a new raw LZMA1 encoder with the specified options.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::OptionsError`] if the linked liblzma rejects the filter chain.
    pub fn new_lzma1(options: Lzma1Options, mut stream: Stream) -> Result<Self> {
        let filters = crate::encoder::options::prepare_lzma1_filters(&options, FilterType::Lzma1);
        crate::ffi::lzma_raw_encoder(&filters, &mut stream)?;
        Ok(Self::with_stream(filters, stream))
    }

    /// Wraps `stream`, initialized as a raw encoder with `filters`.
    fn with_stream(filters: RawFilters, stream: Stream) -> Self {
        Self {
            stream: Some(stream),
            total_in: 0,
            total_out: 0,
            _filters: filters,
        }
    }

    /// Processes input data through the raw encoder.
    ///
    /// Unconsumed input (`input[bytes_read..]`) is not retained and must be passed again on the
    /// next call. Use [`Self::process_with_status`] to find out when a flush has completed.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ProgError`] if unsupported actions are used or the stream has
    /// already finished.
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

    /// Processes input data like [`Self::process`], also returning whether `action` has been
    /// completed.
    ///
    /// Besides [`Action::Run`] and [`Action::Finish`], the raw encoder supports
    /// [`Action::SyncFlush`] if all filters of the chain support flushing, which LZMA2 and
    /// Delta do. The encoder must then be called with the same action and the rest of the
    /// same input until the flush has been completed, after which encoding continues. Only a
    /// completed [`Action::Finish`] ends the stream.
    ///
    /// # Errors
    ///
    /// Returns a [`Failure`] with the same errors as [`Self::process`], and
    /// [`crate::Error::OptionsError`] if a filter of the chain doesn't support flushing,
    /// together with the input consumed and the output produced by the call before the error
    /// was detected.
    pub fn process_with_status(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        action: Action,
    ) -> std::result::Result<Progress, Failure> {
        if !matches!(action, Action::Run | Action::SyncFlush | Action::Finish) {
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

        // liblzma reports the completion of every action with `LZMA_STREAM_END`, but only
        // `LZMA_FINISH` ends the stream.
        if completed && action == Action::Finish {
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
}

impl Drop for RawEncoder {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.finish();
        }
    }
}

// SAFETY: Like the other stream wrappers, this type owns an independent `lzma_stream`.
unsafe impl Send for RawEncoder {}
