//! Asynchronous XZ compression and decompression pipeline.
//!
//! liblzma codes synchronously: a coder call can keep the CPU busy for a long time, and the
//! multithreaded coders block while they wait for their worker threads. So that the
//! executor isn't stalled, the coder runs on a thread of its own, while the reader and the
//! writer stay on the calling task. The coder sends its reads and writes to that task over
//! bounded channels: it asks for input only when it needs some, like the synchronous
//! pipeline does, and it waits for the writer once it is [`OUTPUT_QUEUE_DEPTH`] output
//! chunks ahead. Each operation keeps its thread until it ends or its future is dropped.
//!
//! The coder doesn't run on Tokio's blocking thread pool (see
//! [`tokio::task::spawn_blocking`]) because it spends most of its time there waiting for
//! the reader and the writer, which may need that pool themselves, like
//! [`tokio::fs::File`] does. Once waiting coders held every thread of the pool, their
//! reads and writes would never run.
//!
//! The number of these threads isn't limited: every concurrent operation has a thread of
//! its own. Callers that need a bound should limit how many operations run at once, for
//! example with a [`tokio::sync::Semaphore`].

use std::io;
use std::panic::{self, AssertUnwindSafe};

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

use crate::config::{DecompressionOutcome, StreamSummary};
use crate::error::{Error, Result};
use crate::io::{read_retrying_async, FillingReader};
use crate::options::{CompressionOptions, DecompressionOptions};

use super::decode::{passthrough_async, probe_async, DecoderSession, PrefixedAsyncReader};
use super::encode::FlushTimeout;
use super::sync::{compress, decompress_stream};

/// Number of output chunks that the coder can produce before it waits for the writer.
const OUTPUT_QUEUE_DEPTH: usize = 4;

/// Compresses data asynchronously from a reader into a writer using the provided options.
///
/// The encoder runs on a thread of its own, while `reader` and `writer` are used by the
/// calling task.
///
/// # Parameters
///
/// * `reader` - Input source implementing [`AsyncRead`] + [`Unpin`] traits
/// * `writer` - Output destination implementing [`AsyncWrite`] + [`Unpin`] traits
/// * `options` - Compression configuration options [`CompressionOptions`]
///
/// # Returns
///
/// Returns a [`StreamSummary`] containing statistics about bytes read and written,
/// or an error if compression fails.
///
/// # Cancellation
///
/// Dropping the returned future cancels compression. The output written so far is left
/// in `writer`, which then holds an incomplete stream. The encoder stops at its next read or
/// write and is released on its thread, so dropping the future doesn't wait for the threads
/// of the multithreaded encoder to stop.
///
/// # Errors
///
/// This function will return an error if:
///
/// - The encoder cannot be built from the provided options
/// - Async I/O operations on reader or writer fail
/// - Invalid compression parameters are specified
/// - Threading limits are exceeded
/// - The abort check set with [`CompressionOptions::with_abort_check`] asks to stop, in which
///   case [`crate::Error::Aborted`] is returned
/// - The thread of the encoder cannot be created
pub async fn compress_async<R, W>(
    reader: R,
    writer: W,
    options: &CompressionOptions,
) -> Result<StreamSummary>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    run_coder(reader, writer, compression_coder(options.clone())).await
}

/// Decompresses data asynchronously from a reader into a writer using the provided options.
///
/// The decoder runs on a thread of its own, while `reader` and `writer` are used by the
/// calling task.
///
/// # Parameters
///
/// * `reader` - Input source implementing [`AsyncRead`] + [`Unpin`] traits
/// * `writer` - Output destination implementing [`AsyncWrite`] + [`Unpin`] traits
/// * `options` - Decompression configuration options [`DecompressionOptions`]
///
/// # Returns
///
/// Returns a [`StreamSummary`] containing statistics about bytes read and written,
/// or an error if decompression fails.
///
/// # Cancellation
///
/// Dropping the returned future cancels decompression. The output written so far is left
/// in `writer`, which then holds only part of the decompressed data. The decoder stops at
/// its next read or write and is released on its thread, so dropping the future doesn't
/// wait for the threads of the multithreaded decoder to stop.
///
/// # Errors
///
/// This function will return an error if:
///
/// - The decoder cannot be built from the provided options
/// - Async I/O operations on reader or writer fail
/// - The compressed data is corrupted or invalid
/// - Memory limits are exceeded during decompression
/// - Threading is requested for unsupported decode modes
/// - The abort check set with [`DecompressionOptions::with_abort_check`] asks to stop, in
///   which case [`crate::Error::Aborted`] is returned
/// - The thread of the decoder cannot be created
pub async fn decompress_async<R, W>(
    mut reader: R,
    mut writer: W,
    options: &DecompressionOptions,
) -> Result<DecompressionOutcome>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let probe = probe_async(&mut reader, options).await?;
    if probe.is_passthrough() {
        let summary = passthrough_async(probe.prefix(), &mut reader, &mut writer).await?;
        return Ok(probe.build_outcome(summary));
    }

    let coder = decompression_coder(options.clone(), probe.check_format());
    let reader = PrefixedAsyncReader::new(probe.prefix().to_vec(), reader);
    let summary = run_coder(reader, writer, coder).await?;
    Ok(probe.build_outcome(summary))
}

/// Returns the coder of [`compress_async`], which compresses with `options`.
fn compression_coder(
    options: CompressionOptions,
) -> impl FnOnce(ChannelReader, ChannelWriter) -> Result<StreamSummary> + Send + 'static {
    move |input, output| compress(input, output, &options)
}

/// Returns the coder of [`decompress_async`], which decompresses with `options` the input
/// whose format check gave `format`.
fn decompression_coder(
    options: DecompressionOptions,
    format: Result<()>,
) -> impl FnOnce(ChannelReader, ChannelWriter) -> Result<StreamSummary> + Send + 'static {
    move |input, output| {
        let mut session = DecoderSession::new(&options)?;
        format?;
        decompress_stream(
            &mut session,
            &mut FillingReader::new(input),
            output,
            &options,
            &mut StreamSummary::default(),
        )
    }
}

/// Request of the coder to the task that owns the reader and the writer.
enum Request {
    /// Write the whole chunk.
    Write(Vec<u8>),
    /// Flush the writer.
    Flush,
    /// Read into the buffer, up to its length, and send it back truncated to the bytes
    /// read. An empty buffer means the end of the input.
    Read(Vec<u8>),
}

