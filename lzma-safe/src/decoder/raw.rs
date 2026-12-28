//! Decoder for raw filter streams, without any container headers.

use crate::encoder::options::{FilterConfig, FilterType, Lzma1Options, RawFilters};
use crate::{Action, Error, Result, Stream};

use super::{options, Failure, Progress, Status};

/// Streaming decoder for raw filter input.
pub struct RawDecoder {
    options: options::Options,
    stream: Option<Stream>,
    total_in: u64,
    total_out: u64,
    /// Option buffers that liblzma points to while decoding.
    _filters: RawFilters,
}

impl RawDecoder {
    /// Creates a new raw decoder with the given filter chain.
    ///
    /// # Parameters
    ///
    /// * `memlimit` - Memory usage limit in bytes. liblzma's raw decoder has no limit of its
    ///   own, so the chain's memory usage is checked against it up front, as `xz` does.
    /// * `flags` - Decoder flags.
    /// * `filters` - Filter chain the data was encoded with.
    /// * `stream` - Stream to decode with.
    ///
    /// # Returns
    ///
    /// The new decoder.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::OptionsError`] if liblzma rejects the filter chain and
    /// [`crate::Error::MemLimitError`] if it needs more memory than `memlimit`.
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
    /// * `memlimit` - Memory usage limit in bytes, see [`Self::new`].
    /// * `flags` - Decoder flags.
    /// * `lzma1` - LZMA1 filter options.
    /// * `stream` - Stream to decode with.
    ///
    /// # Returns
    ///
    /// The new decoder.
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

    /// Decompresses raw filter input. Call it until [`Action::Finish`] completes and
    /// [`Self::is_finished`] returns `true`.
    ///
    /// # Parameters
    ///
    /// * `input` - Compressed data.
    /// * `output` - Buffer for decompressed data.
    /// * `action` - What to do with the input, e.g. [`Action::Run`] or [`Action::Finish`].
    ///
    /// # Returns
    ///
    /// `(bytes_read, bytes_written)`. Unconsumed input (`input[bytes_read..]`) is not kept
    /// and must be passed again. The progress of a failing call is lost; use
    /// [`Self::process_with_status`] to get it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::BufError`] if no progress is possible or, with
    /// [`Action::Finish`], if the input is empty or truncated; the stream stays open then.
    /// Returns [`crate::Error::DataError`] for corrupt input, [`crate::Error::ProgError`] if
    /// decoding has already finished, or another error reported by liblzma.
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

    /// Decompresses like [`Self::process`], also returning the status: [`Status::StreamEnd`]
    /// once the stream has ended and [`Status::Ok`] otherwise.
    ///
    /// # Parameters
    ///
    /// * `input` - Compressed data.
    /// * `output` - Buffer for decompressed data.
    /// * `action` - What to do with the input, e.g. [`Action::Run`] or [`Action::Finish`].
    ///
    /// # Returns
    ///
    /// The [`Progress`] made by the call and the decoder status.
    ///
    /// # Errors
    ///
    /// Returns a [`Failure`] with the same errors as [`Self::process`] and the progress made
    /// before the error, e.g. the data that precedes corrupt input.
    pub fn process_with_status(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        action: Action,
    ) -> std::result::Result<Progress, Failure> {
        let Some(mut stream) = self.stream.take() else {
            return Err(Failure::without_progress(Error::ProgError));
        };

        // `input` is borrowed only for this call, so a pointer left from a previous call may
        // be dangling.
        stream.set_next_input(input);
        stream.set_next_out(output);

        let input_before = stream.avail_in();
        let output_before = stream.avail_out();

        let mut result = crate::ffi::lzma_code(&mut stream, action);
        let mut bytes_read = input_before - stream.avail_in();
        let mut bytes_written = output_before - stream.avail_out();

        // With `Action::Finish` and no progress, liblzma may need more calls to reach
        // `LZMA_STREAM_END`. If it can't, the second call without progress fails with
        // `LZMA_BUF_ERROR`, meaning the input is empty or truncated.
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

// SAFETY: Like `Decoder`, this type exclusively owns its `lzma_stream`.
unsafe impl Send for RawDecoder {}
