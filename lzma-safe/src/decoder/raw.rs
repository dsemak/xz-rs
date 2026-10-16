//! Raw decoder.
//!
//! This decoder processes raw liblzma filter streams without any container metadata.

use crate::encoder::options::{FilterConfig, FilterType, Lzma1Options, RawFilters};
use crate::{Action, Error, Result, Stream};

use super::{options, Failure, Progress, Status};

/// Streaming decoder for raw filter input.
pub struct RawDecoder {
    options: options::Options,
    stream: Option<Stream>,
    total_in: u64,
    total_out: u64,
    _filters: RawFilters,
}

impl RawDecoder {
    /// Creates a new raw decoder with the given filter chain.
    ///
    /// # Parameters
    ///
    /// * `memlimit` - Maximum memory usage for decoding (in bytes). The raw decoder of liblzma
    ///   has no memory usage limit, so the memory usage of the filter chain is checked against
    ///   it here, like upstream `xz` does before decoding raw data.
    /// * `flags` - Decoder behavior flags (see [`options::Flags`]).
    /// * `filters` - Filter chain the data was encoded with.
    /// * `stream` - An initialized [`Stream`] for LZMA operations.
    ///
    /// # Returns
    ///
    /// Returns a new [`RawDecoder`] if successful.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::OptionsError`] if the linked liblzma rejects the filter chain.
    /// Returns [`crate::Error::MemLimitError`] if the filter chain needs more memory than
    /// `memlimit`.
    pub fn new(
        memlimit: u64,
        flags: options::Flags,
        filters: &[FilterConfig],
        stream: Stream,
    ) -> Result<Self> {
        let filters = crate::encoder::options::prepare_filters(filters);
        Self::with_filters(memlimit, flags, filters, stream)
    }

    /// Creates a new raw LZMA1 decoder.
    ///
    /// # Parameters
    ///
    /// * `memlimit` - Maximum memory usage for decoding (in bytes), see [`Self::new`].
    /// * `flags` - Decoder behavior flags (see [`options::Flags`]).
    /// * `lzma1` - LZMA1 filter options.
    /// * `stream` - An initialized [`Stream`] for LZMA operations.
    ///
    /// # Returns
    ///
    /// Returns a new [`RawDecoder`] if successful.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::new`].
    pub fn new_lzma1(
        memlimit: u64,
        flags: options::Flags,
        lzma1: Lzma1Options,
        stream: Stream,
    ) -> Result<Self> {
        let filters = crate::encoder::options::prepare_lzma1_filters(&lzma1, FilterType::Lzma1);
        Self::with_filters(memlimit, flags, filters, stream)
    }

    /// Initializes `stream` as a raw decoder with the prepared `filters`, see [`Self::new`].
    fn with_filters(
        memlimit: u64,
        flags: options::Flags,
        filters: RawFilters,
        mut stream: Stream,
    ) -> Result<Self> {
        let options = options::Options {
            memlimit,
            flags,
            ..Default::default()
        };
        if crate::ffi::lzma_raw_decoder_memusage(&filters).is_some_and(|usage| usage > memlimit) {
            return Err(Error::MemLimitError);
        }
        crate::ffi::lzma_raw_decoder(&filters, &mut stream)?;

        Ok(Self {
            options,
            stream: Some(stream),
            total_in: 0,
            total_out: 0,
            _filters: filters,
        })
    }