/// Runs `coder` on a new thread, serving its reads from `reader` and its writes to
/// `writer`, and flushes `writer` once `coder` has returned.
///
/// The requests of `coder` are served in order, so the output that it has produced is
/// written before it gets more input, like in the synchronous pipeline. Serving stops at
/// the first I/O error, which is returned without waiting for `coder`: its next read or
/// write then fails, as it does when the returned future is dropped, and `coder` is
/// dropped on its thread. Only a read that fails with the error of [`FlushTimeout`] is
/// passed on to `coder` instead, which may flush its output then (see
/// [`CompressionOptions::with_flush_on_timeout`]).
///
/// # Errors
///
/// Returns the I/O errors of `reader` and `writer`, the error returned by `coder`, or the
/// error of creating the thread.
///
/// # Panics
///
/// Resumes the panics of `coder`.
async fn run_coder<R, W, T, F>(mut reader: R, mut writer: W, coder: F) -> Result<T>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    T: Send + 'static,
    F: FnOnce(ChannelReader, ChannelWriter) -> Result<T> + Send + 'static,
{
    let (request_tx, mut request_rx) = mpsc::channel(OUTPUT_QUEUE_DEPTH);
    let (input_tx, input_rx) = mpsc::channel(1);
    let input = ChannelReader {
        requests: request_tx.clone(),
        input: input_rx,
        buffer: Vec::new(),
    };
    let output = ChannelWriter {
        requests: request_tx,
    };
    let (result_tx, result_rx) = oneshot::channel();
    std::thread::Builder::new()
        .name("xz-core-coder".to_owned())
        .spawn(move || {
            let result = panic::catch_unwind(AssertUnwindSafe(|| coder(input, output)));
            // The receiver is gone only if the future has been dropped.
            let _ = result_tx.send(result);
        })?;

    // The requests end once `coder` has returned and dropped its senders.
    while let Some(request) = request_rx.recv().await {
        match request {
            Request::Write(chunk) => writer.write_all(&chunk).await.map_err(Error::Write)?,
            Request::Flush => writer.flush().await.map_err(Error::Write)?,
            Request::Read(mut buffer) => {
                let input = match read_retrying_async(&mut reader, &mut buffer).await {
                    Ok(read) => {
                        buffer.truncate(read);
                        Ok(buffer)
                    }
                    Err(err) if FlushTimeout::is(&err) => Err(err),
                    Err(err) => return Err(Error::Read(err)),
                };
                if input_tx.send(input).await.is_err() {
                    break;
                }
            }
        }
    }

    // Make the remaining reads and writes of `coder` fail instead of waiting for requests
    // that are no longer served.
    drop(request_rx);
    drop(input_tx);

    // The thread sends the result of `coder` even when it panics.
    let result = result_rx
        .await
        .map_err(|_| io::Error::other("the coder thread ended without a result"))?;
    let result = match result {
        Ok(result) => result,
        Err(payload) => panic::resume_unwind(payload),
    };
    // Like upstream `xz`, the output produced before an error of `coder` is written out
    // before the error is returned, and an error writing it out takes precedence.
    writer.flush().await.map_err(Error::Write)?;
    result
}

/// Input of a coder running on its own thread, read by the task that owns the reader.
struct ChannelReader {
    requests: mpsc::Sender<Request>,
    input: mpsc::Receiver<io::Result<Vec<u8>>>,
    /// Buffer of the previous read, reused by the next one.
    buffer: Vec<u8>,
}

impl io::Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // The previous read has truncated the buffer, so this only zeroes the bytes that
        // it didn't fill; the rest are overwritten by the next read.
        let mut buffer = std::mem::take(&mut self.buffer);
        buffer.resize(buf.len(), 0);
        self.requests
            .blocking_send(Request::Read(buffer))
            .map_err(|_| disconnected())?;

        let buffer = self.input.blocking_recv().ok_or_else(disconnected)??;
        let read = buffer.len();
        buf[..read].copy_from_slice(&buffer);
        self.buffer = buffer;
        Ok(read)
    }
}

/// Output of a coder running on its own thread, written by the task that owns the writer.
struct ChannelWriter {
    requests: mpsc::Sender<Request>,
}

impl io::Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.requests
            .blocking_send(Request::Write(buf.to_vec()))
            .map_err(|_| disconnected())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.requests
            .blocking_send(Request::Flush)
            .map_err(|_| disconnected())
    }
}

/// Returns the error of the reads and writes of a coder whose requests are no longer
/// served, because the future was dropped or has returned an I/O error.
fn disconnected() -> io::Error {
    io::Error::new(
        io::ErrorKind::BrokenPipe,
        "the async pipeline no longer serves the coder",
    )
}

