//! High-level decompression helpers built on top of `liblzma`.

use crate::{Action, Result, Stream};

mod file_info;
mod index;
mod lzma1;
pub mod options;
mod raw;
mod status;
#[cfg(test)]
mod tests;

pub use crate::Failure;
pub use file_info::FileInfoDecoder;
pub use index::IndexDecoder;
pub use lzma1::{Lzma1Properties, LZMA1_PROPERTIES_SIZE};
pub use options::Options;
pub use raw::RawDecoder;
pub use status::{Progress, Status};

/// Safe wrapper around an `lzma_stream` configured for decompression.
pub struct Decoder {
    /// Decoder configuration.
    options: Options,
    /// Memory usage limit that makes decoding fail when exceeded.
    memlimit: u64,
    /// Underlying LZMA stream; `None` once decoding has finished.
    stream: Option<Stream>,
    /// Total number of bytes read from input so far.
    total_in: u64,
    /// Total number of bytes written to output so far.
    total_out: u64,
    /// Check ID of the latest Stream whose integrity check type the decoder reported.
    check_id: Option<u32>,
}

impl Decoder {
    /// Creates a `.xz` decoder.
    ///
    /// # Parameters
    ///
    /// * `memlimit` - Memory usage limit in bytes.
    /// * `flags` - Decoder flags.
    /// * `stream` - Stream to decode with.
    ///
    /// # Errors
    ///
    /// Returns the error reported by liblzma, such as [`crate::Error::OptionsError`] for
    /// unsupported options or [`crate::Error::MemError`].
    ///
    /// # Returns
    ///
    /// The new decoder.
    pub fn new(memlimit: u64, flags: options::Flags, mut stream: Stream) -> Result<Self> {
        let options = Options {
            memlimit,
            flags,
            ..Default::default()
        };

        crate::ffi::lzma_stream_decoder(options.memlimit, options.flags, &mut stream)?;

        Ok(Decoder {
            options,
            memlimit,
            stream: Some(stream),
            total_in: 0,
            total_out: 0,
            check_id: None,
        })
    }

    /// Creates a decoder that detects the format: `.xz`, `.lzma` or `.lz`.
    ///
    /// # Parameters
    ///
    /// * `memlimit` - Memory usage limit in bytes.
    /// * `flags` - Decoder flags.
    /// * `stream` - Stream to decode with.
    ///
    /// # Errors
    ///
    /// Returns the error reported by liblzma, such as [`crate::Error::OptionsError`] for
    /// unsupported options or [`crate::Error::MemError`].
    ///
    /// # Returns
    ///
    /// The new decoder.
    pub fn new_auto(memlimit: u64, flags: options::Flags, mut stream: Stream) -> Result<Self> {
        let options = Options {
            memlimit,
            flags,
            ..Default::default()
        };

        crate::ffi::lzma_auto_decoder(options.memlimit, options.flags, &mut stream)?;

        Ok(Decoder {
            options,
            memlimit,
            stream: Some(stream),
            total_in: 0,
            total_out: 0,
            check_id: None,
        })
    }

    /// Creates a decoder for the legacy `.lzma` format.
    ///
    /// # Parameters
    ///
    /// * `memlimit` - Memory usage limit in bytes.
    /// * `stream` - Stream to decode with.
    ///
    /// # Errors
    ///
    /// Returns the error reported by liblzma, such as [`crate::Error::OptionsError`] for
    /// unsupported options or [`crate::Error::MemError`].
    ///
    /// # Returns
    ///
    /// The new decoder.
    pub fn new_alone(memlimit: u64, mut stream: Stream) -> Result<Self> {
        let options = Options {
            memlimit,
            ..Default::default()
        };

        crate::ffi::lzma_alone_decoder(options.memlimit, &mut stream)?;

        Ok(Decoder {
            stream: Some(stream),
            options,
            memlimit,
            total_in: 0,
            total_out: 0,
            check_id: None,
        })
    }

