//! Reading the input of compression with `--flush-timeout`.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use xz_core::pipeline::FlushTimeout;

/// Reader of the input of compression with `--flush-timeout`, which times out like upstream
/// `io_read()` does.
///
/// Once input has been read, a read fails with the error of [`FlushTimeout`] if no more input
/// is available when the timeout has passed since then, which makes the encoder flush (see
/// [`xz_core::options::CompressionOptions::with_flush_on_timeout`]). The timeout starts
/// again with the next input read after that. Until then, a read waits for input as long as
/// it takes, as there would be nothing to flush.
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
    /// Returns the error of `poll()`, which is [`io::ErrorKind::Interrupted`] if a signal
    /// was caught.
    fn wait_readable(&self, deadline: Instant) -> io::Result<bool> {
        loop {
            // Rounded up, so that the deadline has passed once poll() times out.
            let remaining = deadline.saturating_duration_since(Instant::now());
            let millis = remaining.as_nanos().div_ceil(1_000_000);
            let timeout = libc::c_int::try_from(millis).unwrap_or(libc::c_int::MAX);
            let mut pollfd = libc::pollfd {
                fd: self.file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pollfd` is a valid array of one element for the duration of the call.
            match unsafe { libc::poll(&raw mut pollfd, 1, timeout) } {
                -1 => return Err(io::Error::last_os_error()),
                // poll() can't wait for longer than `c_int::MAX` milliseconds.
                0 if Instant::now() < deadline => {}
                0 => return Ok(false),
                // The file is readable, or reading it reports the end of the file or an
                // error.
                _ => return Ok(true),
            }
        }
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