#[cfg(test)]
mod tests {
    use std::num::{NonZeroU64, NonZeroUsize};
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc as std_mpsc, Arc};
    use std::task::{Context, Poll};
    use std::time::Duration;

    use tokio::io::ReadBuf;

    use crate::config::{DecodeMode, DecompressionStatus, EncodeFormat, UnknownInputPolicy};
    use crate::error::{BackendError, Error};
    use crate::io::tests::InterruptingReader;
    use crate::options::{
        lzma1::Lzma1Options, Compression, CompressionOptions, DecompressionOptions, Flags,
        IntegrityCheck,
    };
    use crate::pipeline::tests::{
        pseudo_random_text, recording_unsupported_checks, FailingReader, FailingWriter, SlowReader,
        BAD_CRC32_CHECK_XZ, CRC32_CHECK_XZ, EMPTY_SAMPLE, HELLO_WORLD, LARGE_SAMPLE, SAMPLE,
        TIMEOUT_BLOCK_SIZE, TIMEOUT_SAMPLE_SIZE, UNSUPPORTED_CHECK_XZ,
    };
    use crate::threading::Threading;

    use super::*;

    /// Maximum duration for async tests
    const MAX_DURATION: Duration = Duration::from_secs(60);

    // Helper constants for memory sizes
    const KB: usize = 1024;
    const MB: usize = 1024 * KB;

    /// Macro to generate async test functions with timeout
    macro_rules! async_test {
        // Basic test with default timeout and current_thread flavor
        ($name:ident, $body:expr) => {
            #[tokio::test(flavor = "current_thread")]
            async fn $name() {
                let result = tokio::time::timeout(MAX_DURATION, async { $body }).await;
                match result {
                    Ok(test_result) => test_result,
                    Err(_) => panic!(
                        "Test '{}' timed out after {:?}",
                        stringify!($name),
                        MAX_DURATION
                    ),
                }
            }
        };
    }

    // Test basic async round-trip compression and decompression functionality.
    async_test!(round_trip_works, {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
            .await
            .unwrap();
        assert!(compression_summary.bytes_written > 0);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let decompression_summary =
            decompress_async(compressed.as_slice(), &mut decompressed, &options)
                .await
                .unwrap();
        assert_eq!(
            usize::try_from(decompression_summary.bytes_written).unwrap(),
            SAMPLE.len()
        );
        assert!(decompressed == SAMPLE);
    });

    // Test that reads interrupted by a signal are retried when compressing, decompressing
    // and passing unknown input through.
    async_test!(interrupted_reads_are_retried, {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        compress_async(InterruptingReader::new(SAMPLE), &mut compressed, &options)
            .await
            .unwrap();

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        decompress_async(
            InterruptingReader::new(&compressed),
            &mut decompressed,
            &options,
        )
        .await
        .unwrap();
        assert_eq!(decompressed, SAMPLE);

        let mut passed_through = Vec::new();
        let options = options.with_unknown_input_policy(UnknownInputPolicy::Passthrough);
        decompress_async(
            InterruptingReader::new(SAMPLE),
            &mut passed_through,
            &options,
        )
        .await
        .unwrap();
        assert_eq!(passed_through, SAMPLE);
    });

    // Test async compression and decompression of empty input.
    async_test!(empty_input, {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress_async(EMPTY_SAMPLE, &mut compressed, &options)
            .await
            .unwrap();
        assert!(compression_summary.bytes_written > 0); // XZ header is always present

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let decompression_summary =
            decompress_async(compressed.as_slice(), &mut decompressed, &options)
                .await
                .unwrap();
        assert_eq!(decompression_summary.bytes_written, 0);
        assert!(decompressed == EMPTY_SAMPLE);
    });

    // Test async compression and decompression of large input data.
    async_test!(large_input, {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress_async(LARGE_SAMPLE, &mut compressed, &options)
            .await
            .unwrap();
        assert!(compression_summary.bytes_written > 0);
        assert!(compression_summary.bytes_read == LARGE_SAMPLE.len() as u64);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let decompression_summary =
            decompress_async(compressed.as_slice(), &mut decompressed, &options)
                .await
                .unwrap();
        assert_eq!(
            usize::try_from(decompression_summary.bytes_written).unwrap(),
            LARGE_SAMPLE.len()
        );
        assert!(decompressed == LARGE_SAMPLE);
    });

    // Test async compression with different compression levels.
    async_test!(compression_levels, {
        let levels = [
            Compression::Level0,
            Compression::Level1,
            Compression::Level6,
            Compression::Level9,
        ];

        for level in levels {
            let options = CompressionOptions::default().with_level(level);
            let mut compressed = Vec::new();
            let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
                .await
                .unwrap();
            assert!(compression_summary.bytes_written > 0);

            let mut decompressed = Vec::new();
            let options = DecompressionOptions::default();
            let _ = decompress_async(compressed.as_slice(), &mut decompressed, &options)
                .await
                .unwrap();
            assert!(decompressed == SAMPLE);
        }
    });

    // Test different integrity checks
    async_test!(integrity_checks, {
        let checks = [
            IntegrityCheck::None,
            IntegrityCheck::Crc32,
            IntegrityCheck::Crc64,
        ];

        for check in checks {
            let options = CompressionOptions::default().with_check(check);
            let mut compressed = Vec::new();
            let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
                .await
                .unwrap();
            assert!(compression_summary.bytes_written > 0);

            let mut decompressed = Vec::new();
            let options = DecompressionOptions::default();
            let _ = decompress_async(compressed.as_slice(), &mut decompressed, &options)
                .await
                .unwrap();
            assert!(decompressed == SAMPLE);
        }
    });

    // Test different buffer sizes
    async_test!(buffer_sizes, {
        let buffer_sizes = [
            NonZeroUsize::new(KB).unwrap(),      // Small buffers
            NonZeroUsize::new(8 * KB).unwrap(),  // Medium buffers
            NonZeroUsize::new(64 * KB).unwrap(), // Large buffers
        ];

        for size in buffer_sizes {
            let options = CompressionOptions::default()
                .with_input_buffer_size(size)
                .with_output_buffer_size(size);
            let mut compressed = Vec::new();
            let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
                .await
                .unwrap();
            assert!(compression_summary.bytes_written > 0);

            let options = DecompressionOptions::default()
                .with_input_buffer_size(size)
                .with_output_buffer_size(size);
            let mut decompressed = Vec::new();
            let _ = decompress_async(compressed.as_slice(), &mut decompressed, &options)
                .await
                .unwrap();
            assert!(decompressed == SAMPLE);
        }
    });

    // Test threading configurations
    async_test!(threading_options, {
        // Only test single-threaded mode to avoid threading issues
        let thread_configs = [Threading::Auto, Threading::Exact(1)];

        for threads in thread_configs {
            let options = CompressionOptions::default().with_threads(threads);
            let mut compressed = Vec::new();
            let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
                .await
                .unwrap();
            assert!(compression_summary.bytes_written > 0);

            // For decompression, only use single-threaded mode to avoid threading issues
            let options = DecompressionOptions::default().with_threads(Threading::Exact(1));
            let mut decompressed = Vec::new();
            let _ = decompress_async(compressed.as_slice(), &mut decompressed, &options)
                .await
                .unwrap();
            assert!(decompressed == SAMPLE);
        }
    });

    // Test memory limits for decompression
    async_test!(memory_limits, {
        const MEMORY_LIMIT: u64 = 128 * MB as u64;

        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
            .await
            .unwrap();
        assert!(compression_summary.bytes_written > 0);

        // Test with generous memory limit
        let options =
            DecompressionOptions::default().with_memlimit(NonZeroU64::new(MEMORY_LIMIT).unwrap());
        let mut decompressed = Vec::new();
        let _ = decompress_async(compressed.as_slice(), &mut decompressed, &options)
            .await
            .unwrap();
        assert!(decompressed == SAMPLE);
    });

    // Test decode modes
    async_test!(decode_modes, {
        let modes = [DecodeMode::Auto, DecodeMode::Xz];

        for mode in modes {
            let mut compressed = Vec::new();
            let options = CompressionOptions::default();
            let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
                .await
                .unwrap();
            assert!(compression_summary.bytes_written > 0);

            let options = DecompressionOptions::default().with_mode(mode);
            let mut decompressed = Vec::new();
            let _ = decompress_async(compressed.as_slice(), &mut decompressed, &options)
                .await
                .unwrap();
            assert!(decompressed == SAMPLE);
        }
    });

    // Test with timeout configuration
    async_test!(with_timeout, {
        let timeout = Duration::from_millis(1000);
        let options = CompressionOptions::default().with_timeout(Some(timeout));
        let mut compressed = Vec::new();
        let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
            .await
            .unwrap();
        assert!(compression_summary.bytes_written > 0);

        let options = DecompressionOptions::default().with_timeout(Some(timeout));
        let mut decompressed = Vec::new();
        let _ = decompress_async(compressed.as_slice(), &mut decompressed, &options)
            .await
            .unwrap();
        assert!(decompressed == SAMPLE);
    });

    /// A reader of chunks of data, where `None` is a read that fails with `timeout_error`.
    struct TimingOutReader {
        chunks: std::collections::VecDeque<Option<&'static [u8]>>,
        timeout_error: fn() -> io::Error,
    }

    impl AsyncRead for TimingOutReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(match self.chunks.pop_front() {
                Some(Some(chunk)) => {
                    buf.put_slice(chunk);
                    Ok(())
                }
                Some(None) => Err((self.timeout_error)()),
                None => Ok(()),
            })
        }
    }

    /// A writer that records how much had been written whenever it was flushed.
    #[derive(Default)]
    struct FlushRecorder {
        data: Vec<u8>,
        flushes: Vec<usize>,
    }

    impl AsyncWrite for FlushRecorder {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.data.extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            let len = self.data.len();
            self.flushes.push(len);
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    // Test that a read that times out flushes the encoder and the writer when enabled, so
    // that the input read before can be decompressed from the output written up to the
    // first flush.
    async_test!(read_timeout_flushes_encoder, {
        let first = &SAMPLE[..20];
        let options = CompressionOptions::default()
            .with_level(Compression::Level1)
            .with_flush_on_timeout(true);
        let reader = TimingOutReader {
            chunks: [Some(first), None, Some(&SAMPLE[20..])].into(),
            timeout_error: FlushTimeout::error,
        };
        let mut writer = FlushRecorder::default();
        let summary = compress_async(reader, &mut writer, &options).await.unwrap();
        assert_eq!(summary.bytes_read, SAMPLE.len() as u64);

        let flushed = &writer.data[..writer.flushes[0]];
        let mut decoder = lzma_safe::Stream::default()
            .decoder(u64::MAX, Flags::empty())
            .unwrap();
        let mut decoded = vec![0; SAMPLE.len()];
        let (read, written) = decoder
            .process(flushed, &mut decoded, lzma_safe::Action::Run)
            .unwrap();
        assert_eq!(read, flushed.len());
        assert_eq!(&decoded[..written], first);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        decompress_async(writer.data.as_slice(), &mut decompressed, &options)
            .await
            .unwrap();
        assert_eq!(decompressed, SAMPLE);
    });

    // Test that a read that times out fails compression unless flushing is enabled, and that
    // a read error of kind `TimedOut` other than `FlushTimeout`, such as one of the operating
    // system, always does.
    async_test!(read_timeout_fails_without_flushing, {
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
            let err = compress_async(reader, Vec::new(), &options)
                .await
                .unwrap_err();
            assert!(
                matches!(&err, Error::Read(err) if err.kind() == io::ErrorKind::TimedOut),
                "{err:?}"
            );
        }
    });

    // Test that the multithreaded encoder keeps all input when its timeout expires.
    async_test!(mt_compress_with_short_timeout_round_trips, {
        let data = pseudo_random_text(TIMEOUT_SAMPLE_SIZE);
        let options = CompressionOptions::default()
            .with_level(Compression::Level1)
            .with_threads(Threading::Exact(4))
            .with_block_size(NonZeroU64::new(TIMEOUT_BLOCK_SIZE))
            .with_timeout(Some(Duration::from_millis(1)));
        let mut compressed = Vec::new();
        let summary = compress_async(data.as_slice(), &mut compressed, &options)
            .await
            .unwrap();
        assert_eq!(summary.bytes_read, data.len() as u64);
        assert_eq!(summary.bytes_written, compressed.len() as u64);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default().with_threads(Threading::Exact(1));
        let summary = decompress_async(compressed.as_slice(), &mut decompressed, &options)
            .await
            .unwrap();
        assert_eq!(summary.bytes_written, data.len() as u64);
        assert!(decompressed == data);
    });

    // Test that the multithreaded encoder keeps all input when its timeout expires between
    // short reads into a small input buffer.
    async_test!(mt_compress_short_reads_with_short_timeout_round_trips, {
        let data = pseudo_random_text(TIMEOUT_SAMPLE_SIZE);
        let options = CompressionOptions::default()
            .with_level(Compression::Level1)
            .with_threads(Threading::Exact(4))
            .with_block_size(NonZeroU64::new(TIMEOUT_BLOCK_SIZE))
            .with_input_buffer_size(NonZeroUsize::new(4096).unwrap())
            .with_timeout(Some(Duration::from_millis(1)));
        let mut compressed = Vec::new();
        let reader = SlowReader::new(&data, 1000);
        let summary = compress_async(reader, &mut compressed, &options)
            .await
            .unwrap();
        assert_eq!(summary.bytes_read, data.len() as u64);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default().with_threads(Threading::Exact(1));
        let _ = decompress_async(compressed.as_slice(), &mut decompressed, &options)
            .await
            .unwrap();
        assert!(decompressed == data);
    });

    // Test that the multithreaded decoder isn't starved of input when its timeout expires.
    async_test!(mt_decompress_with_short_timeout_round_trips, {
        let data = pseudo_random_text(TIMEOUT_SAMPLE_SIZE);
        let options = CompressionOptions::default()
            .with_level(Compression::Level1)
            .with_threads(Threading::Exact(4))
            .with_block_size(NonZeroU64::new(TIMEOUT_BLOCK_SIZE));
        let mut compressed = Vec::new();
        let _ = compress_async(data.as_slice(), &mut compressed, &options)
            .await
            .unwrap();

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Xz)
            .with_threads(Threading::Exact(4))
            .with_timeout(Some(Duration::from_millis(1)));
        let summary = decompress_async(compressed.as_slice(), &mut decompressed, &options)
            .await
            .unwrap();
        assert_eq!(summary.bytes_read, compressed.len() as u64);
        assert_eq!(summary.bytes_written, data.len() as u64);
        assert!(decompressed == data);
    });

    // Test with block size configuration
    async_test!(with_block_size, {
        const BLOCK_SIZE: u64 = 64 * KB as u64;

        let block_size = NonZeroU64::new(BLOCK_SIZE).unwrap();
        let options = CompressionOptions::default().with_block_size(Some(block_size));
        let mut compressed = Vec::new();
        let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
            .await
            .unwrap();
        assert!(compression_summary.bytes_written > 0);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let _ = decompress_async(compressed.as_slice(), &mut decompressed, &options)
            .await
            .unwrap();
        assert!(decompressed == SAMPLE);
    });

    // Test streaming with small chunks
    async_test!(streaming_small_chunks, {
        let reader = SlowReader::new(SAMPLE, 4); // Read 4 bytes at a time
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress_async(reader, &mut compressed, &options)
            .await
            .unwrap();
        assert!(compression_summary.bytes_written > 0);

        let reader = SlowReader::new(&compressed, 8); // Read 8 bytes at a time
        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let _ = decompress_async(reader, &mut decompressed, &options)
            .await
            .unwrap();
        assert!(decompressed == SAMPLE);
    });

    // Test summary statistics accuracy
    async_test!(summary_statistics, {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
            .await
            .unwrap();

        assert_eq!(compression_summary.bytes_read, SAMPLE.len() as u64);
        assert_eq!(compression_summary.bytes_written, compressed.len() as u64);
        assert!(compression_summary.bytes_written > 0);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let decompression_summary =
            decompress_async(compressed.as_slice(), &mut decompressed, &options)
                .await
                .unwrap();

        assert_eq!(decompression_summary.bytes_read, compressed.len() as u64);
        assert_eq!(decompression_summary.bytes_written, SAMPLE.len() as u64);
    });

    // Test with very small buffers to stress internal buffering
    async_test!(tiny_buffers, {
        const TINY_SIZE: usize = 16;

        let tiny_size = NonZeroUsize::new(TINY_SIZE).unwrap();
        let options = CompressionOptions::default()
            .with_input_buffer_size(tiny_size)
            .with_output_buffer_size(tiny_size);

        let mut compressed = Vec::new();
        let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
            .await
            .unwrap();
        assert!(compression_summary.bytes_written > 0);

        let decompression_options = DecompressionOptions::default()
            .with_input_buffer_size(tiny_size)
            .with_output_buffer_size(tiny_size);
        let mut decompressed = Vec::new();
        let _ = decompress_async(
            compressed.as_slice(),
            &mut decompressed,
            &decompression_options,
        )
        .await
        .unwrap();
        assert!(decompressed == SAMPLE);
    });

    // Test multiple consecutive operations
    async_test!(multiple_operations, {
        for _ in 0..5 {
            let mut compressed = Vec::new();
            let options = CompressionOptions::default();
            let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
                .await
                .unwrap();
            assert!(compression_summary.bytes_written > 0);

            let mut decompressed = Vec::new();
            let options = DecompressionOptions::default();
            let _ = decompress_async(compressed.as_slice(), &mut decompressed, &options)
                .await
                .unwrap();
            assert!(decompressed == SAMPLE);
        }
    });

    // Test that a thread count larger than the number of processors is used, not rejected.
    async_test!(large_thread_count_is_used, {
        const THREAD_COUNT: u32 = 1000;

        // Like upstream, an explicit thread count isn't limited by the number of processors;
        // the encoder starts worker threads only for the Blocks that it compresses.
        let options = CompressionOptions::default().with_threads(Threading::Exact(THREAD_COUNT));
        let mut compressed = Vec::new();
        let compression_summary = compress_async(SAMPLE, &mut compressed, &options)
            .await
            .unwrap();
        assert!(compression_summary.bytes_written > 0);

        // The produced stream must still be decodable.
        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let _ = decompress_async(compressed.as_slice(), &mut decompressed, &options)
            .await
            .unwrap();
        assert!(decompressed == SAMPLE);
    });

    // Test error handling - corrupted data
    async_test!(error_corrupted_data, {
        // Create some invalid compressed data
        let corrupted_data = b"This is not valid XZ data";
        let mut decompressed = Vec::new();

        let options = DecompressionOptions::default();
        let result = decompress_async(corrupted_data.as_slice(), &mut decompressed, &options).await;

        // Should fail with a backend error
        assert!(result.is_err());
        matches!(result.unwrap_err(), crate::error::Error::Backend(_));
    });

    // Test that an empty compressed input is rejected as not being in a known format.
    async_test!(error_empty_compressed_input, {
        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let result = decompress_async([].as_slice(), &mut decompressed, &options).await;

        assert!(matches!(
            result,
            Err(crate::error::Error::Backend(BackendError::FormatError))
        ));
    });

    // Test error handling - memory limit exceeded
    async_test!(error_memory_limit, {
        const MEMORY_LIMIT: u64 = KB as u64;

        // Compress some data first
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let _ = compress_async(LARGE_SAMPLE, &mut compressed, &options)
            .await
            .unwrap();

        // Try to decompress with a very restrictive memory limit
        let options =
            DecompressionOptions::default().with_memlimit(NonZeroU64::new(MEMORY_LIMIT).unwrap());
        let mut decompressed = Vec::new();

        let result = decompress_async(compressed.as_slice(), &mut decompressed, &options).await;

        // Should fail due to memory limit
        assert!(
            matches!(
                result,
                Err(crate::error::Error::MemlimitExceeded {
                    limit: MEMORY_LIMIT,
                    ..
                })
            ),
            "{result:?}"
        );
    });

    // Test error handling - threading with unsupported mode
    async_test!(error_threading_unsupported_mode, {
        const THREAD_COUNT: u32 = 2;

        // Compress some data first
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();
        let _ = compress_async(SAMPLE, &mut compressed, &options)
            .await
            .unwrap();

        // Try to use threading with LZMA mode (which doesn't support it)
        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Lzma)
            .with_threads(Threading::Exact(THREAD_COUNT));
        let mut decompressed = Vec::new();

        let result = decompress_async(compressed.as_slice(), &mut decompressed, &options).await;

        // Should fail with ThreadingUnsupported error
        assert!(result.is_err());
        if let Err(crate::error::Error::ThreadingUnsupported { requested, mode }) = result {
            assert_eq!(requested, 2);
            assert_eq!(mode, DecodeMode::Lzma);
        } else {
            panic!("Expected ThreadingUnsupported error, got: {result:?}");
        }
    });

    // Test error handling - I/O errors during reading
    async_test!(error_io_failure, {
        // Fail after 10 bytes
        let failing_reader = FailingReader::new(10);
        let mut compressed = Vec::new();
        let options = CompressionOptions::default();

        let result = compress_async(failing_reader, &mut compressed, &options).await;

        assert!(matches!(result, Err(Error::Read(_))), "{result:?}");
    });

    // Test that the abort check stops compression before the encoder is advanced.
    async_test!(abort_check_stops_compression, {
        let options = CompressionOptions::default().with_abort_check(|| true);
        let mut compressed = Vec::new();
        let err = compress_async(SAMPLE, &mut compressed, &options)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Aborted), "{err:?}");
        assert!(compressed.is_empty());
    });

    // Test that the abort check stops decompression before the decoder is advanced.
    async_test!(abort_check_stops_decompression, {
        let mut compressed = Vec::new();
        let _ = compress_async(SAMPLE, &mut compressed, &CompressionOptions::default())
            .await
            .unwrap();

        let options = DecompressionOptions::default().with_abort_check(|| true);
        let mut decompressed = Vec::new();
        let err = decompress_async(compressed.as_slice(), &mut decompressed, &options)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Aborted), "{err:?}");
        assert!(decompressed.is_empty());
    });

    // Test error handling - very small buffer sizes
    async_test!(error_zero_buffer_sizes, {
        let small_size = NonZeroUsize::new(64).unwrap();
        let options = CompressionOptions::default()
            .with_input_buffer_size(small_size)
            .with_output_buffer_size(small_size);

        let mut compressed = Vec::new();
        let result = compress_async(SAMPLE, &mut compressed, &options).await;

        // Should work fine with small buffer sizes
        assert!(result.is_ok());
    });

    // Test that decoding succeeds when the decoder must grow pending input.
    async_test!(decompress_grows_pending_input_buffer, {
        let mut compressed = Vec::new();
        let compression_options = CompressionOptions::default();
        let _ = compress_async(SAMPLE, &mut compressed, &compression_options)
            .await
            .unwrap();

        let tiny_size = NonZeroUsize::new(1).unwrap();
        let decompression_options = DecompressionOptions::default()
            .with_input_buffer_size(tiny_size)
            .with_output_buffer_size(NonZeroUsize::new(64).unwrap());
        let reader = SlowReader::new(&compressed, 1);
        let mut decompressed = Vec::new();

        let summary = decompress_async(reader, &mut decompressed, &decompression_options)
            .await
            .unwrap();

        assert_eq!(summary.bytes_written, SAMPLE.len() as u64);
        assert_eq!(decompressed, SAMPLE);
    });

    // Test that EOF with pending bytes remains a backend decoding error.
    async_test!(truncated_stream_with_pending_bytes_returns_data_error, {
        let mut compressed = Vec::new();
        let compression_options = CompressionOptions::default();
        let _ = compress_async(SAMPLE, &mut compressed, &compression_options)
            .await
            .unwrap();
        compressed.pop();

        let tiny_size = NonZeroUsize::new(1).unwrap();
        let decompression_options = DecompressionOptions::default()
            .with_input_buffer_size(tiny_size)
            .with_output_buffer_size(NonZeroUsize::new(64).unwrap());
        let reader = SlowReader::new(&compressed, 1);
        let mut decompressed = Vec::new();

        let result = decompress_async(reader, &mut decompressed, &decompression_options).await;

        assert!(matches!(result, Err(crate::error::Error::Backend(_))));
    });

    // Test that auto mode can passthrough unknown input when explicitly enabled.
    async_test!(unknown_input_passthrough_policy_copies_original_bytes, {
        let input = b"foo";
        let options = DecompressionOptions::default()
            .with_unknown_input_policy(UnknownInputPolicy::Passthrough);
        let mut output = Vec::new();

        let outcome = decompress_async(input.as_slice(), &mut output, &options)
            .await
            .unwrap();

        assert_eq!(outcome.status, DecompressionStatus::Passthrough);
        assert_eq!(outcome.bytes_read, input.len() as u64);
        assert_eq!(outcome.bytes_written, input.len() as u64);
        assert_eq!(output, input);
    });

    // Test that unknown input fails with a format error without the passthrough policy.
    async_test!(unknown_input_without_passthrough_policy_errors, {
        for input in [b"".as_slice(), b"data", b"foo"] {
            let mut output = Vec::new();
            let result =
                decompress_async(input, &mut output, &DecompressionOptions::default()).await;

            assert!(matches!(
                result,
                Err(crate::error::Error::Backend(BackendError::FormatError))
            ));
            assert!(output.is_empty());
        }
    });

    // Test that empty raw input fails like upstream `xz`, with `BackendError::BufError`
    // ("Unexpected end of input").
    async_test!(raw_empty_input_errors, {
        let lzma1 = Lzma1Options::from_preset(Compression::Level6).unwrap();
        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Raw)
            .with_raw_lzma1_options(Some(lzma1));

        let mut output = Vec::new();
        let result = decompress_async(EMPTY_SAMPLE, &mut output, &options).await;

        assert!(
            matches!(
                result,
                Err(crate::error::Error::Backend(BackendError::BufError))
            ),
            "{result:?}"
        );
        assert!(output.is_empty());
    });

    // Test that under the `Decode` policy, the decoder reports unknown input too short for an
    // `.xz` stream header as truncated, and longer unknown input as unrecognized.
    async_test!(unknown_input_decode_policy, {
        let options =
            DecompressionOptions::default().with_unknown_input_policy(UnknownInputPolicy::Decode);
        let cases = [
            (b"".as_slice(), BackendError::BufError),
            (b"data0123456", BackendError::BufError),
            (b"data01234567", BackendError::FormatError),
        ];
        for (input, expected) in cases {
            let mut output = Vec::new();
            let result = decompress_async(input, &mut output, &options).await;

            assert!(
                matches!(result, Err(crate::error::Error::Backend(err)) if err == expected),
                "{input:?}"
            );
            assert!(output.is_empty());
        }
    });

    // Test that for the `.lzma` format, the `Decode` policy leaves the header to the decoder,
    // which accepts headers that the format check rejects, and reports the input that it
    // doesn't recognize as it reads it, like upstream `lzmadec`.
    async_test!(lzma_decode_policy_leaves_header_to_decoder, {
        let mut lzma = Vec::new();
        let options = CompressionOptions::default().with_format(EncodeFormat::Lzma);
        compress_async(SAMPLE, &mut lzma, &options).await.unwrap();
        // Like upstream `xz`, the format check accepts only dictionary sizes of the form
        // 2^n or 2^n + 2^(n-1).
        lzma[1..5].copy_from_slice(&0x13000_u32.to_le_bytes());
        let options = DecompressionOptions::default().with_mode(DecodeMode::Lzma);
        let result = decompress_async(lzma.as_slice(), &mut Vec::new(), &options).await;
        assert!(matches!(
            result,
            Err(crate::error::Error::Backend(BackendError::FormatError))
        ));

        let options = options.with_unknown_input_policy(UnknownInputPolicy::Decode);
        let mut output = Vec::new();
        decompress_async(lzma.as_slice(), &mut output, &options)
            .await
            .unwrap();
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
            let result = decompress_async(input, &mut output, &options).await;

            assert!(
                matches!(result, Err(crate::error::Error::Backend(err)) if err == expected),
                "{input:?}"
            );
            assert!(output.is_empty());
        }
    });

    // Test that the passthrough policy copies empty input and input that isn't in the
    // format of an explicit decode mode.
    async_test!(passthrough_policy_copies_input_not_in_selected_format, {
        let mut xz = Vec::new();
        compress_async(SAMPLE, &mut xz, &CompressionOptions::default())
            .await
            .unwrap();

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

            let outcome = decompress_async(input.as_slice(), &mut output, &options)
                .await
                .unwrap();

            assert_eq!(outcome.status, DecompressionStatus::Passthrough);
            assert_eq!(output, input);
        }

        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Xz)
            .with_unknown_input_policy(UnknownInputPolicy::Passthrough);
        let mut output = Vec::new();
        let outcome = decompress_async(xz.as_slice(), &mut output, &options)
            .await
            .unwrap();
        assert_eq!(outcome.status, DecompressionStatus::Decompressed);
        assert_eq!(output, SAMPLE);
    });

    // Test that async multithreaded encoder handles finish properly and produces correct output.
    //
    // This test specifically targets the issue where multithreaded encoders don't signal
    // completion properly but continue producing valid compressed data.
    async_test!(multithreaded_encoder_finish_behavior, {
        // Create a data sample that's large enough to trigger the multithreaded encoder issue
        let test_data = vec![0x42u8; 2 * MB];

        // Configure multithreaded compression explicitly
        let options = CompressionOptions::default()
            .with_threads(Threading::Exact(4))
            .with_level(Compression::Level6);

        let mut compressed = Vec::new();
        let compression_summary = compress_async(test_data.as_slice(), &mut compressed, &options)
            .await
            .unwrap();

        // Verify compression produced output
        assert!(compression_summary.bytes_written > 0);
        assert_eq!(compression_summary.bytes_read, test_data.len() as u64);

        // Verify the compressed data can be decompressed correctly
        let mut decompressed = Vec::new();
        let decompression_options = DecompressionOptions::default();
        let decompression_summary = decompress_async(
            compressed.as_slice(),
            &mut decompressed,
            &decompression_options,
        )
        .await
        .unwrap();

        // Verify decompression statistics
        assert_eq!(decompression_summary.bytes_written, test_data.len() as u64);
        assert_eq!(decompression_summary.bytes_read, compressed.len() as u64);

        // Verify data
        assert!(decompressed == test_data);
    });

    // Test async compression/decompression with various data patterns to ensure
    // data integrity is maintained
    async_test!(data_integrity_various_patterns, {
        // Test data with different compressibility and structure
        let test_cases: &[(&str, Vec<u8>)] = &[
            (
                "random_like",
                (0..KB)
                    .map(|i| {
                        let val = (i * 7 + 13) % 256;
                        #[allow(clippy::cast_possible_truncation)]
                        let byte = val as u8;
                        byte
                    })
                    .collect::<Vec<_>>(),
            ),
            ("highly_compressible", vec![0xAAu8; MB]),
            (
                "mixed_pattern",
                (0..MB)
                    .map(|i| {
                        if i % 1000 < 10 {
                            0xFF
                        } else {
                            #[allow(clippy::cast_possible_truncation)]
                            let byte = (i % 256) as u8;
                            byte
                        }
                    })
                    .collect::<Vec<_>>(),
            ),
            ("empty", vec![]),
            ("single_byte", vec![42]),
        ];

        // Test both single-threaded and multithreaded modes
        let threadings = [Threading::Exact(1), Threading::Exact(4)];

        for (case_name, test_data) in test_cases {
            for &threading in &threadings {
                let options = CompressionOptions::default()
                    .with_threads(threading)
                    .with_level(Compression::Level6);

                let mut compressed = Vec::new();
                let compression_summary =
                    compress_async(test_data.as_slice(), &mut compressed, &options)
                        .await
                        .unwrap();

                // For non-empty data, there should be output
                if !test_data.is_empty() {
                    assert!(
                        compression_summary.bytes_written > 0,
                        "Compression output is empty for case '{case_name}', threading {threading:?}",
                    );
                }
                assert_eq!(
                    compression_summary.bytes_read,
                    test_data.len() as u64,
                    "Compression bytes_read mismatch for case '{case_name}', threading {threading:?}",
                );

                // Decompression and data integrity check
                let mut decompressed = Vec::new();
                let decompression_options = DecompressionOptions::default();
                let decompression_summary = decompress_async(
                    compressed.as_slice(),
                    &mut decompressed,
                    &decompression_options,
                )
                .await
                .unwrap();

                assert_eq!(
                    decompression_summary.bytes_written,
                    test_data.len() as u64,
                    "Decompression bytes_written mismatch for case '{case_name}', threading {threading:?}",
                );
                assert_eq!(
                    &decompressed, test_data,
                    "Data integrity check failed for case '{case_name}', threading {threading:?}",
                );
            }
        }
    });

    // Test that concatenated `.xz` streams are decoded fully by default and that only the
    // first one is decoded without `CONCATENATED`.
    async_test!(concatenated_xz_streams_decode_fully, {
        let options = CompressionOptions::default();

        let mut compressed_a = Vec::new();
        let a_summary = match compress_async(SAMPLE, &mut compressed_a, &options).await {
            Ok(v) => v,
            Err(err) => panic!("compress_async(A) failed: {err:?}"),
        };
        assert!(a_summary.bytes_written > 0);

        let mut compressed_b = Vec::new();
        let b_summary = match compress_async(LARGE_SAMPLE, &mut compressed_b, &options).await {
            Ok(v) => v,
            Err(err) => panic!("compress_async(B) failed: {err:?}"),
        };
        assert!(b_summary.bytes_written > 0);

        let mut concatenated = Vec::with_capacity(compressed_a.len() + compressed_b.len());
        concatenated.extend_from_slice(&compressed_a);
        concatenated.extend_from_slice(&compressed_b);

        // Without CONCATENATED we stop after the first stream.
        let mut decompressed_single = Vec::new();
        let single_opts = DecompressionOptions::default().with_flags(Flags::empty());
        let _ = match decompress_async(
            concatenated.as_slice(),
            &mut decompressed_single,
            &single_opts,
        )
        .await
        {
            Ok(v) => v,
            Err(err) => panic!("decompress_async(single-stream) failed: {err:?}"),
        };
        assert_eq!(decompressed_single, SAMPLE);

        // By default we decode both streams.
        let mut decompressed_all = Vec::new();
        let concat_opts = DecompressionOptions::default();
        let _ = match decompress_async(concatenated.as_slice(), &mut decompressed_all, &concat_opts)
            .await
        {
            Ok(v) => v,
            Err(err) => panic!("decompress_async(concatenated) failed: {err:?}"),
        };

        let mut expected = Vec::with_capacity(SAMPLE.len() + LARGE_SAMPLE.len());
        expected.extend_from_slice(SAMPLE);
        expected.extend_from_slice(LARGE_SAMPLE);
        assert_eq!(decompressed_all, expected);
    });

    // Test that concatenated lzip members followed by trailing data decode the same
    // whatever the size of the reads.
    async_test!(concatenated_lzip_members_decode_with_any_read_size, {
        let two_members: &[u8] =
            include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/good-2-v1-v1.lz");
        let input = [two_members, two_members, b"Trailing garbage\n"].concat();
        let expected = b"Hello\nWorld!\nHello\nWorld!\n";
        let options = DecompressionOptions::default().with_flags(Flags::CONCATENATED);

        for chunk_size in 1..=input.len() {
            let mut decompressed = Vec::new();
            let result = decompress_async(
                SlowReader::new(&input, chunk_size),
                &mut decompressed,
                &options,
            )
            .await;
            assert!(result.is_ok(), "chunk size {chunk_size}: {result:?}");
            assert_eq!(decompressed, expected, "chunk size {chunk_size}");
        }
    });

    // Test that the unsupported integrity check of every concatenated Stream is reported
    // with `Flags::UNSUPPORTED_CHECK` and doesn't stop decoding, whatever the size of the
    // reads.
    async_test!(reports_unsupported_check_of_every_stream, {
        let input = [UNSUPPORTED_CHECK_XZ, CRC32_CHECK_XZ, UNSUPPORTED_CHECK_XZ].concat();

        for chunk_size in [1, 7, input.len()] {
            let (options, check_ids) = recording_unsupported_checks(
                DecompressionOptions::default()
                    .with_flags(Flags::CONCATENATED | Flags::UNSUPPORTED_CHECK),
            );
            let mut decompressed = Vec::new();
            decompress_async(
                SlowReader::new(&input, chunk_size),
                &mut decompressed,
                &options,
            )
            .await
            .unwrap();

            assert_eq!(
                *check_ids.lock().unwrap(),
                [2, 2],
                "chunk size {chunk_size}"
            );
            assert_eq!(
                decompressed,
                HELLO_WORLD.repeat(3),
                "chunk size {chunk_size}"
            );
        }
    });

    // Test that the unsupported integrity checks of the Streams met before decompression
    // fails are reported too.
    async_test!(reports_unsupported_check_before_error, {
        let input = [UNSUPPORTED_CHECK_XZ, BAD_CRC32_CHECK_XZ].concat();

        for chunk_size in [1, 7, input.len()] {
            let (options, check_ids) = recording_unsupported_checks(
                DecompressionOptions::default()
                    .with_flags(Flags::CONCATENATED | Flags::UNSUPPORTED_CHECK),
            );
            let mut decompressed = Vec::new();
            let result = decompress_async(
                SlowReader::new(&input, chunk_size),
                &mut decompressed,
                &options,
            )
            .await;

            assert!(
                matches!(result, Err(Error::Backend(BackendError::DataError))),
                "chunk size {chunk_size}: {result:?}"
            );
            assert_eq!(*check_ids.lock().unwrap(), [2], "chunk size {chunk_size}");
        }
    });

    /// A reader that repeats its data forever and never waits, so that a pipeline that
    /// doesn't yield to the executor never lets it run anything else.
    struct EndlessReader {
        data: Vec<u8>,
        pos: usize,
    }

    impl EndlessReader {
        fn new(data: Vec<u8>) -> Self {
            Self { data, pos: 0 }
        }
    }

    impl AsyncRead for EndlessReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let start = self.pos;
            let len = buf.remaining().min(self.data.len() - start);
            buf.put_slice(&self.data[start..start + len]);
            self.pos = (start + len) % self.data.len();
            Poll::Ready(Ok(()))
        }
    }

    /// A writer that discards its input and never waits.
    struct DiscardingWriter;

    impl AsyncWrite for DiscardingWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// Runs `coder` like the pipelines do, reading from `reader` and discarding the output,
    /// on a new current-thread runtime of its own thread, and cancels it after a short time.
    ///
    /// Panics unless the operation was cancelled and `coder` has stopped in time.
    fn assert_cancellation_stops_coder<T: Send + 'static>(
        reader: impl AsyncRead + Unpin + Send + 'static,
        coder: impl FnOnce(ChannelReader, ChannelWriter) -> Result<T> + Send + 'static,
    ) {
        const CANCEL_AFTER: Duration = Duration::from_millis(200);

        // `stopped_tx` is dropped with `coder` once it has stopped.
        let (stopped_tx, stopped_rx) = std_mpsc::channel::<()>();
        let coder = move |input, output| {
            let _stopped = stopped_tx;
            coder(input, output)
        };
        let (done_tx, done_rx) = std_mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let operation = run_coder(reader, DiscardingWriter, coder);
            let cancelled = runtime
                .block_on(async { tokio::time::timeout(CANCEL_AFTER, operation).await })
                .is_err();
            let _ = done_tx.send(cancelled);
        });

        let cancelled = done_rx
            .recv_timeout(MAX_DURATION)
            .expect("the cancelled operation didn't stop");
        assert!(cancelled, "the endless operation finished");
        assert_eq!(
            stopped_rx.recv_timeout(MAX_DURATION),
            Err(std_mpsc::RecvTimeoutError::Disconnected),
            "the coder of the cancelled operation didn't stop"
        );
    }

    /// Temporary directory, removed with its contents when dropped.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        /// Creates a new directory named after `name` in the temporary directory.
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("xz-core-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            // Files may still be open after a failure, so that removal can fail on Windows;
            // the failure of the test is what matters then.
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Compresses and decompresses a file on `runtime`, with [`tokio::fs::File`] as the
    /// reader and the writer, in a new directory named after `name`.
    ///
    /// Panics unless the round trip ends in time and gives back the original data.
    fn assert_file_round_trip_works(runtime: tokio::runtime::Runtime, name: &str) {
        let dir = TempDir::new(name);
        let plain = dir.0.join("plain");
        let compressed = dir.0.join("plain.xz");
        let decompressed = dir.0.join("decompressed");
        let input = pseudo_random_text(MB);
        std::fs::write(&plain, &input).unwrap();

        let round_trip = async {
            let reader = tokio::fs::File::open(&plain).await?;
            let writer = tokio::fs::File::create(&compressed).await?;
            let options = CompressionOptions::default().with_level(Compression::Level1);
            compress_async(reader, writer, &options).await?;

            let reader = tokio::fs::File::open(&compressed).await?;
            let writer = tokio::fs::File::create(&decompressed).await?;
            let options = DecompressionOptions::default();
            decompress_async(reader, writer, &options).await
        };
        let result =
            runtime.block_on(async { tokio::time::timeout(MAX_DURATION, round_trip).await });
        // Don't wait for the blocking tasks of a stuck round trip.
        runtime.shutdown_background();

        let outcome = result.expect("the round trip is stuck").unwrap();
        assert_eq!(outcome.bytes_written, input.len() as u64);
        assert!(std::fs::read(&decompressed).unwrap() == input);
    }

    // Test that the futures can be spawned on a multi-threaded runtime.
    #[test]
    fn futures_are_send() {
        fn assert_send<T: Send>(_: &T) {}

        let options = CompressionOptions::default();
        assert_send(&compress_async(SAMPLE, Vec::new(), &options));
        let options = DecompressionOptions::default();
        assert_send(&decompress_async(SAMPLE, Vec::new(), &options));
    }

    // Test that the executor keeps running other tasks while liblzma compresses and
    // decompresses, even on a current-thread runtime and with I/O that never waits.
    async_test!(coding_does_not_block_the_executor, {
        let ticks = Arc::new(AtomicUsize::new(0));
        let ticker = tokio::spawn({
            let ticks = Arc::clone(&ticks);
            async move {
                loop {
                    ticks.fetch_add(1, Ordering::Relaxed);
                    tokio::task::yield_now().await;
                }
            }
        });

        // Without yielding, the coder would let the ticker run 0 times whatever the input
        // size, so a small input and a fast preset are enough.
        let input = pseudo_random_text(MB);
        let mut compressed = Vec::new();
        let options = CompressionOptions::default().with_level(Compression::Level1);
        compress_async(input.as_slice(), &mut compressed, &options)
            .await
            .unwrap();
        let ticks_while_compressing = ticks.load(Ordering::Relaxed);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        decompress_async(compressed.as_slice(), &mut decompressed, &options)
            .await
            .unwrap();
        let ticks_while_decompressing = ticks.load(Ordering::Relaxed) - ticks_while_compressing;
        ticker.abort();

        assert!(ticks_while_compressing > 0);
        assert!(ticks_while_decompressing > 0);
        assert!(decompressed == input);
    });

    // Test that dropping the future of an endless compression stops the multithreaded
    // encoder.
    #[test]
    fn cancelled_compression_stops_encoder() {
        let options = CompressionOptions::default()
            .with_threads(Threading::Exact(2))
            .with_block_size(NonZeroU64::new(TIMEOUT_BLOCK_SIZE));
        let input = EndlessReader::new(pseudo_random_text(MB));
        assert_cancellation_stops_coder(input, compression_coder(options));
    }

    // Test that dropping the future of an endless decompression stops the multithreaded
    // decoder.
    #[test]
    fn cancelled_decompression_stops_decoder() {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default()
            .with_threads(Threading::Exact(2))
            .with_block_size(NonZeroU64::new(TIMEOUT_BLOCK_SIZE));
        crate::pipeline::compress(pseudo_random_text(MB).as_slice(), &mut compressed, &options)
            .unwrap();

        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Xz)
            .with_threads(Threading::Exact(2));
        let input = EndlessReader::new(compressed);
        assert_cancellation_stops_coder(input, decompression_coder(options, Ok(())));
    }

    // Test that file I/O, which needs Tokio's blocking thread pool, works when the pool has
    // a single thread, on a current-thread runtime.
    #[test]
    fn file_io_works_with_one_blocking_thread_on_current_thread_runtime() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        assert_file_round_trip_works(runtime, "current-thread-file-io");
    }

    // Test that file I/O, which needs Tokio's blocking thread pool, works when the pool has
    // a single thread, on a multi-thread runtime.
    #[test]
    fn file_io_works_with_one_blocking_thread_on_multi_thread_runtime() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        assert_file_round_trip_works(runtime, "multi-thread-file-io");
    }

    // Test that a panic of the coder is resumed by the task that awaits it.
    async_test!(coder_panics_are_resumed, {
        let operation = run_coder(SAMPLE, Vec::new(), |_, _| -> Result<()> {
            panic!("coder panic");
        });
        let payload = tokio::spawn(operation).await.unwrap_err().into_panic();
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"coder panic"));
    });

    // Test a multithreaded round trip of large input on a multi-threaded runtime.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn multithreaded_round_trip_on_multi_thread_runtime() {
        let input = pseudo_random_text(TIMEOUT_SAMPLE_SIZE);
        let mut compressed = Vec::new();
        let options = CompressionOptions::default()
            .with_threads(Threading::Exact(4))
            .with_block_size(NonZeroU64::new(TIMEOUT_BLOCK_SIZE));
        let compression = tokio::spawn(async move {
            compress_async(input.as_slice(), &mut compressed, &options)
                .await
                .map(|summary| (summary, input, compressed))
        });
        let (summary, input, compressed) = tokio::time::timeout(MAX_DURATION, compression)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(summary.bytes_read, input.len() as u64);
        assert_eq!(summary.bytes_written, compressed.len() as u64);

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Xz)
            .with_threads(Threading::Exact(4));
        let outcome = tokio::time::timeout(
            MAX_DURATION,
            decompress_async(
                SlowReader::new(&compressed, 4 * KB),
                &mut decompressed,
                &options,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(outcome.bytes_read, compressed.len() as u64);
        assert_eq!(outcome.bytes_written, input.len() as u64);
        assert!(decompressed == input);
    }

    // Test that a write error stops compression and is returned.
    async_test!(write_errors_are_returned, {
        let input = pseudo_random_text(MB);
        let options = CompressionOptions::default();
        let result = compress_async(input.as_slice(), FailingWriter::new(100), &options).await;

        assert!(
            matches!(&result, Err(Error::Write(err)) if err.kind() == std::io::ErrorKind::WriteZero),
            "{result:?}"
        );
    });

    // Test that the output that the decoder produces in the step that detects an error is
    // written before the error is returned: here a Stream followed by a Stream with a
    // corrupt Stream Header, which the decoder sees in a single step.
    async_test!(output_of_failing_decoder_step_is_written, {
        let mut stream = Vec::new();
        compress_async(SAMPLE, &mut stream, &CompressionOptions::default())
            .await
            .unwrap();
        let mut corrupt_stream = stream.clone();
        // Corrupt the CRC32 of the Stream Header, which follows the magic bytes and the
        // Stream Flags.
        corrupt_stream[8] ^= 0x01;
        let input = [stream, corrupt_stream].concat();

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let result = decompress_async(input.as_slice(), &mut decompressed, &options).await;

        assert!(
            matches!(result, Err(Error::Backend(BackendError::DataError))),
            "{result:?}"
        );
        assert_eq!(decompressed, SAMPLE);
    });

    // Test that the output decoded before an error is flushed out of a buffering writer
    // before the error is returned.
    async_test!(output_before_error_is_flushed, {
        let mut stream = Vec::new();
        compress_async(SAMPLE, &mut stream, &CompressionOptions::default())
            .await
            .unwrap();
        let mut corrupt_stream = stream.clone();
        // Corrupt the CRC32 of the Stream Header, which follows the magic bytes and the
        // Stream Flags.
        corrupt_stream[8] ^= 0x01;
        let input = [stream, corrupt_stream].concat();

        let mut decompressed = Vec::new();
        // Large enough to hold all the output, which is then written out only by a flush.
        let writer = tokio::io::BufWriter::with_capacity(2 * SAMPLE.len(), &mut decompressed);
        let options = DecompressionOptions::default();
        let result = decompress_async(input.as_slice(), writer, &options).await;

        assert!(
            matches!(result, Err(Error::Backend(BackendError::DataError))),
            "{result:?}"
        );
        assert_eq!(decompressed, SAMPLE);
    });

    // Test that a decoder error is returned once the output decoded before it is written.
    async_test!(decoder_errors_are_returned_after_partial_output, {
        let input = pseudo_random_text(MB);
        let mut compressed = Vec::new();
        let options = CompressionOptions::default().with_level(Compression::Level1);
        compress_async(input.as_slice(), &mut compressed, &options)
            .await
            .unwrap();
        let middle = compressed.len() / 2;
        compressed[middle] ^= 0x55;

        let mut decompressed = Vec::new();
        let options = DecompressionOptions::default();
        let result = decompress_async(compressed.as_slice(), &mut decompressed, &options).await;

        assert!(
            matches!(result, Err(Error::Backend(BackendError::DataError))),
            "{result:?}"
        );
        assert!(!decompressed.is_empty());
        assert!(decompressed.len() < input.len());
    });
}
