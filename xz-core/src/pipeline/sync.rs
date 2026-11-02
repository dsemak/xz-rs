//! Synchronous XZ compression and decompression pipeline.

use std::io::{Chain, Cursor, Read, Write};

use crate::config::{DecompressionOutcome, StreamSummary};
use crate::error::{Error, Result};
use crate::io::{read_retrying, FillingReader};
use crate::options::{CompressionOptions, DecompressionOptions};

use super::decode::{passthrough_sync, DecoderSession, DecompressionProbe, ReadMode, RunAction};
use super::encode::{EncodeAction, EncoderSession};

/// Compresses data from a reader into a writer using the provided options.
///
/// # Parameters
///
/// * `reader` - Input source implementing [`Read`] trait
/// * `writer` - Output destination implementing [`Write`] trait
/// * `options` - Compression configuration options [`CompressionOptions`]
///
/// # Returns
///
/// Returns a [`StreamSummary`] containing statistics about bytes read and written,
/// or an error if compression fails.
///
/// # Errors
///
/// This function will return an error if:
///
/// - The encoder cannot be built from the provided options
/// - I/O operations on reader or writer fail
/// - Invalid compression parameters are specified
/// - Threading limits are exceeded
/// - The abort check set with [`CompressionOptions::with_abort_check`] asks to stop, in which
///   case [`crate::Error::Aborted`] is returned
pub fn compress<R, W>(reader: R, writer: W, options: &CompressionOptions) -> Result<StreamSummary>
where
    R: Read,
    W: Write,
{
    prepare_compress(reader, options)?.run(writer)
}

/// Receives the progress of [`PreparedCompression::run_tracked`] or
/// [`PreparedDecompression::run_tracked`] while it runs.
///
/// [`StreamSummary`] implements this by keeping the latest position.
pub trait ProgressSink {
    /// Records that the coder has processed the input and produced the output of `position`.
    ///
    /// This is called whenever they change, also right before an error is returned, so that
    /// the latest position is the one at which processing has stopped.
    fn record(&mut self, position: StreamSummary);

    /// Called after each step of the coder after which processing continues, once the output
    /// of the step has been written, like where upstream `xz` updates its progress indicator.
    ///
    /// It isn't called after the last step, nor after a step that fails, nor when compressing
    /// after a step in which the encoder only asks for more input, as that doesn't advance
    /// it. When decompression copies the input unchanged (see
    /// [`UnknownInputPolicy::Passthrough`](crate::UnknownInputPolicy::Passthrough)), it is
    /// instead called after each chunk that has been written, including the last one.
    /// Does nothing by default.
    fn step(&mut self) {}

    /// Called once processing has failed, right after the position at which it has stopped
    /// has been recorded, with the coder, whose position can still be queried until it is
    /// dropped.
    ///
    /// Like upstream `xz`, which calls `lzma_get_progress()` each time it shows the progress
    /// of processing that has failed, this lets the progress be shown as it is then: the
    /// threads of the multi-threaded coders go on with the work they have been given after
    /// the coder has stopped, e.g. when a signal has aborted reading the input.
    ///
    /// It isn't called when decompression copies the input unchanged (see
    /// [`UnknownInputPolicy::Passthrough`](crate::UnknownInputPolicy::Passthrough)), nor
    /// when processing succeeds. Drops the coder by default.
    fn failed(&mut self, _coder: Box<dyn FailedCoder>) {}
}

impl ProgressSink for StreamSummary {
    fn record(&mut self, position: StreamSummary) {
        *self = position;
    }
}

/// The coder of [`PreparedCompression::run_tracked`] or
/// [`PreparedDecompression::run_tracked`] once processing has failed (see
/// [`ProgressSink::failed`]).
pub trait FailedCoder {
    /// Returns the input the coder has processed and the output it has produced so far,
    /// like the positions passed to [`ProgressSink::record`].
    fn position(&mut self) -> StreamSummary;
}

impl FailedCoder for EncoderSession {
    fn position(&mut self) -> StreamSummary {
        self.progress()
    }
}

impl FailedCoder for DecoderSession {
    fn position(&mut self) -> StreamSummary {
        self.progress()
    }
}

/// Compression of the data of a reader whose encoder has been created, before its output is
/// written anywhere.
///
/// Created by [`prepare_compress`].
pub struct PreparedCompression<R> {
    reader: R,
    session: EncoderSession,
}

/// Creates the encoder for compressing the data of `reader` with `options`, without reading
/// or writing anything.
///
/// Like upstream `xz` does before it opens the output file, this checks that compression
/// can start at all, so that a caller can open the output only then. [`compress`] is the
/// same as calling [`PreparedCompression::run`] on the result.
///
/// # Errors
///
/// Returns the errors of [`compress`] that occur before any data is compressed, e.g. if the
/// encoder cannot be built from `options`.
pub fn prepare_compress<R: Read>(
    reader: R,
    options: &CompressionOptions,
) -> Result<PreparedCompression<R>> {
    Ok(PreparedCompression {
        reader,
        session: EncoderSession::new(options)?,
    })
}

impl<R: Read> PreparedCompression<R> {
    /// Compresses the data of the reader into `writer`, like [`compress`].
    ///
    /// # Errors
    ///
    /// Returns the errors of [`compress`] that occur while compressing.
    pub fn run<W: Write>(self, writer: W) -> Result<StreamSummary> {
        self.run_tracked(writer, &mut StreamSummary::default())
    }

    /// Compresses the data of the reader into `writer` like [`Self::run`], keeping
    /// `progress` up to date with the number of bytes the encoder has processed and the
    /// number of bytes it has produced (those written to `writer` so far and those it holds
    /// that haven't been written yet), also when compression fails (see [`ProgressSink`]).
    ///
    /// Like upstream `xz`, the output is written to `writer` in chunks as large as the output
    /// buffer (see [`CompressionOptions::with_output_buffer_size`]), except when the encoder
    /// is flushed and at the end of the stream. Like the progress indicator of upstream `xz`,
    /// which is based on `lzma_get_progress()`, this counts the output held in the output
    /// buffer and the input and output of the threads of the multi-threaded encoder, so that
    /// it can differ from the returned summary, which counts the bytes consumed and written,
    /// until compression has finished. So if writing fails, the output that couldn't be
    /// written counts as produced. If compression fails, the encoder is handed to
    /// [`ProgressSink::failed`].
    ///
    /// # Errors
    ///
    /// Returns the errors of [`compress`] that occur while compressing.
    pub fn run_tracked<W: Write, P: ProgressSink + ?Sized>(
        mut self,
        writer: W,
        progress: &mut P,
    ) -> Result<StreamSummary> {
        let result = compress_stream(&mut self.session, &mut self.reader, writer, progress);
        if result.is_err() {
            progress.failed(Box::new(self.session));
        }
        result
    }
}

/// Drives `session` over the input of `reader` until the end of the stream, writing the
/// compressed output to `writer` and keeping `progress` up to date with the progress of
/// `session` (see [`EncoderSession::progress`] and [`ProgressSink`]).
///
/// # Errors
///
/// Returns the encoder errors and the I/O errors of `reader` and `writer`.
fn compress_stream<R, W, P>(
    session: &mut EncoderSession,
    reader: &mut R,
    mut writer: W,
    progress: &mut P,
) -> Result<StreamSummary>
where
    R: Read,
    W: Write,
    P: ProgressSink + ?Sized,
{
    loop {
        let outcome = session.run();
        progress.record(session.progress());
        let outcome = outcome?;
        if outcome.written > 0 {
            writer
                .write_all(session.output_chunk(outcome.written))
                .map_err(Error::Write)?;
            session.record_output(outcome.written);
            progress.record(session.progress());
        }
        // Asking for input doesn't advance the encoder.
        if matches!(
            outcome.action,
            EncodeAction::Continue | EncodeAction::Flushed
        ) {
            progress.step();
        }

        match outcome.action {
            EncodeAction::Continue => {}
            EncodeAction::Read => {
                let read = read_retrying(reader, session.read_buffer_mut());
                session.commit_read(read)?;
            }
            EncodeAction::Flushed => writer.flush().map_err(Error::Write)?,
            EncodeAction::Finished => {
                writer.flush().map_err(Error::Write)?;
                return Ok(session.summary());
            }
        }
    }
}

/// Decompresses data from a reader into a writer using the provided options.
///
/// # Parameters
///
/// * `reader` - Input source implementing [`Read`] trait
/// * `writer` - Output destination implementing [`Write`] trait
/// * `options` - Decompression configuration options [`DecompressionOptions`]
///
/// # Returns
///
/// Returns a [`StreamSummary`] containing statistics about bytes read and written,
/// or an error if decompression fails.
///
/// # Errors
///
/// This function will return an error if:
///
/// - The decoder cannot be built from the provided options
/// - I/O operations on reader or writer fail
/// - The compressed data is corrupted or invalid
/// - Memory limits are exceeded during decompression
/// - Threading is requested for unsupported decode modes
/// - The abort check set with [`DecompressionOptions::with_abort_check`] asks to stop, in
///   which case [`crate::Error::Aborted`] is returned
pub fn decompress<R, W>(
    reader: R,
    writer: W,
    options: &DecompressionOptions,
) -> Result<DecompressionOutcome>
where
    R: Read,
    W: Write,
{
    prepare_decompress(reader, options)?.run(writer)
}

/// Decompression of the data of a reader whose format has been detected and whose headers
/// have been decoded, before any output is written anywhere.
///
/// Created by [`prepare_decompress`].
pub struct PreparedDecompression<R> {
    options: DecompressionOptions,
    probe: DecompressionProbe,
    /// The input, including the bytes read to detect its format.
    reader: FillingReader<Chain<Cursor<Vec<u8>>, R>>,
    /// The decoder session, or `None` if the input is passed through unchanged.
    session: Option<DecoderSession>,
}

/// Starts decompressing the data of `reader` with `options` without producing any output,
/// like upstream `xz` does before it opens the output file.
///
/// This detects the format of the input, creates the decoder and decodes the headers at the
/// start of the input (see [`DecompressionOptions::with_unsupported_check_handler`] for the
/// Streams whose integrity check isn't supported), so that a caller can open the output only
/// once decompression has started successfully. [`decompress`] is the same as calling
/// [`PreparedDecompression::run`] on the result.
///
/// # Errors
///
/// Returns the errors of [`decompress`] that occur before any output is produced, e.g. if
/// the input isn't in a format accepted by the decode mode, its headers are corrupt, or its
/// first Block needs more memory than allowed.
pub fn prepare_decompress<R: Read>(
    mut reader: R,
    options: &DecompressionOptions,
) -> Result<PreparedDecompression<R>> {
    let probe = DecompressionProbe::read_sync(&mut reader, options)?;
    let mut reader = FillingReader::new(Cursor::new(probe.prefix().to_vec()).chain(reader));

    let session = if probe.is_passthrough() {
        None
    } else {
        let mut session = DecoderSession::new(options)?;
        probe.check_format()?;
        read_first_chunk(&mut session, &mut reader, options)?;
        session.decode_headers(options)?;
        Some(session)
    };

    Ok(PreparedDecompression {
        options: options.clone(),
        probe,
        reader,
        session,
    })
}

impl<R: Read> PreparedDecompression<R> {
    /// Decompresses the data of the reader into `writer`, like [`decompress`].
    ///
    /// # Errors
    ///
    /// Returns the errors of [`decompress`] that occur while decompressing.
    pub fn run<W: Write>(self, writer: W) -> Result<DecompressionOutcome> {
        self.run_tracked(writer, &mut StreamSummary::default())
    }

