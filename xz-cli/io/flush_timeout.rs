//! Reading the input of compression with `--flush-timeout`.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::time::{Duration, Instant};

use xz_core::pipeline::FlushTimeout;

use crate::signals;

/// Reader of the input of compression with `--flush-timeout`, which times out like upstream
/// `io_read()` does.
///
/// Once input has been read, a read fails with the error of [`FlushTimeout`] if no more input
/// is available when the timeout has passed since then, which makes the encoder flush (see
/// [`xz_core::options::CompressionOptions::with_flush_on_timeout`]). The timeout starts
/// again with the next input read after that. Until then, a read waits for input as long as
/// it takes, as there would be nothing to flush. The file may be in non-blocking mode, in
/// which case such a read fails with [`io::ErrorKind::WouldBlock`] instead (see
/// [`signals::AbortOnSignal::nonblocking`]).
pub(crate) struct FlushTimeoutReader {
    file: File,
    timeout: Duration,
    /// When reading times out, or `None` if no input has been read since the last timeout
    /// (or the timeout is too long to ever pass)
    deadline: Option<Instant>,
}

impl FlushTimeoutReader {
    /// Creates a reader of `file` that times out after `timeout`.
    pub(crate) fn new(file: File, timeout: Duration) -> Self {
        Self {
            file,
            timeout,
            deadline: None,
        }
    }

    /// Waits until the file can be read without blocking or `deadline` has passed.
    ///
    /// # Returns
    ///
    /// `true` if the file can be read, or `false` if the deadline has passed.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`signals::wait_until_ready`], which is
    /// [`io::ErrorKind::Interrupted`] if a signal that doesn't abort the operation was caught.
    fn wait_readable(&self, deadline: Instant) -> io::Result<bool> {
        loop {
            // Rounded up, so that the deadline has passed once poll() times out.
            let remaining = deadline.saturating_duration_since(Instant::now());
            let millis = remaining.as_nanos().div_ceil(1_000_000);
            let timeout = libc::c_int::try_from(millis).unwrap_or(libc::c_int::MAX);
            if signals::wait_until_ready(self.file.as_raw_fd(), libc::POLLIN, timeout)? {
                return Ok(true);
            }
            // poll() can't wait for longer than `c_int::MAX` milliseconds.
            if Instant::now() >= deadline {
                return Ok(false);
            }
        }
    }
}

impl AsRawFd for FlushTimeoutReader {
    fn as_raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}

impl Read for FlushTimeoutReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(deadline) = self.deadline {
            if !self.wait_readable(deadline)? {
                self.deadline = None;
                return Err(FlushTimeout::error());
            }
        }

        let read = self.file.read(buf)?;
        if read > 0 && self.deadline.is_none() {
            self.deadline = Instant::now().checked_add(self.timeout);
        }
        Ok(read)
    }
}
