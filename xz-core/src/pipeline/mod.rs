//! Synchronous and asynchronous compression and decompression pipelines.

#[cfg(feature = "async")]
mod r#async;
mod decode;
mod encode;
mod sync;

pub use encode::FlushTimeout;
#[cfg(feature = "async")]
pub use r#async::{compress_async, decompress_async};
pub use sync::{
    compress, decompress, prepare_compress, prepare_decompress, FailedCoder, PreparedCompression,
    PreparedDecompression, ProgressSink,
};

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    #[cfg(feature = "async")]
    use tokio::io::AsyncRead;

    use crate::options::DecompressionOptions;

    /// Short text sample.
    pub const SAMPLE: &[u8] = b"The quick brown fox jumps over the lazy dog";

    /// 1 MiB of highly compressible data.
    pub const LARGE_SAMPLE: &[u8] = &[b'A'; 1024 * 1024];

    /// Empty input.
    pub const EMPTY_SAMPLE: &[u8] = b"";

    /// Size of the input used to exercise multithreading timeouts.
    pub const TIMEOUT_SAMPLE_SIZE: usize = 16 * 1024 * 1024;

    /// Block size used to split the timeout sample into many independent blocks.
    pub const TIMEOUT_BLOCK_SIZE: u64 = 256 * 1024;

    /// `.xz` file from the XZ Utils test suite with a CRC32 check.
    pub const CRC32_CHECK_XZ: &[u8] =
        include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/good-1-check-crc32.xz");

    /// `.xz` file from the XZ Utils test suite with Check ID 0x02, which liblzma doesn't
    /// support.
    pub const UNSUPPORTED_CHECK_XZ: &[u8] =
        include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/unsupported-check.xz");

    /// `.xz` file from the XZ Utils test suite whose CRC32 doesn't match its contents.
    pub const BAD_CRC32_CHECK_XZ: &[u8] =
        include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/bad-1-check-crc32.xz");

    /// Uncompressed contents of [`CRC32_CHECK_XZ`], [`UNSUPPORTED_CHECK_XZ`] and
    /// [`BAD_CRC32_CHECK_XZ`].
    pub const HELLO_WORLD: &[u8] = b"Hello\nWorld!\n";

    /// Returns `options` with an unsupported-check handler that records the Check IDs, and
    /// the shared list of recorded IDs.
    pub fn recording_unsupported_checks(
        options: DecompressionOptions,
    ) -> (DecompressionOptions, Arc<Mutex<Vec<u32>>>) {
        let check_ids = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&check_ids);
        let options = options.with_unsupported_check_handler(move |check_id, _| {
            recorded.lock().unwrap().push(check_id);
        });
        (options, check_ids)
    }

    /// Generates `len` bytes of deterministic, moderately compressible data.
    ///
    /// Unlike [`LARGE_SAMPLE`], it keeps the worker threads busy long enough for short
    /// timeouts to expire while they run.
    pub fn pseudo_random_text(len: usize) -> Vec<u8> {
        const ALPHABET: &[u8; 16] = b"abcdefgh ijklmn\n";

        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                ALPHABET[(state >> 60) as usize]
            })
            .collect()
    }

    /// Reader that returns at most `chunk_size` bytes per read.
    pub struct SlowReader<'a> {
        data: &'a [u8],
        pos: usize,
        chunk_size: usize,
    }

    impl<'a> SlowReader<'a> {
        /// Creates a reader of `data` with reads of at most `chunk_size` bytes.
        pub fn new(data: &'a [u8], chunk_size: usize) -> Self {
            Self {
                data,
                pos: 0,
                chunk_size,
            }
        }
    }

    #[cfg(feature = "async")]
    impl AsyncRead for SlowReader<'_> {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            let remaining = self.data.len() - self.pos;
            if remaining == 0 {
                return std::task::Poll::Ready(Ok(()));
            }

            let to_read = std::cmp::min(self.chunk_size, std::cmp::min(remaining, buf.capacity()));
            let end = self.pos + to_read;
            buf.put_slice(&self.data[self.pos..end]);
            self.pos = end;

            std::task::Poll::Ready(Ok(()))
        }
    }

    impl io::Read for SlowReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let remaining = self.data.len() - self.pos;
            if remaining == 0 {
                return Ok(0);
            }

            let to_read = std::cmp::min(self.chunk_size, std::cmp::min(remaining, buf.len()));
            let end = self.pos + to_read;
            buf[..to_read].copy_from_slice(&self.data[self.pos..end]);
            self.pos = end;

            Ok(to_read)
        }
    }

    /// Reader that returns one byte per read and fails after `fail_after` bytes.
    pub struct FailingReader {
        fail_after: usize,
        bytes_read: usize,
    }

    impl FailingReader {
        /// Creates a reader that fails after `fail_after` bytes.
        pub fn new(fail_after: usize) -> Self {
            Self {
                fail_after,
                bytes_read: 0,
            }
        }
    }

    impl io::Read for FailingReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.bytes_read >= self.fail_after {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "Simulated I/O error",
                ));
            }

            if buf.is_empty() {
                return Ok(0);
            }

            buf[0] = b'A';
            self.bytes_read += 1;
            Ok(1)
        }
    }

    #[cfg(feature = "async")]
    impl AsyncRead for FailingReader {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            if self.bytes_read >= self.fail_after {
                return std::task::Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "Simulated I/O error",
                )));
            }

            if buf.capacity() > 0 {
                buf.put_slice(b"A");
                self.bytes_read += 1;
            }

            std::task::Poll::Ready(Ok(()))
        }
    }

    /// Writer that accepts `fail_after` bytes and then fails.
    pub struct FailingWriter {
        fail_after: usize,
        bytes_written: usize,
    }

    impl FailingWriter {
        /// Creates a writer that fails after `fail_after` bytes.
        pub fn new(fail_after: usize) -> Self {
            Self {
                fail_after,
                bytes_written: 0,
            }
        }
    }

    impl io::Write for FailingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.bytes_written >= self.fail_after {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "Simulated write error",
                ));
            }

            let to_write = std::cmp::min(buf.len(), self.fail_after - self.bytes_written);
            self.bytes_written += to_write;
            Ok(to_write)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[cfg(feature = "async")]
    impl tokio::io::AsyncWrite for FailingWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<io::Result<usize>> {
            std::task::Poll::Ready(io::Write::write(&mut *self, buf))
        }

        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(io::Write::flush(&mut *self))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }
}
