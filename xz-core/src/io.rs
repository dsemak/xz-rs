//! I/O helpers shared by the header probing and the pipelines.

use std::io::{self, Read};

/// Reads from `reader` into `buf`, retrying reads that fail with
/// [`io::ErrorKind::Interrupted`] like [`io::copy`] and [`Read::read_exact`] do.
///
/// # Errors
///
/// Returns any error of `reader` other than [`io::ErrorKind::Interrupted`].
pub(crate) fn read_retrying<R: Read + ?Sized>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match reader.read(buf) {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

/// Reader that fills each buffer completely unless the input ends first, like upstream
/// `xz` reads its input with `io_read()`, and that isn't read any further once the input
/// has ended.
pub(crate) struct FillingReader<R> {
    /// The input
    inner: R,
    /// Whether the input has ended
    eof: bool,
}

impl<R: Read> FillingReader<R> {
    /// Creates a reader of the input of `inner`.
    pub(crate) fn new(inner: R) -> Self {
        Self { inner, eof: false }
    }

    /// Reads from the input into `buf` until it is full or the input has ended, retrying
    /// reads that fail with [`io::ErrorKind::Interrupted`] (see [`read_retrying`]), and
    /// returns the number of bytes read, which is less than the length of `buf` only once
    /// the input has ended.
    ///
    /// # Errors
    ///
    /// Returns any error of the input other than [`io::ErrorKind::Interrupted`]. Like
    /// upstream, the bytes read into `buf` before the error are then discarded.
    pub(crate) fn fill(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut filled = 0;
        while !self.eof && filled < buf.len() {
            match read_retrying(&mut self.inner, &mut buf[filled..])? {
                0 => self.eof = true,
                read => filled += read,
            }
        }
        Ok(filled)
    }
}

/// Reads from `reader` into `buf`, retrying reads that fail with
/// [`io::ErrorKind::Interrupted`] like [`read_retrying`] does for synchronous readers.
///
/// # Errors
///
/// Returns any error of `reader` other than [`io::ErrorKind::Interrupted`].
#[cfg(feature = "async")]
pub(crate) async fn read_retrying_async<R>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize>
where
    R: tokio::io::AsyncRead + Unpin + ?Sized,
{
    loop {
        match tokio::io::AsyncReadExt::read(reader, buf).await {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{self, Read};

    #[cfg(feature = "async")]
    use super::read_retrying_async;
    use super::{read_retrying, FillingReader};

    /// A reader whose every read is preceded by one that fails with
    /// [`io::ErrorKind::Interrupted`], like a read interrupted by a signal.
    pub(crate) struct InterruptingReader<'a> {
        data: &'a [u8],
        interrupt: bool,
    }

    impl<'a> InterruptingReader<'a> {
        /// Creates a reader of `data` whose first read is interrupted.
        pub(crate) fn new(data: &'a [u8]) -> Self {
            Self {
                data,
                interrupt: true,
            }
        }
    }

    impl Read for InterruptingReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.interrupt = !self.interrupt;
            if !self.interrupt {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.data.read(buf)
        }
    }

    #[cfg(feature = "async")]
    impl tokio::io::AsyncRead for InterruptingReader<'_> {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            let this = self.get_mut();
            let result = this
                .read(buf.initialize_unfilled())
                .map(|read| buf.advance(read));
            std::task::Poll::Ready(result)
        }
    }

    /// A reader that always fails with [`io::ErrorKind::BrokenPipe`].
    struct BrokenReader;

    impl Read for BrokenReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }

    /// Test that interrupted reads are retried until data or the end of input is read.
    #[test]
    fn interrupted_reads_are_retried() {
        let mut reader = InterruptingReader::new(b"abc");
        let mut buf = [0_u8; 8];

        assert_eq!(read_retrying(&mut reader, &mut buf).unwrap(), 3);
        assert_eq!(&buf[..3], b"abc");
        assert_eq!(read_retrying(&mut reader, &mut buf).unwrap(), 0);
    }

    /// Test that errors other than [`io::ErrorKind::Interrupted`] are returned.
    #[test]
    fn other_errors_are_returned() {
        let mut buf = [0_u8; 8];

        let err = read_retrying(&mut BrokenReader, &mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    /// Reader that returns one byte per read, and once its data has been read, the end of
    /// the input and then more data.
    struct ByteReader<'a> {
        data: &'a [u8],
        more: &'a [u8],
    }

    impl Read for ByteReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some((&byte, rest)) = self.data.split_first() else {
                self.data = std::mem::take(&mut self.more);
                return Ok(0);
            };
            buf[0] = byte;
            self.data = rest;
            Ok(1)
        }
    }

    /// Test that, like upstream, short reads are repeated until the buffer is full or the
    /// input has ended, and that the input isn't read any further once it has ended.
    #[test]
    fn filling_reader_fills_buffers_until_end_of_input() {
        let mut reader = FillingReader::new(ByteReader {
            data: b"abcde",
            more: b"fgh",
        });
        let mut buf = [0_u8; 3];

        assert_eq!(reader.fill(&mut buf).unwrap(), 3);
        assert_eq!(&buf, b"abc");
        assert_eq!(reader.fill(&mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], b"de");
        assert_eq!(reader.fill(&mut buf).unwrap(), 0);

        let mut reader = FillingReader::new(InterruptingReader::new(b"abc"));
        assert_eq!(reader.fill(&mut buf).unwrap(), 3);
        assert_eq!(&buf, b"abc");

        let err = FillingReader::new(BrokenReader).fill(&mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    /// Test that interrupted async reads are retried until data or the end of input is read.
    #[cfg(feature = "async")]
    #[tokio::test(flavor = "current_thread")]
    async fn interrupted_async_reads_are_retried() {
        let mut reader = InterruptingReader::new(b"abc");
        let mut buf = [0_u8; 8];

        assert_eq!(read_retrying_async(&mut reader, &mut buf).await.unwrap(), 3);
        assert_eq!(&buf[..3], b"abc");
        assert_eq!(read_retrying_async(&mut reader, &mut buf).await.unwrap(), 0);
    }
}