    /// Decompresses the data of the reader into `writer` like [`Self::run`], keeping
    /// `progress` up to date with the number of bytes the decoder has processed (including
    /// the headers decoded by [`prepare_decompress`]) and the number of bytes it has
    /// produced (those written to `writer` so far and those it holds that haven't been
    /// returned yet), also when decompression fails (see [`ProgressSink`]). If writing
    /// fails, the output that couldn't be written counts as produced too. Input passed
    /// through unchanged counts as processed once it has been written, which is a step.
    ///
    /// Like the progress indicator of upstream `xz`, which is based on
    /// `lzma_get_progress()`, this counts the input and output of the threads of the
    /// multi-threaded decoder, so that it can differ from the returned outcome, which counts
    /// the bytes consumed and written, e.g. once decoding has failed. If decoding fails, the
    /// decoder is handed to [`ProgressSink::failed`].
    ///
    /// # Errors
    ///
    /// Returns the errors of [`decompress`] that occur while decompressing.
    pub fn run_tracked<W: Write, P: ProgressSink + ?Sized>(
        mut self,
        mut writer: W,
        progress: &mut P,
    ) -> Result<DecompressionOutcome> {
        let result = match self.session.as_mut() {
            Some(session) => decompress_stream(
                session,
                &mut self.reader,
                &mut writer,
                &self.options,
                progress,
            ),
            None => passthrough_sync(&mut self.reader, &mut writer, progress),
        };
        match result {
            Ok(summary) => Ok(self.probe.build_outcome(summary)),
            Err(err) => {
                if let Some(session) = self.session {
                    progress.failed(Box::new(session));
                }
                Err(err)
            }
        }
    }
}

/// Fills the input buffer of `session` from `reader` like upstream `xz` does with its first
/// read, which it decodes the headers from.
///
/// # Errors
///
/// Returns the I/O errors of `reader` and the errors of creating the decoder.
fn read_first_chunk<R: Read>(
    session: &mut DecoderSession,
    reader: &mut FillingReader<R>,
    options: &DecompressionOptions,
) -> Result<()> {
    let buffer = session.read_buffer_mut(options, ReadMode::Replace)?;
    let filled = reader.fill(buffer).map_err(Error::Read)?;
    session.commit_read(options, ReadMode::Replace, filled)
}

