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

    use super::read_retrying;
    #[cfg(feature = "async")]
    use super::read_retrying_async;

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
