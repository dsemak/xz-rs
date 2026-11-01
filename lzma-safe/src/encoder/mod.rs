//! High-level encoder built on top of `liblzma`.

use crate::{Action, Result, Stream};

mod alone;
pub mod options;
mod raw;
#[cfg(test)]
mod tests;

pub use crate::Failure;
pub use alone::AloneEncoder;
pub use options::Options;
pub use raw::RawEncoder;

/// Result of a successful [`Encoder::process_with_status`],
/// [`RawEncoder::process_with_status`] or [`AloneEncoder::process_with_status`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// Number of input bytes consumed by the call.
    pub bytes_read: usize,

    /// Number of output bytes produced by the call.
    pub bytes_written: usize,

    /// Whether the action of the call has been completed (`LZMA_STREAM_END`): the stream has
    /// ended after [`Action::Finish`], or the requested flush has been done.
    pub completed: bool,
}

/// Safe wrapper around an `lzma_stream` configured for compression.
pub struct Encoder {
    /// Encoder configuration options (compression level, check, threads, etc.).
    options: Options,
    /// Underlying LZMA stream. `None` if encoding is finished or stream is dropped.
    stream: Option<Stream>,
    /// Total number of bytes read from input so far.
    total_in: u64,
    /// Total number of bytes written to output so far.
    total_out: u64,
    /// Keeps the option buffers of every filter chain passed to liblzma alive until the
    /// encoder is dropped. liblzma keeps shallow copies of the chains, which still point to
    /// these buffers (such as a preset dictionary), and may initialize a Block encoder from
    /// an older copy even after the chain has been changed with [`Encoder::update_filters`].
    prepared_filters: Vec<options::RawFilters>,
}

impl Encoder {
    /// Creates a new single-threaded encoder with the given compression level and integrity check.
    ///
    /// # Parameters
    ///
    /// * `level` - Compression level or preset to use (see [`options::Compression`]).
    /// * `check` - Integrity check type (see [`options::IntegrityCheck`]).
    /// * `stream` - An initialized [`Stream`] for LZMA operations.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::OptionsError`] if the encoder options are invalid.
    /// Returns [`crate::Error::MemError`] if memory allocation fails.
    /// Returns [`crate::Error::MemLimitError`] if the memory limit is exceeded.
    /// Returns [`crate::Error::UnsupportedCheck`] if the integrity check type is not supported.
    /// Returns [`crate::Error::ProgError`] if the encoder is misused.
    ///
    /// # Returns
    ///
    /// Returns the new encoder if successful.
    pub fn new(
        level: options::Compression,
        check: options::IntegrityCheck,
        mut stream: Stream,
    ) -> Result<Self> {
        let options = Options {
            level,
            check,
            ..Default::default()
        };

        crate::ffi::lzma_easy_encoder(options.level, options.check, &mut stream)?;

        Ok(Encoder {
            options,
            stream: Some(stream),
            total_in: 0,
            total_out: 0,
            prepared_filters: Vec::new(),
        })
    }

    /// Creates a new single-threaded encoder with a custom filter chain and integrity check.
    ///
    /// # Parameters
    ///
    /// * `filters` - Filter chain to use (see [`options::FilterConfig`]).
    /// * `check` - Integrity check type (see [`options::IntegrityCheck`]).
    /// * `stream` - An initialized [`Stream`] for LZMA operations.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::OptionsError`] if the filter chain is invalid.
    /// Returns [`crate::Error::MemError`] if memory allocation fails.
    /// Returns [`crate::Error::UnsupportedCheck`] if the integrity check type is not supported.
    /// Returns [`crate::Error::ProgError`] if the encoder is misused.
    ///
    /// # Returns
    ///
    /// Returns the new encoder if successful.
    pub fn new_with_filters(
        filters: Vec<options::FilterConfig>,
        check: options::IntegrityCheck,
        mut stream: Stream,
    ) -> Result<Self> {
        let prepared_filters = options::prepare_filters(&filters);
        crate::ffi::lzma_stream_encoder(&prepared_filters, check, &mut stream)?;

        Ok(Encoder {
            options: Options {
                check,
                filters,
                ..Default::default()
            },
            stream: Some(stream),
            total_in: 0,
            total_out: 0,
            prepared_filters: vec![prepared_filters],
        })
    }

    /// Creates a new multi-threaded encoder with the specified options.
    ///
    /// # Parameters
    ///
    /// * `options` - Encoder configuration (see [`Options`]).
    /// * `stream` - An initialized [`Stream`] for LZMA operations.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::OptionsError`] if the encoder options are invalid.
    /// Returns [`crate::Error::MemError`] if memory allocation fails.
    /// Returns [`crate::Error::MemLimitError`] if the memory limit is exceeded.
    /// Returns [`crate::Error::UnsupportedCheck`] if the integrity check type is not supported.
    /// Returns [`crate::Error::ProgError`] if the encoder is misused.
    ///
    /// # Returns
    ///
    /// Returns the new encoder if successful.
    pub fn new_mt(options: Options, mut stream: Stream) -> Result<Self> {
        let prepared_filters = crate::ffi::lzma_stream_encoder_mt(&options, &mut stream)?;

        Ok(Encoder {
            options,
            stream: Some(stream),
            total_in: 0,
            total_out: 0,
            prepared_filters: prepared_filters.into_iter().collect(),
        })
    }