    /// Creates a decoder for the lzip `.lz` format.
    ///
    /// With [`options::Flags::CONCATENATED`], all members are decoded, and data that follows
    /// them and doesn't start with the lzip magic bytes is left unconsumed. Without it,
    /// decoding stops after the first member.
    ///
    /// # Parameters
    ///
    /// * `memlimit` - Memory usage limit in bytes.
    /// * `flags` - Decoder flags.
    /// * `stream` - Stream to decode with.
    ///
    /// # Errors
    ///
    /// Returns the error reported by liblzma, such as [`crate::Error::OptionsError`] for
    /// unsupported options or [`crate::Error::MemError`].
    ///
    /// # Returns
    ///
    /// The new decoder.
    pub fn new_lzip(memlimit: u64, flags: options::Flags, mut stream: Stream) -> Result<Self> {
        let options = Options {
            memlimit,
            flags,
            ..Default::default()
        };

        crate::ffi::lzma_lzip_decoder(options.memlimit, options.flags, &mut stream)?;

        Ok(Decoder {
            options,
            memlimit,
            stream: Some(stream),
            total_in: 0,
            total_out: 0,
            check_id: None,
        })
    }

    /// Creates a multi-threaded `.xz` decoder.
    ///
    /// Decoding fails with [`crate::Error::MemLimitError`] only if the memory usage exceeds
    /// [`Options::memlimit_stop`]; [`Options::memlimit`] merely limits the number of threads.
    ///
    /// # Parameters
    ///
    /// * `options` - Decoder configuration.
    /// * `stream` - Stream to decode with.
    ///
    /// # Errors
    ///
    /// Returns the error reported by liblzma, such as [`crate::Error::OptionsError`] for
    /// unsupported options or [`crate::Error::MemError`].
    ///
    /// # Returns
    ///
    /// The new decoder.
    pub fn new_mt(options: Options, mut stream: Stream) -> Result<Self> {
        crate::ffi::lzma_stream_decoder_mt(&options, &mut stream)?;

        Ok(Decoder {
            memlimit: options.memlimit_stop,
            options,
            stream: Some(stream),
            total_in: 0,
            total_out: 0,
            check_id: None,
        })
    }