    /// Decompresses raw filter input.
    ///
    /// Feeds compressed bytes into the underlying liblzma stream and writes decompressed
    /// output into `output`. Call repeatedly until [`Action::Finish`] completes the stream
    /// and [`is_finished()`](Self::is_finished) returns `true`.
    ///
    /// # Parameters
    ///
    /// * `input` - Buffer containing compressed data to decode.
    /// * `output` - Buffer to write decompressed data into.
    /// * `action` - Decoding action (e.g. [`Action::Run`], [`Action::Finish`]).
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::BufError`] if no progress is possible (e.g. output buffer too small)
    /// or, with [`Action::Finish`], if the input is empty or truncated. The stream is left
    /// unfinished in that case.
    /// Returns [`crate::Error::DataError`] if input data is corrupted.
    /// Returns [`crate::Error::MemError`] if memory allocation fails.
    /// Returns [`crate::Error::MemLimitError`] if the configured memory limit is exceeded.
    /// Returns [`crate::Error::ProgError`] if the decoder is misused (e.g. calling after finish).
    ///
    /// # Returns
    ///
    /// Returns a tuple `(bytes_read, bytes_written)` on success, indicating how much input
    /// was consumed and output produced in this call. End-of-stream is reported as `Ok`, not
    /// as an error. Unconsumed input (`input[bytes_read..]`) is not retained and must be passed
    /// again on the next call. The progress made by a failing call is not reported; use
    /// [`Self::process_with_status`] to get it.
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

    /// Decompresses raw LZMA1 filter input like [`Self::process`], also returning the status
    /// of the decoder: [`Status::StreamEnd`] once the stream has ended and [`Status::Ok`]
    /// otherwise.
    ///
    /// # Parameters
    ///
    /// * `input` - Buffer containing compressed data to decode.
    /// * `output` - Buffer to write decompressed data into.
    /// * `action` - Decoding action (e.g. [`Action::Run`], [`Action::Finish`]).
    ///
    /// # Errors
    ///
    /// Returns a [`Failure`] with the same errors as [`Self::process`], together with the
    /// input consumed and the output produced by the call before the error was detected,
    /// e.g. the data that precedes corrupt input.
    ///
    /// # Returns
    ///
    /// Returns the [`Progress`] made by the call: how much input was consumed and output
    /// produced, and the status of the decoder.
    pub fn process_with_status(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        action: Action,
    ) -> std::result::Result<Progress, Failure> {
        let Some(mut stream) = self.stream.take() else {
            return Err(Failure {
                error: Error::ProgError,
                bytes_read: 0,
                bytes_written: 0,
            });
        };

        // Always replace the input window: `input` is only borrowed for this call, so a pointer
        // left over from a previous call may already be dangling.
        stream.set_next_input(input);
        stream.set_next_out(output);

        let input_before = stream.avail_in();
        let output_before = stream.avail_out();

        let mut result = crate::ffi::lzma_code(&mut stream, action);
        let mut bytes_read = input_before - stream.avail_in();
        let mut bytes_written = output_before - stream.avail_out();

        // liblzma may need more calls to reach `LZMA_STREAM_END` after a call to finish without
        // progress. If it cannot get there, the second call without progress fails with
        // `LZMA_BUF_ERROR`, which means that the input is empty or truncated.
        if action == Action::Finish && bytes_read == 0 && bytes_written == 0 {
            const MAX_RETRIES: usize = 2;

            for _ in 0..MAX_RETRIES {
                if !matches!(result, Ok(())) {
                    break;
                }

                let in_before = stream.avail_in();
                let out_before = stream.avail_out();
                result = crate::ffi::lzma_code(&mut stream, action);
                let read_delta = in_before - stream.avail_in();
                let written_delta = out_before - stream.avail_out();
                bytes_read += read_delta;
                bytes_written += written_delta;

                // Stop retrying once the stream has ended or progress was made.
                if matches!(result, Err(Error::StreamEnd)) || read_delta != 0 || written_delta != 0
                {
                    break;
                }
            }
        }

        self.total_in = stream.total_in();
        self.total_out = stream.total_out();

        let status = match result {
            Ok(()) => {
                self.stream = Some(stream);
                Status::Ok
            }
            Err(Error::StreamEnd) => {
                stream.finish();
                Status::StreamEnd
            }
            Err(error) => {
                self.stream = Some(stream);
                return Err(Failure {
                    error,
                    bytes_read,
                    bytes_written,
                });
            }
        };
        Ok(Progress {
            bytes_read,
            bytes_written,
            status,
        })
    }

    /// Whether the underlying stream has been closed.
    pub fn is_finished(&self) -> bool {
        self.stream.is_none()
    }

    /// Total number of bytes consumed from the input side.
    pub fn total_in(&self) -> u64 {
        self.total_in
    }

    /// Total number of bytes produced by the decoder.
    pub fn total_out(&self) -> u64 {
        self.total_out
    }

    /// Memory limit passed to the decoder.
    pub fn memlimit(&self) -> u64 {
        self.options.memlimit
    }

    /// Flags configured for decoding.
    pub fn flags(&self) -> options::Flags {
        self.options.flags
    }
}

impl Drop for RawDecoder {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.finish();
        }
    }
}

// SAFETY: Like the other stream wrappers, this type owns an independent `lzma_stream`.
unsafe impl Send for RawDecoder {}