/// Drives `session` over the input of `reader` until the end of the decoded data, writing
/// the decoded output to `writer` and keeping `progress` up to date with the progress of
/// `session` (see [`DecoderSession::progress`] and [`ProgressSink`]).
///
/// Like upstream `xz`, each read fills the input buffer of `session` unless the input ends
/// first, and the output is written in chunks that fill the output buffer of `session`,
/// except for the last one and the one before an error (see [`DecoderSession::run`]).
///
/// # Errors
///
/// Returns the decoder errors and the I/O errors of `reader` and `writer`.
pub(super) fn decompress_stream<R, W, P>(
    session: &mut DecoderSession,
    reader: &mut FillingReader<R>,
    mut writer: W,
    options: &DecompressionOptions,
    progress: &mut P,
) -> Result<StreamSummary>
where
    R: Read,
    W: Write,
    P: ProgressSink + ?Sized,
{
    loop {
        let outcome = session.run(options);
        progress.record(session.progress());
        let outcome = outcome?;
        if outcome.written > 0 {
            writer
                .write_all(session.output_chunk(outcome.written))
                .map_err(Error::Write)?;
            session.record_output(outcome.written);
            progress.record(session.progress());
        }
        if outcome.action != RunAction::Finished {
            progress.step();
        }

        match outcome.action {
            RunAction::Continue => {}
            RunAction::Finished => {
                writer.flush().map_err(Error::Write)?;
                return Ok(session.summary());
            }
            RunAction::Read(mode) => {
                let read = {
                    let buffer = session.read_buffer_mut(options, mode)?;
                    reader.fill(buffer).map_err(Error::Read)?
                };
                session.commit_read(options, mode, read)?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Cursor};
    use std::num::{NonZeroU64, NonZeroUsize};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use crate::config::{DecodeMode, DecompressionStatus, EncodeFormat, UnknownInputPolicy};
    use crate::error::{BackendError, Error};
    use crate::io::tests::InterruptingReader;
    use crate::options::{
        lzma1::Lzma1Options, BlockListEntry, Compression, CompressionOptions, DecompressionOptions,
        Flags, IntegrityCheck,
    };
    use crate::pipeline::tests::{
        pseudo_random_text, recording_unsupported_checks, FailingReader, FailingWriter, SlowReader,
        BAD_CRC32_CHECK_XZ, CRC32_CHECK_XZ, EMPTY_SAMPLE, HELLO_WORLD, LARGE_SAMPLE, SAMPLE,
        TIMEOUT_BLOCK_SIZE, TIMEOUT_SAMPLE_SIZE, UNSUPPORTED_CHECK_XZ,
    };
    use crate::pipeline::FlushTimeout;
    use crate::threading::Threading;

    use super::*;

    /// Test basic round-trip compression and decompression functionality.
    #[test]
    fn sync_round_trip_works() {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();
        assert!(compression_summary.bytes_written > 0);
        assert_eq!(
            usize::try_from(compression_summary.bytes_read).unwrap(),
            SAMPLE.len()
        );

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let decompression_summary =
            decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
        assert_eq!(
            usize::try_from(decompression_summary.bytes_written).unwrap(),
            SAMPLE.len()
        );
        assert!(decompressed == SAMPLE);
    }

    /// Test compression and decompression of empty input.
    #[test]
    fn sync_empty_input() {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress(EMPTY_SAMPLE, &mut compressed, &options).unwrap();
        assert!(compression_summary.bytes_written > 0); // XZ header is always present

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let decompression_summary =
            decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
        assert_eq!(decompression_summary.bytes_written, 0);
        assert!(decompressed == EMPTY_SAMPLE);
    }

    /// Test compression and decompression of large input data.
    #[test]
    fn sync_large_input() {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress(LARGE_SAMPLE, &mut compressed, &options).unwrap();
        assert!(compression_summary.bytes_written > 0);
        assert!(compression_summary.bytes_read == LARGE_SAMPLE.len() as u64);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let decompression_summary =
            decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
        assert_eq!(
            usize::try_from(decompression_summary.bytes_written).unwrap(),
            LARGE_SAMPLE.len()
        );
        assert!(decompressed == LARGE_SAMPLE);
    }

    /// Test compression with different compression levels.
    #[test]
    fn sync_compression_levels() {
        let levels = [
            Compression::Level0,
            Compression::Level1,
            Compression::Level6,
            Compression::Level9,
        ];

        for level in levels {
            let options = CompressionOptions::default().with_level(level);
            let mut compressed = Vec::new();
            let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();
            assert!(compression_summary.bytes_written > 0);

            let mut decompressed = Vec::new();
            let options = DecompressionOptions::default();
            let _ = decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
            assert!(decompressed == SAMPLE);
        }
    }

    /// Test different integrity checks
    #[test]
    fn sync_integrity_checks() {
        let checks = [
            IntegrityCheck::None,
            IntegrityCheck::Crc32,
            IntegrityCheck::Crc64,
        ];

        for check in checks {
            let options = CompressionOptions::default().with_check(check);
            let mut compressed = Vec::new();
            let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();
            assert!(compression_summary.bytes_written > 0);

            let mut decompressed = Vec::new();
            let options = DecompressionOptions::default();
            let _ = decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
            assert!(decompressed == SAMPLE);
        }
    }

    /// Test different buffer sizes
    #[test]
    fn sync_buffer_sizes() {
        let buffer_sizes = [
            NonZeroUsize::new(1024).unwrap(),  // Small buffers
            NonZeroUsize::new(8192).unwrap(),  // Medium buffers
            NonZeroUsize::new(65536).unwrap(), // Large buffers
        ];

        for size in buffer_sizes {
            let options = CompressionOptions::default()
                .with_input_buffer_size(size)
                .with_output_buffer_size(size);
            let mut compressed = Vec::new();
            let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();
            assert!(compression_summary.bytes_written > 0);

            let decompression_options = DecompressionOptions::default()
                .with_input_buffer_size(size)
                .with_output_buffer_size(size);
            let mut decompressed = Vec::new();
            let _ = decompress(
                compressed.as_slice(),
                &mut decompressed,
                &decompression_options,
            )
            .unwrap();
            assert!(decompressed == SAMPLE);
        }
    }

    /// Test threading configurations
    #[test]
    fn sync_threading_options() {
        // Only test single-threaded mode to avoid threading issues
        let thread_configs = [Threading::Auto, Threading::Exact(1)];

        for threads in thread_configs {
            let options = CompressionOptions::default().with_threads(threads);
            let mut compressed = Vec::new();
            let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();
            assert!(compression_summary.bytes_written > 0);

            // For decompression, only use single-threaded mode to avoid threading issues
            let decompression_options =
                DecompressionOptions::default().with_threads(Threading::Exact(1));
            let mut decompressed = Vec::new();
            let _ = decompress(
                compressed.as_slice(),
                &mut decompressed,
                &decompression_options,
            )
            .unwrap();
            assert!(decompressed == SAMPLE);
        }
    }

    /// Test memory limits for decompression
    #[test]
    fn sync_memory_limits() {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();
        assert!(compression_summary.bytes_written > 0);

        // Test with generous memory limit
        let options = DecompressionOptions::default()
            .with_memlimit(NonZeroU64::new(128 * 1024 * 1024).unwrap());
        let mut decompressed = Vec::new();
        let _ = decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
        assert!(decompressed == SAMPLE);
    }

    /// Test decode modes
    #[test]
    fn sync_decode_modes() {
        let modes = [DecodeMode::Auto, DecodeMode::Xz];

        for mode in modes {
            let mut compressed = Vec::new();
            let options = CompressionOptions::default();
            let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();
            assert!(compression_summary.bytes_written > 0);

            let options = DecompressionOptions::default().with_mode(mode);
            let mut decompressed = Vec::new();
            let _ = decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
            assert!(decompressed == SAMPLE);
        }
    }

    /// Test with timeout configuration
    #[test]
    fn sync_with_timeout() {
        let timeout = Duration::from_millis(1000);
        let options = CompressionOptions::default().with_timeout(Some(timeout));
        let mut compressed = Vec::new();
        let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();
        assert!(compression_summary.bytes_written > 0);

        let decompression_options = DecompressionOptions::default().with_timeout(Some(timeout));
        let mut decompressed = Vec::new();
        let _ = decompress(
            compressed.as_slice(),
            &mut decompressed,
            &decompression_options,
        )
        .unwrap();
        assert!(decompressed == SAMPLE);
    }

    /// Test that the multithreaded encoder keeps all input when its timeout expires.
    #[test]
    fn sync_mt_compress_with_short_timeout_round_trips() {
        let data = pseudo_random_text(TIMEOUT_SAMPLE_SIZE);
        let options = CompressionOptions::default()
            .with_level(Compression::Level1)
            .with_threads(Threading::Exact(4))
            .with_block_size(NonZeroU64::new(TIMEOUT_BLOCK_SIZE))
            .with_timeout(Some(Duration::from_millis(1)));
        let mut compressed = Vec::new();
        let summary = compress(data.as_slice(), &mut compressed, &options).unwrap();
        assert_eq!(summary.bytes_read, data.len() as u64);
        assert_eq!(summary.bytes_written, compressed.len() as u64);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default().with_threads(Threading::Exact(1));
        let summary = decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
        assert_eq!(summary.bytes_written, data.len() as u64);
        assert!(decompressed == data);
    }

    /// Test that the multithreaded encoder keeps all input when its timeout expires between
    /// short reads into a small input buffer.
    #[test]
    fn sync_mt_compress_short_reads_with_short_timeout_round_trips() {
        let data = pseudo_random_text(TIMEOUT_SAMPLE_SIZE);
        let options = CompressionOptions::default()
            .with_level(Compression::Level1)
            .with_threads(Threading::Exact(4))
            .with_block_size(NonZeroU64::new(TIMEOUT_BLOCK_SIZE))
            .with_input_buffer_size(NonZeroUsize::new(4096).unwrap())
            .with_timeout(Some(Duration::from_millis(1)));
        let mut compressed = Vec::new();
        let reader = SlowReader::new(&data, 1000);
        let summary = compress(reader, &mut compressed, &options).unwrap();
        assert_eq!(summary.bytes_read, data.len() as u64);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default().with_threads(Threading::Exact(1));
        let _ = decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
        assert!(decompressed == data);
    }

    /// Test that the abort check stops compression before the encoder is advanced.
    #[test]
    fn sync_abort_check_stops_compression() {
        let options = CompressionOptions::default().with_abort_check(|| true);
        let mut compressed = Vec::new();
        let err = compress(SAMPLE, &mut compressed, &options).unwrap_err();
        assert!(matches!(err, Error::Aborted), "{err:?}");
        assert!(compressed.is_empty());
    }

    /// Test that the abort check stops the multithreaded encoder with the next timeout while
    /// it waits for a worker thread to compress a block, instead of once the block is done.
    #[test]
    fn sync_abort_check_stops_mt_encoder_waiting_for_block() {
        /// Reader that records when it has reached the end of the input.
        struct EofReader<'a> {
            data: &'a [u8],
            eof: Arc<AtomicBool>,
        }

        impl io::Read for EofReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let read = self.data.read(buf)?;
                if read == 0 {
                    self.eof.store(true, Ordering::Relaxed);
                }
                Ok(read)
            }
        }

        let data = pseudo_random_text(TIMEOUT_SAMPLE_SIZE);
        let eof = Arc::new(AtomicBool::new(false));
        let checks_after_eof = AtomicUsize::new(0);
        let check_eof = Arc::clone(&eof);
        // All of the input fits in one block. Stop once the encoder has been advanced once
        // after the end of the input, which waits for the worker thread of the multi-threaded
        // encoder, forced with one thread.
        let options = CompressionOptions::default()
            .with_threads(Threading::Exact(1))
            .with_force_mt(true)
            .with_block_size(NonZeroU64::new(2 * TIMEOUT_SAMPLE_SIZE as u64))
            .with_timeout(Some(Duration::from_millis(10)))
            .with_abort_check(move || {
                check_eof.load(Ordering::Relaxed)
                    && checks_after_eof.fetch_add(1, Ordering::Relaxed) > 0
            });
        let reader = EofReader { data: &data, eof };
        let mut compressed = Vec::new();
        let err = compress(reader, &mut compressed, &options).unwrap_err();
        assert!(matches!(err, Error::Aborted), "{err:?}");
        // Only the Stream Header has been written, not the compressed block.
        assert!(
            compressed.len() < 1024,
            "{} bytes written",
            compressed.len()
        );
    }

    /// Test that a timeout alone doesn't select the multithreaded encoder, whose output
    /// differs from that of the single-threaded one.
    #[test]
    fn sync_timeout_keeps_single_threaded_encoder() {
        let options = CompressionOptions::default().with_threads(Threading::Exact(1));
        let mut expected = Vec::new();
        let _ = compress(SAMPLE, &mut expected, &options).unwrap();

        let options = options.with_timeout(Some(Duration::from_millis(300)));
        let mut compressed = Vec::new();
        let _ = compress(SAMPLE, &mut compressed, &options).unwrap();
        assert_eq!(compressed, expected);
    }

    /// Test that the abort check stops decompression before the decoder is advanced.
    #[test]
    fn sync_abort_check_stops_decompression() {
        let mut compressed = Vec::new();
        let _ = compress(SAMPLE, &mut compressed, &CompressionOptions::default()).unwrap();

        let options = DecompressionOptions::default().with_abort_check(|| true);
        let mut decompressed = Vec::new();
        let err = decompress(compressed.as_slice(), &mut decompressed, &options).unwrap_err();
        assert!(matches!(err, Error::Aborted), "{err:?}");
        assert!(decompressed.is_empty());
    }

    /// Test that the abort check stops the multithreaded decoder while it waits for its worker
    /// thread to decode a block, when a call without progress is retried, instead of once
    /// the decoder has produced output.
    #[test]
    fn sync_abort_check_stops_mt_decoder_waiting_for_block() {
        // The block compresses to less than the input buffer and than the chunks that the
        // worker thread decodes at once, so all of it is passed to the worker thread right
        // away, and the decoder has no output until the worker has decoded all of it. Only the
        // multithreaded encoder stores the sizes in the Block Header, without which the
        // decoder would decode the block itself instead of in a worker thread. The test
        // assumes that decoding the block takes far longer than the 1 ms timeout.
        let data = vec![0; 64 * 1024 * 1024];
        let options = CompressionOptions::default()
            .with_level(Compression::Level1)
            .with_threads(Threading::Exact(1))
            .with_force_mt(true)
            .with_block_size(NonZeroU64::new(data.len() as u64));
        let mut compressed = Vec::new();
        let _ = compress(data.as_slice(), &mut compressed, &options).unwrap();

        // Stop once the decoder has been advanced once.
        let checks = AtomicUsize::new(0);
        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Xz)
            .with_threads(Threading::Exact(1))
            .with_timeout(Some(Duration::from_millis(1)))
            .with_abort_check(move || checks.fetch_add(1, Ordering::Relaxed) > 0);
        let mut decompressed = Vec::new();
        let err = decompress(compressed.as_slice(), &mut decompressed, &options).unwrap_err();
        assert!(matches!(err, Error::Aborted), "{err:?}");
        assert!(
            decompressed.is_empty(),
            "{} bytes written",
            decompressed.len()
        );
    }

    /// Test that the multithreaded decoder isn't starved of input when its timeout expires.
    #[test]
    fn sync_mt_decompress_with_short_timeout_round_trips() {
        let data = pseudo_random_text(TIMEOUT_SAMPLE_SIZE);
        let options = CompressionOptions::default()
            .with_level(Compression::Level1)
            .with_threads(Threading::Exact(4))
            .with_block_size(NonZeroU64::new(TIMEOUT_BLOCK_SIZE));
        let mut compressed = Vec::new();
        let _ = compress(data.as_slice(), &mut compressed, &options).unwrap();

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Xz)
            .with_threads(Threading::Exact(4))
            .with_timeout(Some(Duration::from_millis(1)));
        let summary = decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
        assert_eq!(summary.bytes_read, compressed.len() as u64);
        assert_eq!(summary.bytes_written, data.len() as u64);
        assert!(decompressed == data);
    }

    /// Returns the uncompressed sizes of the Blocks of the `.xz` data `compressed`.
    fn uncompressed_block_sizes(compressed: &[u8]) -> Vec<u64> {
        crate::file_info::extract_file_info(&mut Cursor::new(compressed), None)
            .unwrap()
            .blocks()
            .iter()
            .map(|block| block.uncompressed_size)
            .collect()
    }

    /// Returns the Filter IDs of the Blocks of the `.xz` data `compressed`.
    fn block_filter_ids(compressed: &[u8]) -> Vec<Vec<u64>> {
        crate::file_info::extract_file_info(&mut Cursor::new(compressed), None)
            .unwrap()
            .blocks()
            .iter()
            .map(|block| {
                let offset = usize::try_from(block.compressed_file_offset).unwrap();
                lzma_safe::stream::BlockHeader::decode(
                    &compressed[offset..],
                    block.check_id,
                    block.unpadded_size,
                )
                .unwrap()
                .filter_ids
            })
            .collect()
    }

    /// Test that each Block of the Block list is compressed with its filter chain by the
    /// single-threaded and the multi-threaded encoder, like `xz --filters1=... --block-list`.
    #[test]
    fn sync_block_list_changes_filter_chains() {
        const DELTA: u64 = 0x03;
        const X86: u64 = 0x04;
        const LZMA2: u64 = 0x21;

        let data = pseudo_random_text(10_000);
        let chain = |filters: &str| {
            lzma_safe::encoder::options::parse_filter_chain(filters, false).unwrap()
        };
        let entry = |chain, size| BlockListEntry {
            chain,
            size: NonZeroU64::new(size).unwrap(),
        };
        for threads in [1, 2] {
            let options = CompressionOptions::default()
                .with_threads(Threading::Exact(threads))
                .with_force_mt(threads > 1)
                .with_filters(chain("1"))
                .with_block_filters(1, chain("delta:dist=2 lzma2:preset=1"))
                .with_block_filters(2, chain("x86 lzma2:preset=0"))
                .with_block_list(vec![
                    entry(1, 1000),
                    entry(1, 1000),
                    entry(0, 1000),
                    entry(2, 2000),
                ]);
            let mut compressed = Vec::new();
            compress(data.as_slice(), &mut compressed, &options).unwrap();

            assert_eq!(
                uncompressed_block_sizes(&compressed),
                [1000, 1000, 1000, 2000, 2000, 2000, 1000],
                "{threads} threads"
            );
            let delta = vec![DELTA, LZMA2];
            let x86 = vec![X86, LZMA2];
            assert_eq!(
                block_filter_ids(&compressed),
                [
                    delta.clone(),
                    delta,
                    vec![LZMA2],
                    x86.clone(),
                    x86.clone(),
                    x86.clone(),
                    x86,
                ],
                "{threads} threads"
            );

            let mut decompressed = Vec::new();
            let options = DecompressionOptions::default();
            decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
            assert!(decompressed == data);
        }
    }

    /// Test that the output that the encoder has produced before failing is written before
    /// the error is returned, like upstream `xz -T2 --arm=start=2 --lzma2` writes the Stream
    /// Header.
    #[test]
    fn sync_encoder_error_writes_output_before_it() {
        let filters =
            lzma_safe::encoder::options::parse_filter_chain("arm:start=2 lzma2:preset=0", false)
                .unwrap();
        let options = CompressionOptions::default()
            .with_threads(Threading::Exact(2))
            .with_force_mt(true)
            .with_block_size(NonZeroU64::new(1 << 20))
            .with_filters(filters);
        let mut compressed = Vec::new();
        let err = compress(b"data".as_slice(), &mut compressed, &options).unwrap_err();

        assert!(
            matches!(err, Error::Backend(BackendError::OptionsError)),
            "{err:?}"
        );
        assert_eq!(compressed.len(), crate::XZ_STREAM_HEADER_SIZE);
        assert!(compressed.starts_with(&crate::XZ_STREAM_HEADER_MAGIC));
    }

    /// Test that failing to change to the filter chain of the next Block is reported with
    /// the number of the chain, without writing the output collected since the output buffer
    /// was last written, like upstream `xz` exits right away then.
    #[test]
    fn sync_failed_filter_chain_change_is_reported_with_chain() {
        let chain = |filters: &str| {
            lzma_safe::encoder::options::parse_filter_chain(filters, false).unwrap()
        };
        let options = CompressionOptions::default()
            .with_threads(Threading::Exact(1))
            .with_filters(chain("1"))
            .with_block_filters(1, chain("arm:start=2 lzma2:preset=0"))
            .with_block_list(vec![
                BlockListEntry {
                    chain: 0,
                    size: NonZeroU64::new(1000).unwrap(),
                },
                BlockListEntry {
                    chain: 1,
                    size: NonZeroU64::new(1000).unwrap(),
                },
            ]);
        let mut compressed = Vec::new();
        let err = compress(
            pseudo_random_text(10_000).as_slice(),
            &mut compressed,
            &options,
        )
        .unwrap_err();

        assert!(
            matches!(
                err,
                Error::FilterChainChange {
                    chain: 1,
                    source: BackendError::OptionsError
                }
            ),
            "{err:?}"
        );
        assert!(compressed.is_empty());
    }

    /// Test that Blocks end where the Block size and list say, also when the input is read
    /// in small chunks that don't line up with them.
    #[test]
    fn sync_block_size_and_list_set_block_boundaries() {
        let data = pseudo_random_text(10_000);
        let list = |sizes: &[u64]| -> Vec<BlockListEntry> {
            sizes
                .iter()
                .map(|&size| BlockListEntry {
                    chain: 0,
                    size: NonZeroU64::new(size).unwrap(),
                })
                .collect()
        };
        for (threads, block_size, block_list, expected) in [
            (1, Some(3000), list(&[]), &[3000, 3000, 3000, 1000][..]),
            (
                1,
                None,
                list(&[1000, 2500]),
                &[1000, 2500, 2500, 2500, 1500],
            ),
            (
                1,
                Some(2000),
                list(&[1000, 4500]),
                &[1000, 2000, 2000, 500, 2000, 2000, 500],
            ),
            (
                2,
                None,
                list(&[1000, 2500]),
                &[1000, 2500, 2500, 2500, 1500],
            ),
            (
                2,
                Some(2000),
                list(&[5000]),
                &[2000, 2000, 1000, 2000, 2000, 1000],
            ),
        ] {
            let options = CompressionOptions::default()
                .with_level(Compression::Level1)
                .with_threads(Threading::Exact(threads))
                .with_block_size(block_size.and_then(NonZeroU64::new))
                .with_block_list(block_list);
            for chunk in [data.len(), 777] {
                let mut compressed = Vec::new();
                let reader = SlowReader::new(&data, chunk);
                let summary = compress(reader, &mut compressed, &options).unwrap();
                assert_eq!(summary.bytes_read, data.len() as u64);
                assert_eq!(
                    uncompressed_block_sizes(&compressed),
                    expected,
                    "{threads} threads, {chunk}-byte reads"
                );

                let mut decompressed = Vec::new();
                let options = DecompressionOptions::default();
                decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
                assert!(decompressed == data);
            }
        }
    }

    /// A reader of chunks of data, where `None` is a read that fails with `timeout_error`.
    struct TimingOutReader<'a> {
        chunks: std::collections::VecDeque<Option<&'a [u8]>>,
        timeout_error: fn() -> io::Error,
    }

    impl Read for TimingOutReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.chunks.pop_front() {
                Some(Some(chunk)) => {
                    buf[..chunk.len()].copy_from_slice(chunk);
                    Ok(chunk.len())
                }
                Some(None) => Err((self.timeout_error)()),
                None => Ok(0),
            }
        }
    }

    /// A writer that records how much had been written whenever it was flushed.
    #[derive(Default)]
    struct FlushRecorder {
        data: Vec<u8>,
        flushes: Vec<usize>,
    }

    impl Write for FlushRecorder {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.data.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes.push(self.data.len());
            Ok(())
        }
    }

    /// Test that a read that times out flushes the encoder and the writer when enabled, so
    /// that the input read before can be decompressed from the output written so far, even
    /// if the multi-threaded encoder was asked for.
    #[test]
    fn sync_read_timeout_flushes_encoder() {
        let first = &SAMPLE[..20];
        let second = &SAMPLE[20..];
        for threads in [1, 2] {
            let options = CompressionOptions::default()
                .with_level(Compression::Level1)
                .with_threads(Threading::Exact(threads))
                .with_flush_on_timeout(true);
            let reader = TimingOutReader {
                chunks: [Some(first), None, Some(second)].into(),
                timeout_error: FlushTimeout::error,
            };
            let mut writer = FlushRecorder::default();
            let summary = compress(reader, &mut writer, &options).unwrap();
            assert_eq!(summary.bytes_read, SAMPLE.len() as u64);

            // The output is flushed once after the timeout and once at the end.
            assert_eq!(writer.flushes.len(), 2, "{threads} threads");
            let flushed = &writer.data[..writer.flushes[0]];
            let mut decoder = lzma_safe::Stream::default()
                .decoder(u64::MAX, Flags::empty())
                .unwrap();
            let mut decoded = vec![0; SAMPLE.len()];
            let (read, written) = decoder
                .process(flushed, &mut decoded, lzma_safe::Action::Run)
                .unwrap();
            assert_eq!(read, flushed.len());
            assert_eq!(&decoded[..written], first, "{threads} threads");

            let mut decompressed = Vec::new();
            let options = DecompressionOptions::default();
            decompress(writer.data.as_slice(), &mut decompressed, &options).unwrap();
            assert_eq!(decompressed, SAMPLE);
        }
    }

    /// Test that a read that times out fails compression unless flushing is enabled, and
    /// that a read error of kind [`io::ErrorKind::TimedOut`] other than [`FlushTimeout`],
    /// such as one of the operating system, always does.
    #[test]
    fn sync_read_timeout_fails_without_flushing() {
        let os_timeout = || io::Error::from(io::ErrorKind::TimedOut);
        for (flush_on_timeout, timeout_error) in [
            (false, FlushTimeout::error as fn() -> io::Error),
            (true, os_timeout),
        ] {
            let reader = TimingOutReader {
                chunks: [Some(SAMPLE), None].into(),
                timeout_error,
            };
            let options = CompressionOptions::default().with_flush_on_timeout(flush_on_timeout);
            let err = compress(reader, Vec::new(), &options).unwrap_err();
            assert!(
                matches!(&err, Error::Read(err) if err.kind() == io::ErrorKind::TimedOut),
                "{err:?}"
            );
        }
    }

    /// Test with block size configuration
    #[test]
    fn sync_with_block_size() {
        let block_size = NonZeroU64::new(64 * 1024).unwrap();
        let options = CompressionOptions::default().with_block_size(Some(block_size));
        let mut compressed = Vec::new();
        let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();
        assert!(compression_summary.bytes_written > 0);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let _ = decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
        assert!(decompressed == SAMPLE);
    }

    /// Test streaming with small chunks
    #[test]
    fn sync_streaming_small_chunks() {
        // Read 4 bytes at a time
        let reader = SlowReader::new(SAMPLE, 4);
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress(reader, &mut compressed, &options).unwrap();
        assert!(compression_summary.bytes_written > 0);

        let reader = SlowReader::new(&compressed, 8); // Read 8 bytes at a time
        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let _ = decompress(reader, &mut decompressed, &options).unwrap();
        assert!(decompressed == SAMPLE);
    }

    /// Writer that records the length of each write.
    #[derive(Default)]
    struct WriteRecorder(Vec<usize>);

    impl Write for WriteRecorder {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.push(buf.len());
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Test that, like upstream, the output is written in chunks that fill the output buffer
    /// except for the last one, however the reads of the input are split, also across
    /// concatenated Streams.
    #[test]
    fn sync_decompression_writes_full_output_buffers() {
        const BUFFER_SIZE: usize = 4096;

        let text = pseudo_random_text(50_000);
        for (mode, format) in MODES {
            let lzma1 = (format == EncodeFormat::Raw)
                .then(|| Lzma1Options::from_preset(Compression::Level6).unwrap());
            let options = CompressionOptions::default()
                .with_format(format)
                .with_lzma1_options(lzma1);
            let mut compressed = Vec::new();
            compress(text.as_slice(), &mut compressed, &options).unwrap();
            let mut expected = text.clone();
            if format == EncodeFormat::Xz {
                compressed.extend_from_within(..);
                expected.extend_from_within(..);
            }

            let size = NonZeroUsize::new(BUFFER_SIZE).unwrap();
            let options = sample_decompression_options(mode)
                .with_input_buffer_size(size)
                .with_output_buffer_size(size);
            let mut writes = WriteRecorder::default();
            decompress(SlowReader::new(&compressed, 7), &mut writes, &options).unwrap();

            let (last, full) = writes.0.split_last().unwrap();
            assert!(full.iter().all(|&len| len == BUFFER_SIZE), "{mode:?}");
            assert!(*last > 0 && *last <= BUFFER_SIZE, "{mode:?}");
            assert_eq!(writes.0.iter().sum::<usize>(), expected.len(), "{mode:?}");
        }
    }

    /// Test that, like upstream, input passed through unchanged is written in chunks that
    /// fill the I/O buffer except for the last one, starting with the bytes read to detect
    /// its format, however the reads of the input are split.
    #[test]
    fn sync_passthrough_writes_full_io_buffers() {
        let input = pseudo_random_text(20_000);
        let options = DecompressionOptions::default()
            .with_unknown_input_policy(UnknownInputPolicy::Passthrough);
        let mut writes = WriteRecorder::default();

        decompress(SlowReader::new(&input, 7), &mut writes, &options).unwrap();

        assert_eq!(writes.0, [8192, 8192, 20_000 - 2 * 8192]);
    }

    /// Test summary statistics accuracy
    #[test]
    fn sync_summary_statistics() {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();

        assert_eq!(compression_summary.bytes_read, SAMPLE.len() as u64);
        assert_eq!(compression_summary.bytes_written, compressed.len() as u64);
        assert!(compression_summary.bytes_written > 0);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let decompression_summary =
            decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();

        assert_eq!(decompression_summary.bytes_read, compressed.len() as u64);
        assert_eq!(decompression_summary.bytes_written, SAMPLE.len() as u64);
    }

    /// Test with very small buffers to stress internal buffering
    #[test]
    fn sync_tiny_buffers() {
        let tiny_size = NonZeroUsize::new(16).unwrap();
        let options = CompressionOptions::default()
            .with_input_buffer_size(tiny_size)
            .with_output_buffer_size(tiny_size);

        let mut compressed = Vec::new();
        let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();
        assert!(compression_summary.bytes_written > 0);

        let decompression_options = DecompressionOptions::default()
            .with_input_buffer_size(tiny_size)
            .with_output_buffer_size(tiny_size);
        let mut decompressed = Vec::new();
        let _ = decompress(
            compressed.as_slice(),
            &mut decompressed,
            &decompression_options,
        )
        .unwrap();
        assert!(decompressed == SAMPLE);
    }

    /// Test multiple consecutive operations
    #[test]
    fn sync_multiple_operations() {
        for _ in 0..5 {
            let mut compressed = Vec::new();
            let options = CompressionOptions::default();
            let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();
            assert!(compression_summary.bytes_written > 0);

            let mut decompressed = Vec::new();
            let options = DecompressionOptions::default();
            let _ = decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
            assert!(decompressed == SAMPLE);
        }
    }

    /// Test that a thread count larger than the number of processors is used, not rejected.
    #[test]
    fn sync_large_thread_count_is_used() {
        // Like upstream, an explicit thread count isn't limited by the number of processors;
        // the encoder starts worker threads only for the Blocks that it compresses.
        let options = CompressionOptions::default().with_threads(Threading::Exact(1000));
        let mut compressed = Vec::new();
        let compression_summary = compress(SAMPLE, &mut compressed, &options).unwrap();
        assert!(compression_summary.bytes_written > 0);

        // The produced stream must still be decodable.
        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let _ = decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
        assert!(decompressed == SAMPLE);
    }

    /// Test error handling - corrupted data
    #[test]
    fn sync_error_corrupted_data() {
        // Create some invalid compressed data
        let corrupted_data = b"This is not valid XZ data";
        let mut decompressed = Vec::new();

        let options = DecompressionOptions::default();
        let result = decompress(corrupted_data.as_slice(), &mut decompressed, &options);

        // Should fail with a backend error
        assert!(result.is_err());
        matches!(result.unwrap_err(), crate::error::Error::Backend(_));
    }

    /// Test that an empty compressed input is rejected as not being in a known format.
    #[test]
    fn sync_error_empty_compressed_input() {
        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let result = decompress([].as_slice(), &mut decompressed, &options);

        assert!(matches!(
            result,
            Err(crate::error::Error::Backend(BackendError::FormatError))
        ));
    }

    /// Test error handling - memory limit exceeded
    #[test]
    fn sync_error_memory_limit() {
        // Compress some data first
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let _ = compress(LARGE_SAMPLE, &mut compressed, &options).unwrap();

        // Try to decompress with a very restrictive memory limit
        let options = DecompressionOptions::default().with_memlimit(NonZeroU64::new(1024).unwrap());
        let mut decompressed = Vec::new();

        let result = decompress(compressed.as_slice(), &mut decompressed, &options);

        // Should fail due to memory limit
        assert!(
            matches!(
                result,
                Err(crate::error::Error::MemlimitExceeded { limit: 1024, .. })
            ),
            "{result:?}"
        );
    }

    /// Test error handling - threading with unsupported mode
    #[test]
    fn sync_error_threading_unsupported_mode() {
        // Compress some data first
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let _ = compress(SAMPLE, &mut compressed, &options).unwrap();

        // Try to use threading with LZMA mode (which doesn't support it)
        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Lzma)
            .with_threads(Threading::Exact(2));
        let mut decompressed = Vec::new();

        let result = decompress(compressed.as_slice(), &mut decompressed, &options);

        // Should fail with ThreadingUnsupported error
        assert!(result.is_err());
        if let Err(crate::error::Error::ThreadingUnsupported { requested, mode }) = result {
            assert_eq!(requested, 2);
            assert_eq!(mode, DecodeMode::Lzma);
        } else {
            panic!("Expected ThreadingUnsupported error, got: {result:?}");
        }
    }

    /// Test error handling - I/O errors during reading
    #[test]
    fn sync_error_io_failure() {
        // Fail after 10 bytes
        let failing_reader = FailingReader::new(10);
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();

        let result = compress(failing_reader, &mut compressed, &options);

        assert!(matches!(result, Err(Error::Read(_))), "{result:?}");
    }

    /// Test error handling - I/O errors during writing
    #[test]
    fn sync_error_write_failure() {
        // Fail after 5 bytes
        let failing_writer = FailingWriter::new(5);
        let options = CompressionOptions::default();
        let result = compress(SAMPLE, failing_writer, &options);

        assert!(matches!(result, Err(Error::Write(_))), "{result:?}");
    }

    /// Test error handling - very small buffer sizes
    #[test]
    fn sync_error_small_buffer_sizes() {
        let small_size = NonZeroUsize::new(64).unwrap();
        let options = CompressionOptions::default()
            .with_input_buffer_size(small_size)
            .with_output_buffer_size(small_size);

        let mut compressed = Vec::new();
        let result = compress(SAMPLE, &mut compressed, &options);

        // Should work fine with small buffer sizes
        assert!(result.is_ok());
    }

    /// Test with cursor-based I/O
    #[test]
    fn sync_cursor_io() {
        let mut input_cursor = Cursor::new(SAMPLE);
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress(&mut input_cursor, &mut compressed, &options).unwrap();
        assert!(compression_summary.bytes_written > 0);

        let mut compressed_cursor = Cursor::new(compressed);
        let options = DecompressionOptions::default();
        let mut decompressed = Vec::new();
        let _ = decompress(&mut compressed_cursor, &mut decompressed, &options).unwrap();
        assert!(decompressed == SAMPLE);
    }

    /// Test that decoding succeeds when the decoder must grow pending input.
    #[test]
    fn sync_decompress_grows_pending_input_buffer() {
        let mut compressed = Vec::new();
        let compression_options = CompressionOptions::default();
        let _ = compress(SAMPLE, &mut compressed, &compression_options).unwrap();

        let tiny_size = NonZeroUsize::new(1).unwrap();
        let decompression_options = DecompressionOptions::default()
            .with_input_buffer_size(tiny_size)
            .with_output_buffer_size(NonZeroUsize::new(64).unwrap());
        let reader = SlowReader::new(&compressed, 1);
        let mut decompressed = Vec::new();

        let summary = decompress(reader, &mut decompressed, &decompression_options).unwrap();

        assert_eq!(summary.bytes_written, SAMPLE.len() as u64);
        assert_eq!(decompressed, SAMPLE);
    }

    /// Test that EOF with pending bytes remains a backend decoding error.
    #[test]
    fn sync_truncated_stream_with_pending_bytes_returns_data_error() {
        let mut compressed = Vec::new();
        let compression_options = CompressionOptions::default();
        let _ = compress(SAMPLE, &mut compressed, &compression_options).unwrap();
        compressed.pop();

        let tiny_size = NonZeroUsize::new(1).unwrap();
        let decompression_options = DecompressionOptions::default()
            .with_input_buffer_size(tiny_size)
            .with_output_buffer_size(NonZeroUsize::new(64).unwrap());
        let reader = SlowReader::new(&compressed, 1);
        let mut decompressed = Vec::new();

        let result = decompress(reader, &mut decompressed, &decompression_options);

        assert!(matches!(result, Err(crate::error::Error::Backend(_))));
    }

    /// Test that auto mode can passthrough unknown input when explicitly enabled.
    #[test]
    fn sync_unknown_input_passthrough_policy_copies_original_bytes() {
        let input = b"foo";
        let options = DecompressionOptions::default()
            .with_unknown_input_policy(UnknownInputPolicy::Passthrough);
        let mut output = Vec::new();

        let outcome = decompress(input.as_slice(), &mut output, &options).unwrap();

        assert_eq!(outcome.status, DecompressionStatus::Passthrough);
        assert_eq!(outcome.bytes_read, input.len() as u64);
        assert_eq!(outcome.bytes_written, input.len() as u64);
        assert_eq!(output, input);
    }

    /// Test that unknown input fails with a format error without the passthrough policy.
    #[test]
    fn sync_unknown_input_without_passthrough_policy_errors() {
        for input in [b"".as_slice(), b"data", b"foo"] {
            let mut output = Vec::new();
            let result = decompress(input, &mut output, &DecompressionOptions::default());

            assert!(matches!(
                result,
                Err(crate::error::Error::Backend(BackendError::FormatError))
            ));
            assert!(output.is_empty());
        }
    }

    /// Test that under the `Decode` policy, the decoder reports unknown input too short for
    /// an `.xz` stream header as truncated, and longer unknown input as unrecognized.
    #[test]
    fn sync_unknown_input_decode_policy() {
        let options =
            DecompressionOptions::default().with_unknown_input_policy(UnknownInputPolicy::Decode);
        let cases = [
            (b"".as_slice(), BackendError::BufError),
            (b"data0123456", BackendError::BufError),
            (b"data01234567", BackendError::FormatError),
        ];
        for (input, expected) in cases {
            let mut output = Vec::new();
            let result = decompress(input, &mut output, &options);

            assert!(
                matches!(result, Err(crate::error::Error::Backend(err)) if err == expected),
                "{input:?}"
            );
            assert!(output.is_empty());
        }

        let mut xz = Vec::new();
        compress(SAMPLE, &mut xz, &CompressionOptions::default()).unwrap();
        let mut output = Vec::new();
        decompress(xz.as_slice(), &mut output, &options).unwrap();
        assert_eq!(output, SAMPLE);
    }

    /// Test that under the `Decode` policy, the `.lzma` decoder accepts the headers that the
    /// format check rejects, and reports the input that it doesn't recognize as it reads it,
    /// like upstream `lzmadec`.
    #[test]
    fn sync_lzma_decode_policy_leaves_header_to_decoder() {
        let mut lzma = compress_sample(EncodeFormat::Lzma);
        // Like upstream `xz`, the format check accepts only dictionary sizes of the form
        // 2^n or 2^n + 2^(n-1).
        lzma[1..5].copy_from_slice(&0x13000_u32.to_le_bytes());
        let options = sample_decompression_options(DecodeMode::Lzma);
        let result = decompress(lzma.as_slice(), &mut Vec::new(), &options);
        assert!(matches!(
            result,
            Err(crate::error::Error::Backend(BackendError::FormatError))
        ));

        let options = options.with_unknown_input_policy(UnknownInputPolicy::Decode);
        let mut output = Vec::new();
        decompress(lzma.as_slice(), &mut output, &options).unwrap();
        assert_eq!(output, SAMPLE);

        // The properties byte is decoded first, so invalid properties are reported before
        // the rest of the header is read.
        let cases = [
            (b"".as_slice(), BackendError::BufError),
            (b"\xe1", BackendError::FormatError),
            (&lzma[..5], BackendError::BufError),
        ];
        for (input, expected) in cases {
            let mut output = Vec::new();
            let result = decompress(input, &mut output, &options);

            assert!(
                matches!(result, Err(crate::error::Error::Backend(err)) if err == expected),
                "{input:?}"
            );
            assert!(output.is_empty());
        }
    }

    /// Test that the passthrough policy copies empty input and input that isn't in the
    /// format of an explicit decode mode.
    #[test]
    fn sync_passthrough_policy_copies_input_not_in_selected_format() {
        let mut xz = Vec::new();
        compress(SAMPLE, &mut xz, &CompressionOptions::default()).unwrap();

        let cases = [
            (DecodeMode::Auto, Vec::new()),
            (DecodeMode::Xz, Vec::new()),
            (DecodeMode::Lzma, xz.clone()),
            (DecodeMode::Lzma, b"data".to_vec()),
        ];
        for (mode, input) in cases {
            let options = DecompressionOptions::default()
                .with_mode(mode)
                .with_unknown_input_policy(UnknownInputPolicy::Passthrough);
            let mut output = Vec::new();

            let outcome = decompress(input.as_slice(), &mut output, &options).unwrap();

            assert_eq!(outcome.status, DecompressionStatus::Passthrough);
            assert_eq!(output, input);
        }

        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Xz)
            .with_unknown_input_policy(UnknownInputPolicy::Passthrough);
        let mut output = Vec::new();
        let outcome = decompress(xz.as_slice(), &mut output, &options).unwrap();
        assert_eq!(outcome.status, DecompressionStatus::Decompressed);
        assert_eq!(output, SAMPLE);
    }

    /// Test that concatenated `.xz` streams are decoded fully by default and that only the
    /// first one is decoded without `CONCATENATED`.
    #[test]
    fn sync_concatenated_xz_streams_decode_fully() {
        let options = CompressionOptions::default();

        let mut compressed_a = Vec::new();
        let a_summary = match compress(SAMPLE, &mut compressed_a, &options) {
            Ok(v) => v,
            Err(err) => panic!("compress(A) failed: {err:?}"),
        };
        assert!(a_summary.bytes_written > 0);

        let mut compressed_b = Vec::new();
        let b_summary = match compress(LARGE_SAMPLE, &mut compressed_b, &options) {
            Ok(v) => v,
            Err(err) => panic!("compress(B) failed: {err:?}"),
        };
        assert!(b_summary.bytes_written > 0);

        let mut concatenated = Vec::with_capacity(compressed_a.len() + compressed_b.len());
        concatenated.extend_from_slice(&compressed_a);
        concatenated.extend_from_slice(&compressed_b);

        // Without CONCATENATED we stop after the first stream.
        let mut decompressed_single = Vec::new();
        let single_opts = DecompressionOptions::default().with_flags(Flags::empty());
        let _ = match decompress(
            concatenated.as_slice(),
            &mut decompressed_single,
            &single_opts,
        ) {
            Ok(v) => v,
            Err(err) => panic!("decompress(single-stream) failed: {err:?}"),
        };
        assert_eq!(decompressed_single, SAMPLE);

        // By default we decode both streams.
        let mut decompressed_all = Vec::new();
        let concat_opts = DecompressionOptions::default();
        let _ = match decompress(concatenated.as_slice(), &mut decompressed_all, &concat_opts) {
            Ok(v) => v,
            Err(err) => panic!("decompress(concatenated) failed: {err:?}"),
        };

        let mut expected = Vec::with_capacity(SAMPLE.len() + LARGE_SAMPLE.len());
        expected.extend_from_slice(SAMPLE);
        expected.extend_from_slice(LARGE_SAMPLE);
        assert_eq!(decompressed_all, expected);
    }

    /// Test that concatenated lzip members followed by trailing data decode the same
    /// whatever the size of the reads.
    #[test]
    fn sync_concatenated_lzip_members_decode_with_any_read_size() {
        let two_members: &[u8] =
            include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/good-2-v1-v1.lz");
        let input = [two_members, two_members, b"Trailing garbage\n"].concat();
        let expected = b"Hello\nWorld!\nHello\nWorld!\n";
        let options = DecompressionOptions::default().with_flags(Flags::CONCATENATED);

        for chunk_size in 1..=input.len() {
            let mut decompressed = Vec::new();
            let result = decompress(
                SlowReader::new(&input, chunk_size),
                &mut decompressed,
                &options,
            );
            assert!(result.is_ok(), "chunk size {chunk_size}: {result:?}");
            assert_eq!(decompressed, expected, "chunk size {chunk_size}");
        }
    }

    /// Test that, like upstream `xz`, input after a `.lzma` or raw stream is corrupt data by
    /// default and is ignored without `CONCATENATED`, whatever the size of the reads, as
    /// these formats can't be concatenated.
    #[test]
    fn sync_lzma_and_raw_streams_reject_trailing_input() {
        for (mode, format) in [
            (DecodeMode::Lzma, EncodeFormat::Lzma),
            (DecodeMode::Raw, EncodeFormat::Raw),
        ] {
            let compressed = compress_sample(format);
            let concatenated = [compressed.as_slice(), compressed.as_slice()].concat();
            let with_garbage = [compressed.as_slice(), b"garbage"].concat();

            for chunk_size in [1, 7, compressed.len() + 1] {
                let default_options = sample_decompression_options(mode);
                let mut decompressed = Vec::new();
                decompress(
                    SlowReader::new(&compressed, chunk_size),
                    &mut decompressed,
                    &default_options,
                )
                .unwrap();
                assert_eq!(decompressed, SAMPLE, "{mode:?}, chunk size {chunk_size}");

                for input in [&concatenated, &with_garbage] {
                    let result = decompress(
                        SlowReader::new(input, chunk_size),
                        &mut Vec::new(),
                        &default_options,
                    );
                    assert!(
                        matches!(result, Err(Error::Backend(BackendError::DataError))),
                        "{mode:?}, chunk size {chunk_size}: {result:?}"
                    );

                    let single_options = default_options.clone().with_flags(Flags::empty());
                    let mut decompressed = Vec::new();
                    decompress(
                        SlowReader::new(input, chunk_size),
                        &mut decompressed,
                        &single_options,
                    )
                    .unwrap();
                    assert_eq!(decompressed, SAMPLE, "{mode:?}, chunk size {chunk_size}");
                }
            }
        }
    }

    /// Test that, like upstream `xz`, the output decoded before an error is written also
    /// when the decoder detects the error in the same step, whatever the size of the reads:
    /// a Stream followed by a Stream with a corrupt Stream Header, and a `.lzma` or raw
    /// stream followed by more input.
    #[test]
    fn sync_output_before_error_is_written() {
        let xz = compress_sample(EncodeFormat::Xz);
        let mut corrupt_xz = xz.clone();
        // Corrupt the CRC32 of the Stream Header, which follows the magic bytes and the
        // Stream Flags.
        corrupt_xz[8] ^= 0x01;
        let lzma = compress_sample(EncodeFormat::Lzma);
        let raw = compress_sample(EncodeFormat::Raw);
        let xz_options = sample_decompression_options(DecodeMode::Xz);
        let cases = [
            (
                sample_decompression_options(DecodeMode::Auto),
                [xz.as_slice(), corrupt_xz.as_slice()],
            ),
            (xz_options.clone(), [xz.as_slice(), corrupt_xz.as_slice()]),
            (
                xz_options.with_threads(Threading::Exact(2)),
                [xz.as_slice(), corrupt_xz.as_slice()],
            ),
            (
                sample_decompression_options(DecodeMode::Auto),
                [lzma.as_slice(), lzma.as_slice()],
            ),
            (
                sample_decompression_options(DecodeMode::Lzma),
                [lzma.as_slice(), lzma.as_slice()],
            ),
            (
                sample_decompression_options(DecodeMode::Raw),
                [raw.as_slice(), raw.as_slice()],
            ),
        ];

        for (options, parts) in cases {
            let input = parts.concat();
            for chunk_size in [1, 7, input.len()] {
                let mut decompressed = Vec::new();
                let result = decompress(
                    SlowReader::new(&input, chunk_size),
                    &mut decompressed,
                    &options,
                );

                assert!(
                    matches!(result, Err(Error::Backend(BackendError::DataError))),
                    "{options:?}, chunk size {chunk_size}: {result:?}"
                );
                assert_eq!(decompressed, SAMPLE, "{options:?}, chunk size {chunk_size}");
            }
        }
    }

    /// Test that the unsupported integrity check of every concatenated Stream is reported
    /// with [`Flags::UNSUPPORTED_CHECK`] and doesn't stop decoding, whatever the size of the
    /// reads and also with the multithreaded decoder.
    #[test]
    fn sync_reports_unsupported_check_of_every_stream() {
        let input = [CRC32_CHECK_XZ, UNSUPPORTED_CHECK_XZ, UNSUPPORTED_CHECK_XZ].concat();
        let flags = Flags::CONCATENATED | Flags::UNSUPPORTED_CHECK;
        let single_threaded = DecompressionOptions::default().with_flags(flags);
        let multithreaded = single_threaded
            .clone()
            .with_mode(DecodeMode::Xz)
            .with_threads(Threading::Exact(2));

        for options in [single_threaded, multithreaded] {
            for chunk_size in [1, 7, input.len()] {
                let (options, check_ids) = recording_unsupported_checks(options.clone());
                let mut decompressed = Vec::new();
                decompress(
                    SlowReader::new(&input, chunk_size),
                    &mut decompressed,
                    &options,
                )
                .unwrap();

                assert_eq!(*check_ids.lock().unwrap(), [2, 2], "{options:?}");
                assert_eq!(decompressed, HELLO_WORLD.repeat(3), "{options:?}");
            }
        }
    }

    /// Test that the unsupported integrity checks of the Streams met before decompression
    /// fails are reported too.
    #[test]
    fn sync_reports_unsupported_check_before_error() {
        let input = [UNSUPPORTED_CHECK_XZ, BAD_CRC32_CHECK_XZ].concat();
        let flags = Flags::CONCATENATED | Flags::UNSUPPORTED_CHECK;
        let single_threaded = DecompressionOptions::default().with_flags(flags);
        let multithreaded = single_threaded
            .clone()
            .with_mode(DecodeMode::Xz)
            .with_threads(Threading::Exact(2));

        for options in [single_threaded, multithreaded] {
            for chunk_size in [1, 7, input.len()] {
                let (options, check_ids) = recording_unsupported_checks(options.clone());
                let mut decompressed = Vec::new();
                let result = decompress(
                    SlowReader::new(&input, chunk_size),
                    &mut decompressed,
                    &options,
                );

                assert!(
                    matches!(result, Err(Error::Backend(BackendError::DataError))),
                    "{options:?}: {result:?}"
                );
                assert_eq!(*check_ids.lock().unwrap(), [2], "{options:?}");
            }
        }
    }

    /// Test that the unsupported integrity check of a Stream is reported with the input
    /// consumed up to the end of its Stream Header and the output produced before it, like
    /// the progress indicator of upstream `xz` shows them before the warning, whatever the
    /// size of the reads and also with the multithreaded decoder.
    #[test]
    fn sync_reports_position_of_unsupported_check() {
        let input = [CRC32_CHECK_XZ, UNSUPPORTED_CHECK_XZ, UNSUPPORTED_CHECK_XZ].concat();
        let flags = Flags::CONCATENATED | Flags::UNSUPPORTED_CHECK;
        let single_threaded = DecompressionOptions::default().with_flags(flags);
        let multithreaded = single_threaded
            .clone()
            .with_mode(DecodeMode::Xz)
            .with_threads(Threading::Exact(2));
        let stream_size = CRC32_CHECK_XZ.len() as u64;
        let header_size = crate::XZ_STREAM_HEADER_SIZE as u64;
        let output_size = HELLO_WORLD.len() as u64;
        let expected = [
            StreamSummary::new(stream_size + header_size, output_size),
            StreamSummary::new(2 * stream_size + header_size, 2 * output_size),
        ];

        for options in [single_threaded, multithreaded] {
            for chunk_size in [1, 7, input.len()] {
                let positions = Arc::new(Mutex::new(Vec::new()));
                let recorded = Arc::clone(&positions);
                let options = options
                    .clone()
                    .with_unsupported_check_handler(move |_, position| {
                        recorded.lock().unwrap().push(position);
                    });

                decompress(SlowReader::new(&input, chunk_size), io::sink(), &options).unwrap();

                assert_eq!(
                    *positions.lock().unwrap(),
                    expected,
                    "{options:?}, chunk size {chunk_size}"
                );
            }
        }
    }

    /// Test that unsupported integrity checks are reported only with
    /// [`Flags::UNSUPPORTED_CHECK`].
    #[test]
    fn sync_unsupported_check_is_not_reported_without_flag() {
        let (options, check_ids) = recording_unsupported_checks(
            DecompressionOptions::default().with_flags(Flags::CONCATENATED),
        );
        let mut decompressed = Vec::new();

        decompress(UNSUPPORTED_CHECK_XZ, &mut decompressed, &options).unwrap();

        assert!(check_ids.lock().unwrap().is_empty());
        assert_eq!(decompressed, HELLO_WORLD);
    }

    /// Memory usage limit far below what any decoder needs.
    const TINY_MEMLIMIT: NonZeroU64 = match NonZeroU64::new(1024) {
        Some(limit) => limit,
        None => unreachable!(),
    };

    /// Test that the progress of compression and decompression is kept up to date, also
    /// when they fail: the input the coder has processed and the output written.
    #[test]
    fn progress_is_tracked_until_failure() {
        let options = CompressionOptions::default().with_threads(Threading::Exact(1));
        let mut progress = StreamSummary::default();
        let mut compressed = Vec::new();
        let summary = prepare_compress(SAMPLE, &options)
            .unwrap()
            .run_tracked(&mut compressed, &mut progress)
            .unwrap();
        assert_eq!(progress, summary);
        assert_eq!(progress.bytes_read, SAMPLE.len() as u64);
        assert_eq!(progress.bytes_written, compressed.len() as u64);

        let options = DecompressionOptions::default().with_threads(Threading::Exact(1));
        let truncated = &compressed[..compressed.len() - 1];
        let mut progress = StreamSummary::default();
        let mut decompressed = Vec::new();
        let result = prepare_decompress(truncated, &options)
            .unwrap()
            .run_tracked(&mut decompressed, &mut progress);
        assert!(
            matches!(result, Err(Error::Backend(BackendError::BufError))),
            "{:?}",
            result.err()
        );
        assert_eq!(decompressed, SAMPLE);
        assert_eq!(progress.bytes_read, truncated.len() as u64);
        assert_eq!(progress.bytes_written, SAMPLE.len() as u64);

        // Input passed through unchanged counts as consumed once it has been written.
        let options = DecompressionOptions::default()
            .with_unknown_input_policy(UnknownInputPolicy::Passthrough);
        let mut progress = StreamSummary::default();
        let result = prepare_decompress(SAMPLE, &options)
            .unwrap()
            .run_tracked(FailingWriter::new(0), &mut progress);
        assert!(matches!(result, Err(Error::Write(_))), "{:?}", result.err());
        assert_eq!(progress, StreamSummary::default());
        let mut copied = Vec::new();
        prepare_decompress(SAMPLE, &options)
            .unwrap()
            .run_tracked(&mut copied, &mut progress)
            .unwrap();
        assert_eq!(copied, SAMPLE);
        assert_eq!(
            progress,
            StreamSummary::new(copied.len() as u64, copied.len() as u64)
        );
    }

    /// Test that, like `lzma_get_progress()` in upstream `xz`, the progress after writing has
    /// failed counts the output that the coder has produced but couldn't be written, together
    /// with the input processed to produce it.
    #[test]
    fn progress_counts_output_that_failed_to_be_written() {
        // Like upstream, the encoder collects its output, starting with the Stream Header, in
        // its output buffer of 4096 bytes, which is written once it is full. Writing the third
        // one fails.
        let data = pseudo_random_text(100_000);
        let options = CompressionOptions::default()
            .with_threads(Threading::Exact(1))
            .with_output_buffer_size(NonZeroUsize::new(4096).unwrap());
        let mut progress = StreamSummary::default();
        let result = prepare_compress(data.as_slice(), &options)
            .unwrap()
            .run_tracked(FailingWriter::new(10_000), &mut progress);
        assert!(matches!(result, Err(Error::Write(_))), "{:?}", result.err());
        assert_eq!(progress.bytes_written, 3 * 4096);
        assert!(progress.bytes_read > 0 && progress.bytes_read <= data.len() as u64);

        // The output that fails to be written is the rest of the stream.
        let options = CompressionOptions::default().with_threads(Threading::Exact(1));
        let mut compressed = Vec::new();
        let summary = compress(SAMPLE, &mut compressed, &options).unwrap();
        let mut progress = StreamSummary::default();
        let result = prepare_compress(SAMPLE, &options)
            .unwrap()
            .run_tracked(FailingWriter::new(30), &mut progress);
        assert!(matches!(result, Err(Error::Write(_))), "{:?}", result.err());
        assert_eq!(progress, summary);

        // The decoder fills its output buffer of 4096 bytes in each step. The third step is
        // written only in part.
        let mut compressed = Vec::new();
        compress(LARGE_SAMPLE, &mut compressed, &options).unwrap();
        let options = DecompressionOptions::default()
            .with_threads(Threading::Exact(1))
            .with_output_buffer_size(NonZeroUsize::new(4096).unwrap());
        let mut progress = StreamSummary::default();
        let result = prepare_decompress(compressed.as_slice(), &options)
            .unwrap()
            .run_tracked(FailingWriter::new(10_000), &mut progress);
        assert!(matches!(result, Err(Error::Write(_))), "{:?}", result.err());
        assert_eq!(progress.bytes_written, 3 * 4096);
        assert!(progress.bytes_read > 0 && progress.bytes_read <= compressed.len() as u64);
    }

    /// Test that the progress of decompression that fails counts the input that the threads
    /// of the multi-threaded decoder have decoded rather than the input it has consumed,
    /// like the progress indicator of upstream `xz`, whatever the number of threads.
    #[test]
    fn progress_counts_input_decoded_by_threads() {
        const CORRUPT: &[u8] =
            include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/bad-1-lzma2-9.xz");

        for threads in [1, 2] {
            let options = DecompressionOptions::default().with_threads(Threading::Exact(threads));
            let mut progress = StreamSummary::default();
            let mut decompressed = Vec::new();
            let result = prepare_decompress(CORRUPT, &options)
                .unwrap()
                .run_tracked(&mut decompressed, &mut progress);

            assert!(
                matches!(result, Err(Error::Backend(BackendError::DataError))),
                "{threads} threads: {:?}",
                result.err()
            );
            assert_eq!(decompressed.len(), 13, "{threads} threads");
            assert_eq!(progress, StreamSummary::new(47, 13), "{threads} threads");
        }
    }

    /// Receives the progress like [`StreamSummary`] and keeps the coder handed to
    /// [`ProgressSink::failed`].
    #[derive(Default)]
    struct FailureRecorder {
        position: StreamSummary,
        coder: Option<Box<dyn FailedCoder>>,
    }

    impl ProgressSink for FailureRecorder {
        fn record(&mut self, position: StreamSummary) {
            self.position = position;
        }

        fn failed(&mut self, coder: Box<dyn FailedCoder>) {
            self.coder = Some(coder);
        }
    }

    /// Test that the coder is handed to [`ProgressSink::failed`] once compression or
    /// decompression has failed, with the position recorded last, which counts the output
    /// that has failed to be written, and that it isn't handed over when processing succeeds
    /// or when the input is passed through unchanged.
    #[test]
    fn failed_coder_is_handed_over() {
        const CORRUPT: &[u8] =
            include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/bad-1-lzma2-9.xz");

        let options = CompressionOptions::default().with_threads(Threading::Exact(1));
        let mut compressed = Vec::new();
        let summary = compress(LARGE_SAMPLE, &mut compressed, &options).unwrap();
        let mut progress = FailureRecorder::default();
        let result = prepare_compress(LARGE_SAMPLE, &options)
            .unwrap()
            .run_tracked(FailingWriter::new(30), &mut progress);
        assert!(matches!(result, Err(Error::Write(_))), "{:?}", result.err());
        assert_eq!(progress.position, summary);
        assert_eq!(progress.coder.unwrap().position(), summary);
        let mut progress = FailureRecorder::default();
        prepare_compress(LARGE_SAMPLE, &options)
            .unwrap()
            .run_tracked(io::sink(), &mut progress)
            .unwrap();
        assert!(progress.coder.is_none());

        // The decoder fills its output buffer of 4096 bytes in each step. The third step is
        // written only in part.
        let options = DecompressionOptions::default()
            .with_threads(Threading::Exact(1))
            .with_output_buffer_size(NonZeroUsize::new(4096).unwrap());
        let mut progress = FailureRecorder::default();
        let result = prepare_decompress(compressed.as_slice(), &options)
            .unwrap()
            .run_tracked(FailingWriter::new(10_000), &mut progress);
        assert!(matches!(result, Err(Error::Write(_))), "{:?}", result.err());
        assert_eq!(progress.position.bytes_written, 3 * 4096);
        assert_eq!(progress.coder.unwrap().position(), progress.position);

        for threads in [1, 2] {
            let options = DecompressionOptions::default().with_threads(Threading::Exact(threads));
            let mut progress = FailureRecorder::default();
            let result = prepare_decompress(CORRUPT, &options)
                .unwrap()
                .run_tracked(io::sink(), &mut progress);
            assert!(
                matches!(result, Err(Error::Backend(BackendError::DataError))),
                "{threads} threads: {:?}",
                result.err()
            );
            let mut coder = progress.coder.unwrap();
            assert_eq!(
                coder.position(),
                StreamSummary::new(47, 13),
                "{threads} threads"
            );
        }

        let options = DecompressionOptions::default()
            .with_unknown_input_policy(UnknownInputPolicy::Passthrough);
        let mut progress = FailureRecorder::default();
        let result = prepare_decompress(SAMPLE, &options)
            .unwrap()
            .run_tracked(FailingWriter::new(0), &mut progress);
        assert!(matches!(result, Err(Error::Write(_))), "{:?}", result.err());
        assert!(progress.coder.is_none());
    }

    /// Test that the progress of compression with the multi-threaded encoder ends with the
    /// input consumed and the output written.
    ///
    /// This is only a sanity check: how far the progress of the threads lags behind the
    /// input consumed before compression has finished depends on their timing.
    #[test]
    fn progress_of_multithreaded_compression_ends_with_summary() {
        let options = CompressionOptions::default().with_threads(Threading::Exact(2));
        let mut progress = StreamSummary::default();
        let mut compressed = Vec::new();
        let summary = prepare_compress(LARGE_SAMPLE, &options)
            .unwrap()
            .run_tracked(&mut compressed, &mut progress)
            .unwrap();

        assert_eq!(progress, summary);
        assert_eq!(
            summary,
            StreamSummary::new(LARGE_SAMPLE.len() as u64, compressed.len() as u64)
        );
    }

    /// What a [`ProgressSink`] has received.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ProgressEvent {
        Record(StreamSummary),
        Step,
    }

    impl ProgressSink for Vec<ProgressEvent> {
        fn record(&mut self, position: StreamSummary) {
            self.push(ProgressEvent::Record(position));
        }

        fn step(&mut self) {
            self.push(ProgressEvent::Step);
        }
    }

    /// Asserts that `events` start with a position, that each step follows a position, and
    /// that they end with `last`.
    fn assert_steps_follow_positions(events: &[ProgressEvent], last: ProgressEvent) {
        assert!(matches!(events.first(), Some(ProgressEvent::Record(_))));
        for pair in events.windows(2) {
            if pair[1] == ProgressEvent::Step {
                assert!(matches!(pair[0], ProgressEvent::Record(_)), "{events:?}");
            }
        }
        assert_eq!(events.last(), Some(&last));
    }

    /// Test that, like upstream `xz` updates its progress indicator, a step is reported after
    /// each step of the coder after which processing continues, once its position has been
    /// recorded, but not after the last step nor after a step that fails.
    #[test]
    fn progress_steps_are_reported_between_coder_steps() {
        let data = pseudo_random_text(100_000);
        let options = CompressionOptions::default()
            .with_threads(Threading::Exact(1))
            .with_output_buffer_size(NonZeroUsize::new(4096).unwrap());
        let mut events = Vec::new();
        let mut compressed = Vec::new();
        let summary = prepare_compress(data.as_slice(), &options)
            .unwrap()
            .run_tracked(&mut compressed, &mut events)
            .unwrap();
        assert!(events.contains(&ProgressEvent::Step));
        assert_steps_follow_positions(&events, ProgressEvent::Record(summary));

        let mut events = Vec::new();
        let result = prepare_compress(data.as_slice(), &options)
            .unwrap()
            .run_tracked(FailingWriter::new(10_000), &mut events);
        assert!(matches!(result, Err(Error::Write(_))), "{:?}", result.err());
        let last = *events.last().unwrap();
        assert!(matches!(last, ProgressEvent::Record(_)), "{events:?}");
        assert_steps_follow_positions(&events, last);

        let options = DecompressionOptions::default()
            .with_threads(Threading::Exact(1))
            .with_output_buffer_size(NonZeroUsize::new(4096).unwrap());
        let mut events = Vec::new();
        let mut decompressed = Vec::new();
        prepare_decompress(compressed.as_slice(), &options)
            .unwrap()
            .run_tracked(&mut decompressed, &mut events)
            .unwrap();
        assert_eq!(decompressed, data);
        assert!(events.contains(&ProgressEvent::Step));
        let decompressed_len = decompressed.len() as u64;
        assert_steps_follow_positions(
            &events,
            ProgressEvent::Record(StreamSummary::new(
                compressed.len() as u64,
                decompressed_len,
            )),
        );

        // Like upstream, copying input unchanged reports a step after each chunk.
        let options = DecompressionOptions::default()
            .with_unknown_input_policy(UnknownInputPolicy::Passthrough);
        let mut events = Vec::new();
        prepare_decompress(data.as_slice(), &options)
            .unwrap()
            .run_tracked(io::sink(), &mut events)
            .unwrap();
        assert_steps_follow_positions(&events, ProgressEvent::Step);
        assert_eq!(
            events[events.len() - 2],
            ProgressEvent::Record(StreamSummary::new(data.len() as u64, data.len() as u64))
        );
    }

    /// Compresses [`SAMPLE`] to `format` with the default integrity check, using a raw
    /// LZMA1 stream for [`EncodeFormat::Raw`].
    fn compress_sample(format: EncodeFormat) -> Vec<u8> {
        let lzma1 = (format == EncodeFormat::Raw)
            .then(|| Lzma1Options::from_preset(Compression::Level6).unwrap());
        let options = CompressionOptions::default()
            .with_format(format)
            .with_lzma1_options(lzma1);
        let mut compressed = Vec::new();
        compress(SAMPLE, &mut compressed, &options).unwrap();
        compressed
    }

    /// Returns the decompression options of `mode` for input compressed by
    /// [`compress_sample`].
    fn sample_decompression_options(mode: DecodeMode) -> DecompressionOptions {
        let lzma1 = (mode == DecodeMode::Raw)
            .then(|| Lzma1Options::from_preset(Compression::Level6).unwrap());
        DecompressionOptions::default()
            .with_mode(mode)
            .with_raw_lzma1_options(lzma1)
    }

    /// The decode modes with the format of the input they decode.
    const MODES: [(DecodeMode, EncodeFormat); 4] = [
        (DecodeMode::Auto, EncodeFormat::Xz),
        (DecodeMode::Xz, EncodeFormat::Xz),
        (DecodeMode::Lzma, EncodeFormat::Lzma),
        (DecodeMode::Raw, EncodeFormat::Raw),
    ];

    /// Test that every format can be compressed with the default integrity check, which is
    /// CRC64 for `.xz` and none for the formats that can't store one, and decompressed.
    #[test]
    fn sync_default_check_follows_format() {
        // The Check ID is the last byte of the Stream Flags in the Stream Header.
        const CHECK_ID_OFFSET: usize = 7;
        const CHECK_ID_CRC64: u8 = 0x04;

        assert_eq!(
            compress_sample(EncodeFormat::Xz)[CHECK_ID_OFFSET],
            CHECK_ID_CRC64
        );

        for (mode, format) in MODES {
            let compressed = compress_sample(format);
            let mut decompressed = Vec::new();
            let options = sample_decompression_options(mode);
            decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
            assert_eq!(decompressed, SAMPLE, "{mode:?}");
        }
    }

    /// Test that the formats that can't store an integrity check reject an explicit one but
    /// accept an explicit `None`.
    #[test]
    fn sync_explicit_check_is_rejected_without_check_support() {
        for format in [EncodeFormat::Lzma, EncodeFormat::Raw] {
            let lzma1 = Lzma1Options::from_preset(Compression::Level6).unwrap();
            let options = CompressionOptions::default()
                .with_format(format)
                .with_lzma1_options(Some(lzma1));

            let result = compress(
                SAMPLE,
                Vec::new(),
                &options.clone().with_check(IntegrityCheck::Crc32),
            );
            assert!(
                matches!(result, Err(Error::InvalidOption(_))),
                "{format:?}: {result:?}"
            );

            let result = compress(
                SAMPLE,
                Vec::new(),
                &options.with_check(IntegrityCheck::None),
            );
            assert!(result.is_ok(), "{format:?}: {result:?}");
        }
    }

    /// Test that reads interrupted by a signal are retried when compressing, decompressing
    /// and passing unknown input through.
    #[test]
    fn sync_interrupted_reads_are_retried() {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        compress(InterruptingReader::new(SAMPLE), &mut compressed, &options).unwrap();

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        decompress(
            InterruptingReader::new(&compressed),
            &mut decompressed,
            &options,
        )
        .unwrap();
        assert_eq!(decompressed, SAMPLE);

        let mut passed_through = Vec::new();
        let options = options.with_unknown_input_policy(UnknownInputPolicy::Passthrough);
        decompress(
            InterruptingReader::new(SAMPLE),
            &mut passed_through,
            &options,
        )
        .unwrap();
        assert_eq!(passed_through, SAMPLE);
    }

    /// Test that the soft memory limit never makes decompression fail when the hard limit
    /// allows it, in any decode mode.
    #[test]
    fn sync_soft_memlimit_does_not_fail_decompression() {
        for (mode, format) in MODES {
            let compressed = compress_sample(format);
            let options = sample_decompression_options(mode)
                .with_threads(Threading::Exact(1))
                .with_memlimit(TINY_MEMLIMIT)
                .with_memlimit_stop(Some(NonZeroU64::MAX));

            let mut decompressed = Vec::new();
            let result = decompress(compressed.as_slice(), &mut decompressed, &options);

            assert!(result.is_ok(), "{mode:?}: {result:?}");
            assert_eq!(decompressed, SAMPLE, "{mode:?}");
        }
    }

    /// Test that the hard memory limit makes decompression fail in every decode mode, with
    /// the memory usage the decoder needs.
    #[test]
    fn sync_hard_memlimit_fails_decompression() {
        for (mode, format) in MODES {
            let compressed = compress_sample(format);
            let options = sample_decompression_options(mode)
                .with_threads(Threading::Exact(if mode == DecodeMode::Xz { 2 } else { 1 }))
                .with_memlimit(TINY_MEMLIMIT)
                .with_memlimit_stop(Some(TINY_MEMLIMIT));

            let mut decompressed = Vec::new();
            let result = decompress(compressed.as_slice(), &mut decompressed, &options);

            let (Err(crate::error::Error::MemlimitExceeded { required, limit })
            | Err(crate::error::Error::MemlimitTooLow {
                required, limit, ..
            })) = result
            else {
                panic!("{mode:?}: expected a memory usage limit error, got {result:?}");
            };
            assert_eq!(limit, TINY_MEMLIMIT.get(), "{mode:?}");
            assert!(required > limit, "{mode:?}: {required} bytes required");
            assert!(decompressed.is_empty(), "{mode:?}");
        }
    }

    /// Test that the soft memory limit is the hard limit too if no hard limit is set.
    #[test]
    fn sync_soft_memlimit_is_hard_limit_by_default() {
        for (mode, format) in MODES {
            let compressed = compress_sample(format);
            let options = sample_decompression_options(mode).with_memlimit(TINY_MEMLIMIT);

            let mut decompressed = Vec::new();
            let result = decompress(compressed.as_slice(), &mut decompressed, &options);

            assert!(
                matches!(
                    result,
                    Err(crate::error::Error::MemlimitExceeded { limit: 1024, .. }
                        | crate::error::Error::MemlimitTooLow { limit: 1024, .. })
                ),
                "{mode:?}: {result:?}"
            );
        }
    }

    /// Test that the raw decoder reports a too low hard memory limit before decoding, with
    /// the memory usage of the filter chain.
    #[test]
    fn sync_raw_memlimit_is_checked_before_decoding() {
        let options = sample_decompression_options(DecodeMode::Raw)
            .with_memlimit(TINY_MEMLIMIT)
            .with_memlimit_stop(Some(TINY_MEMLIMIT));

        let result = options.validate();

        // The level 6 preset uses an 8 MiB dictionary.
        assert!(
            matches!(
                result,
                Err(crate::error::Error::MemlimitTooLow { required, limit: 1024, .. })
                    if required > 8 << 20
            ),
            "{result:?}"
        );
        assert!(sample_decompression_options(DecodeMode::Raw)
            .validate()
            .is_ok());
    }

    /// Test that preparing decompression decodes the headers at the start of the input, so
    /// that a first Block that needs more memory than allowed or a corrupt Stream Header is
    /// reported before any output is written, like upstream `xz` does before it opens the
    /// output file.
    #[test]
    fn sync_prepare_decompress_decodes_headers() {
        // Like in upstream `xz`, the `.lzma` decoder doesn't decode its header without room
        // for output, so only the `.xz` headers are checked in advance.
        let compressed = compress_sample(EncodeFormat::Xz);
        for mode in [DecodeMode::Auto, DecodeMode::Xz] {
            let options = sample_decompression_options(mode)
                .with_threads(Threading::Exact(1))
                .with_memlimit(TINY_MEMLIMIT)
                .with_memlimit_stop(Some(TINY_MEMLIMIT));

            let err = prepare_decompress(compressed.as_slice(), &options).err();

            assert!(
                matches!(
                    err,
                    Some(
                        Error::MemlimitExceeded { limit: 1024, .. }
                            | Error::MemlimitTooLow { limit: 1024, .. }
                    )
                ),
                "{mode:?}: {err:?}"
            );
        }

        let mut corrupt = compress_sample(EncodeFormat::Xz);
        // Change the Check ID in the Stream Flags, which no longer match their CRC32.
        corrupt[7] ^= 1;
        let err = prepare_decompress(corrupt.as_slice(), &DecompressionOptions::default()).err();
        assert!(
            matches!(err, Some(Error::Backend(BackendError::DataError))),
            "{err:?}"
        );

        let prepared =
            prepare_decompress(compressed.as_slice(), &DecompressionOptions::default()).unwrap();
        let mut decompressed = Vec::new();
        let outcome = prepared.run(&mut decompressed).unwrap();
        assert_eq!(decompressed, SAMPLE);
        assert_eq!(outcome.bytes_read, compressed.len() as u64);
    }

    /// Test that raw data is compressed with the custom filter chain, or with LZMA2 with the
    /// options of the preset, like `xz --format=raw` does, and decompressed with the same
    /// chain, which can flush if all its filters can.
    #[test]
    fn sync_raw_filter_chains_round_trip() {
        let data = pseudo_random_text(10_000);
        let chain =
            |filters: &str| lzma_safe::encoder::options::parse_filter_chain(filters, true).unwrap();
        for (filters, decoder_filters) in [
            (Vec::new(), chain("lzma2:preset=1")),
            (
                chain("delta:dist=4 lzma2:preset=0"),
                chain("delta:dist=4 lzma2"),
            ),
            (chain("x86 lzma1:preset=1"), chain("x86 lzma1")),
        ] {
            let options = CompressionOptions::default()
                .with_format(EncodeFormat::Raw)
                .with_check(IntegrityCheck::None)
                .with_level(Compression::Level1)
                .with_filters(filters.clone());
            let mut compressed = Vec::new();
            compress(data.as_slice(), &mut compressed, &options).unwrap();

            let options = DecompressionOptions::default()
                .with_mode(DecodeMode::Raw)
                .with_raw_filters(decoder_filters);
            let mut decompressed = Vec::new();
            decompress(compressed.as_slice(), &mut decompressed, &options).unwrap();
            assert!(decompressed == data, "{filters:?}");
        }

        let flushing = |filters: &str| {
            CompressionOptions::default()
                .with_format(EncodeFormat::Raw)
                .with_filters(chain(filters))
                .with_flush_on_timeout(true)
                .build_encoder()
        };
        assert!(flushing("delta lzma2").is_ok());
        assert!(matches!(
            flushing("x86 lzma2"),
            Err(Error::InvalidOption(message)) if message.contains("flushing")
        ));
    }

    /// Test that empty and truncated raw input fail like upstream `xz`, with
    /// [`BackendError::BufError`] ("Unexpected end of input").
    #[test]
    fn sync_raw_empty_or_truncated_input_errors() {
        let compressed = compress_sample(EncodeFormat::Raw);
        let options = sample_decompression_options(DecodeMode::Raw);

        for input in [&[][..], &compressed[..compressed.len() / 2]] {
            let mut decompressed = Vec::new();
            let result = decompress(input, &mut decompressed, &options);

            assert!(
                matches!(
                    result,
                    Err(crate::error::Error::Backend(BackendError::BufError))
                ),
                "{} input bytes: {result:?}",
                input.len()
            );
        }
    }

    /// Test that lzip members are decoded with the hard memory limit.
    #[test]
    fn sync_lzip_uses_hard_memlimit() {
        let input: &[u8] =
            include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/good-2-v1-v1.lz");
        let options = DecompressionOptions::default()
            .with_flags(Flags::CONCATENATED)
            .with_memlimit(TINY_MEMLIMIT);

        let mut decompressed = Vec::new();
        let result = decompress(
            input,
            &mut decompressed,
            &options.clone().with_memlimit_stop(Some(NonZeroU64::MAX)),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(decompressed, b"Hello\nWorld!\n");

        let result = decompress(input, &mut Vec::new(), &options);
        assert!(
            matches!(
                result,
                Err(crate::error::Error::MemlimitExceeded { limit: 1024, .. })
            ),
            "{result:?}"
        );
    }
}