    /// Decompresses input data.
    ///
    /// The informational statuses requested with [`options::Flags::NO_CHECK`],
    /// [`options::Flags::UNSUPPORTED_CHECK`] and [`options::Flags::ANY_CHECK`] count as
    /// success; use [`Self::process_with_status`] to observe them.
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
            .map_err(crate::Error::from)
    }

    /// Decompresses input data like [`Self::process`], also returning the status of the
    /// decoder.
    ///
    /// Besides [`Status::Ok`] and [`Status::StreamEnd`], the status can be one of the
    /// informational statuses requested with the decoder flags, possibly without any
    /// progress. Decoding continues normally after them, as after [`Status::Ok`].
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
            return Err(Failure::without_progress(crate::Error::ProgError));
        };

        // `input` is borrowed only for this call, so a pointer left from a previous call may
        // be dangling.
        stream.set_next_input(input);
        stream.set_next_out(output);

        let input_before = stream.avail_in();
        let output_before = stream.avail_out();

        let mut result = crate::ffi::lzma_code_decoder(&mut stream, action);
        let mut bytes_read = input_before - stream.avail_in();
        let mut bytes_written = output_before - stream.avail_out();

        // With `Action::Finish` and no progress, liblzma may need more calls to reach
        // `LZMA_STREAM_END`. If it can't, the second call without progress fails with
        // `LZMA_BUF_ERROR`, meaning the input is empty or truncated.
        if action == Action::Finish && bytes_read == 0 && bytes_written == 0 {
            const MAX_RETRIES: usize = 2;

            for _ in 0..MAX_RETRIES {
                if !matches!(result, Ok(Status::Ok)) {
                    break;
                }

                let in_before = stream.avail_in();
                let out_before = stream.avail_out();
                result = crate::ffi::lzma_code_decoder(&mut stream, action);
                let read_delta = in_before - stream.avail_in();
                let written_delta = out_before - stream.avail_out();
                bytes_read += read_delta;
                bytes_written += written_delta;

                if matches!(result, Ok(Status::StreamEnd)) || read_delta != 0 || written_delta != 0
                {
                    break;
                }
            }
        }

        self.total_in = stream.total_in();
        self.total_out = stream.total_out();

        match result {
            Ok(status) => {
                if let Some(check_id) = status.check_id() {
                    self.check_id = Some(check_id);
                }
                if status == Status::StreamEnd {
                    stream.finish();
                } else {
                    self.stream = Some(stream);
                }
                Ok(Progress {
                    bytes_read,
                    bytes_written,
                    status,
                })
            }
            Err(error) => {
                self.stream = Some(stream);
                Err(Failure {
                    error,
                    bytes_read,
                    bytes_written,
                })
            }
        }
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

    /// Input processed and output produced so far, as `(progress_in, progress_out)` from
    /// `lzma_get_progress()`.
    ///
    /// The multi-threaded decoder buffers data, so it can report less input than
    /// [`Self::total_in`] and more output than [`Self::total_out`]. Otherwise, and once
    /// decoding has finished, these are the totals.
    pub fn progress(&mut self) -> (u64, u64) {
        self.stream.as_mut().map_or(
            (self.total_in, self.total_out),
            crate::ffi::lzma_get_progress,
        )
    }

    /// Memory usage limit that makes decoding fail with [`crate::Error::MemLimitError`] when
    /// exceeded: the `memlimit` of the single-threaded decoders or
    /// [`Options::memlimit_stop`] of the multi-threaded one.
    pub fn memlimit(&self) -> u64 {
        self.memlimit
    }

    /// Changes the memory usage limit returned by [`Self::memlimit`]; `0` is treated as `1`.
    ///
    /// After [`crate::Error::MemLimitError`], decoding can continue once the limit is raised
    /// to at least [`Self::memusage`].
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::MemLimitError`] if the new limit is below the current memory
    /// usage (the limit is then unchanged), and [`crate::Error::ProgError`] if decoding has
    /// already finished.
    pub fn set_memlimit(&mut self, memlimit: u64) -> Result<()> {
        let Some(stream) = self.stream.as_mut() else {
            return Err(crate::Error::ProgError);
        };
        // liblzma does the same, so that 0 can't be mistaken for "no limit"; doing it here
        // keeps `self.memlimit` in sync.
        let memlimit = memlimit.max(1);
        crate::ffi::lzma_memlimit_set(memlimit, stream)?;
        self.memlimit = memlimit;
        Ok(())
    }

    /// Memory usage of the decoder in bytes.
    ///
    /// After [`crate::Error::MemLimitError`], this is the memory needed to continue decoding.
    /// Returns `0` once decoding has finished.
    pub fn memusage(&self) -> u64 {
        self.stream.as_ref().map_or(0, crate::ffi::lzma_memusage)
    }

    /// The [`Status::check_id`] of the latest [`Status::NoCheck`],
    /// [`Status::UnsupportedCheck`] or [`Status::GetCheck`], kept after decoding has
    /// finished. `None` if there was none; they are reported only with the corresponding
    /// [`options::Flags`].
    pub fn check_id(&self) -> Option<u32> {
        self.check_id
    }

    /// Flags configured for decoding.
    pub fn flags(&self) -> options::Flags {
        self.options.flags
    }

    /// Number of worker threads, if multi-threaded decoding is enabled.
    pub fn threads(&self) -> u32 {
        self.options.threads
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.finish();
        }
    }
}

// SAFETY: The decoder exclusively owns its `lzma_stream`, which liblzma allows to be used
// from any thread, one at a time. Sync is not implemented because liblzma streams don't
// support concurrent access.
unsafe impl Send for Decoder {}
