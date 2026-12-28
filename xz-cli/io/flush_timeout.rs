//! Reading the input of compression with `--flush-timeout`.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::time::{Duration, Instant};

use xz_pipeline::pipeline::FlushTimeout;

use crate::signals;

/// Compression input reader for `--flush-timeout`.
///
/// After some input has been read, a read fails with [`FlushTimeout`] if nothing more
/// arrives within the timeout, which makes the encoder flush (see
/// [`xz_pipeline::options::CompressionOptions::with_flush_on_timeout`]). The timer restarts with
/// the next input; until then reads wait indefinitely since there is nothing to flush. In
/// non-blocking mode such a read fails with [`io::ErrorKind::WouldBlock`] instead (see
/// [`signals::AbortOnSignal::nonblocking`]).
pub(crate) struct FlushTimeoutReader {
    file: File,
    timeout: Duration,
    /// When reading times out; `None` if nothing was read since the last timeout or the
    /// timeout is too long to ever pass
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
    /// The errors of [`signals::wait_until_ready`], including [`io::ErrorKind::Interrupted`]
    /// for a non-aborting signal.
    fn wait_readable(&self, deadline: Instant) -> io::Result<bool> {
        loop {
            // Round up so the deadline has passed when poll() times out.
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