    /// Processes input data through the encoder, producing compressed output.
    ///
    /// # Parameters
    ///
    /// * `input` - Input data to compress.
    /// * `output` - Output buffer for compressed data.
    /// * `action` - Action to perform (e.g., [`Action::Run`], [`Action::Finish`]).
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::BufError`] if no progress is possible (e.g., output buffer too small).
    /// Returns [`crate::Error::DataError`] if input data is corrupted.
    /// Returns [`crate::Error::MemError`] if memory allocation fails.
    /// Returns [`crate::Error::ProgError`] if the encoder is misused (e.g., called again after
    /// the stream has finished).
    ///
    /// # Returns
    ///
    /// Returns a tuple `(bytes_read, bytes_written)` indicating how many bytes were consumed from
    /// the input and how many bytes were written to the output. Unconsumed input
    /// (`input[bytes_read..]`) is not retained and must be passed again on the next call.
    /// Use [`Self::process_with_status`] to find out when a flush has completed.
    pub fn process(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        action: Action,
    ) -> Result<(usize, usize)> {
        self.process_with_status(input, output, action)
            .map(|progress| (progress.bytes_read, progress.bytes_written))
            .map_err(crate::Error::from)
    }

    /// Compresses input data like [`Self::process`], also returning whether `action` has
    /// been completed.
    ///
    /// The stream ends only once [`Action::Finish`] has been completed. With one of the
    /// flushing actions, such as [`Action::SyncFlush`] or [`Action::FullBarrier`], the
    /// encoder must be called with the same action and the rest of the same input until the
    /// action has been completed, after which encoding continues.
    ///
    /// # Errors
    ///
    /// Returns a [`Failure`] with the same errors as [`Self::process`], together with the
    /// input consumed and the output produced by the call before the error was detected,
    /// e.g. the Stream Header written before the options of the first Block turn out to be
    /// unsupported.
    ///
    /// # Returns
    ///
    /// Returns the [`Progress`] made by the call.
    pub fn process_with_status(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        action: Action,
    ) -> std::result::Result<Progress, Failure> {
        let Some(mut stream) = self.stream.take() else {
            // Stream is already finished; this is a logic error.
            return Err(Failure::without_progress(crate::Error::ProgError));
        };

        // Always replace the input window: `input` is only borrowed for this call, so a pointer
        // left over from a previous call may already be dangling.
        stream.set_next_input(input);

        // Set up output buffer pointers and lengths for the FFI call.
        stream.set_next_out(output);

        let input_before = stream.avail_in();
        let output_before = stream.avail_out();

        let result = crate::ffi::lzma_code(&mut stream, action);
        let bytes_read = input_before - stream.avail_in();
        let bytes_written = output_before - stream.avail_out();

        // Update total bytes processed.
        self.total_in = stream.total_in();
        self.total_out = stream.total_out();

        let completed = match result {
            Ok(()) => false,
            Err(crate::Error::StreamEnd) => true,
            Err(error) => {
                // On error, retain the stream for possible recovery or inspection.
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

    /// Changes the filter chain used for the following Blocks, like `xz --block-list` does
    /// to use the filter chains of `--filters1` to `--filters9`.
    ///
    /// The chain should be changed only between Blocks, that is, right after a flushing
    /// action that finishes the current Block, such as [`Action::FullBarrier`], has been
    /// completed. The single-threaded encoder can also change the options of the filters in
    /// the middle of a Block if the filters themselves stay the same.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::OptionsError`] if the filter chain is invalid.
    /// Returns [`crate::Error::MemError`] if memory allocation fails.
    /// Returns [`crate::Error::ProgError`] if the encoder has finished or can't change the
    /// filter chain at this point.
    ///
    /// The option buffers of every chain passed in, such as a preset dictionary, are kept
    /// until the encoder is dropped, because the multi-threaded encoder may still initialize
    /// Blocks from older chains.
    pub fn update_filters(&mut self, filters: &[options::FilterConfig]) -> Result<()> {
        let Some(stream) = self.stream.as_mut() else {
            return Err(crate::Error::ProgError);
        };
        let prepared_filters = options::prepare_filters(filters);
        crate::ffi::lzma_filters_update(stream, &prepared_filters)?;
        self.prepared_filters.push(prepared_filters);
        Ok(())
    }

    /// Whether the underlying stream has been closed.
    pub fn is_finished(&self) -> bool {
        self.stream.is_none()
    }

    /// Number of worker threads configured for compression.
    pub fn threads(&self) -> u32 {
        self.options.threads
    }

    /// The compression preset passed to the encoder.
    pub fn compression_level(&self) -> options::Compression {
        self.options.level
    }

    /// Which integrity check will be stored in the output stream.
    pub fn check(&self) -> options::IntegrityCheck {
        self.options.check
    }

    /// Total number of input bytes consumed.
    pub fn total_in(&self) -> u64 {
        self.total_in
    }

    /// Total number of output bytes emitted.
    pub fn total_out(&self) -> u64 {
        self.total_out
    }

    /// Amount of input the encoder has processed and of output it has produced, returned as
    /// `(progress_in, progress_out)`, like `lzma_get_progress()`.
    ///
    /// The multi-threaded encoder reports the input and output its threads have processed
    /// so far, which can be less input than [`Self::total_in`], as it buffers input that
    /// hasn't been compressed yet, and more output than [`Self::total_out`], as it buffers
    /// output that hasn't been returned yet. The single-threaded encoder reports
    /// [`Self::total_in`] and [`Self::total_out`], as does any encoder once encoding has
    /// finished.
    pub fn progress(&mut self) -> (u64, u64) {
        self.stream.as_mut().map_or(
            (self.total_in, self.total_out),
            crate::ffi::lzma_get_progress,
        )
    }
}

impl Drop for Encoder {
    /// Ensures the underlying stream is finalized and resources are released.
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.finish();
        }
    }
}

// SAFETY: Encoder is Send because the underlying lzma_stream is not shared across threads.
// liblzma streams are not thread-safe for concurrent access, so Sync is not implemented.
unsafe impl Send for Encoder {}
