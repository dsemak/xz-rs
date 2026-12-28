//! Standard output buffered like the `stdout` of the C library.

use std::io::{self, IsTerminal, Write};
use std::path::Path;

use crate::signals::AbortOnSignal;
#[cfg(unix)]
use crate::utils::std_streams::closed_at_start;

use super::stdout;

/// Stdout buffered like C stdio, as used by `xzdec` and `lzmainfo`: by lines on a terminal,
/// otherwise in blocks of the size libc would pick. This keeps output and error messages
/// interleaved the same way as the C tools.
///
/// [`Self::finish`] writes what is left, as libc does at exit. After a write error nothing
/// more is written.
pub struct BufferedStdout {
    /// Output not written yet
    buffer: Vec<u8>,
    /// Whether each complete line is written as soon as it is buffered
    line_buffered: bool,
    /// Whether output arrives in `BUFSIZ` pieces (see [`Self::for_xzdec`])
    bufsiz_writes: bool,
    /// Block size, chosen on the first write as libc allocates its buffer then
    block_size: Option<usize>,
    /// Preferred block size of an input that ends up as fd 1 (see [`Self::set_input`])
    #[cfg(unix)]
    input_block_size: Option<u64>,
    /// Whether writing has failed
    failed: bool,
}

impl BufferedStdout {
    /// Creates a buffered stdout for output written in small pieces, like `lzmainfo` lines.
    #[must_use]
    pub fn new() -> Self {
        Self {
            buffer: Vec::new(),
            line_buffered: io::stdout().is_terminal(),
            bufsiz_writes: false,
            block_size: None,
            #[cfg(unix)]
            input_block_size: None,
            failed: false,
        }
    }

    /// Creates a buffered stdout for `xzdec`, which writes `BUFSIZ`-byte pieces.
    ///
    /// libc writes such a piece straight through when the buffer isn't larger, so a full
    /// buffer is written immediately instead of when the next byte doesn't fit.
    #[must_use]
    pub fn for_xzdec() -> Self {
        Self {
            bufsiz_writes: true,
            ..Self::new()
        }
    }

    /// Announces that `path` (or stdin if `None`) is read next.
    ///
    /// If stdout was closed at startup, the C tools' next opened input gets fd 1 (unless stdin
    /// was closed too), and libc sizes the stdout buffer from that file. This mirrors that.
    pub fn set_input(&mut self, path: Option<&Path>) {
        #[cfg(unix)]
        if self.block_size.is_none()
            && closed_at_start(libc::STDOUT_FILENO)
            && !closed_at_start(libc::STDIN_FILENO)
        {
            use std::os::unix::fs::MetadataExt;

            self.input_block_size = path
                .and_then(|path| std::fs::metadata(path).ok())
                .map(|metadata| metadata.blksize());
        }
        #[cfg(not(unix))]
        let _ = path;
    }

    /// Writes the remaining buffered output, as libc does at exit.
    ///
    /// # Errors
    ///
    /// Returns the write error. After an earlier failure (already returned by
    /// [`Write::write`]) nothing is written.
    pub fn finish(&mut self) -> io::Result<()> {
        if self.failed || self.buffer.is_empty() {
            return Ok(());
        }
        self.write_out(self.buffer.len())
    }

    /// Returns the stdout buffer size libc would use: from stdout's file, or from the input
    /// that took fd 1 if stdout was closed at startup (see [`Self::set_input`]).
    #[cfg(unix)]
    fn stdout_buffer_size(&self) -> usize {
        buffer_size_for(if closed_at_start(libc::STDOUT_FILENO) {
            self.input_block_size
        } else {
            stdout_block_size()
        })
    }

    /// Returns the stdout buffer size of the Windows C runtime.
    #[cfg(not(unix))]
    #[allow(clippy::unused_self)]
    fn stdout_buffer_size(&self) -> usize {
        4096
    }

    /// Returns how many buffered bytes libc would write now: complete lines when line
    /// buffered, otherwise full blocks followed by more data (a full buffer is written only
    /// when the next byte doesn't fit), or all full blocks with `BUFSIZ` pieces (see
    /// [`Self::for_xzdec`]).
    fn complete_len(&self, block_size: usize) -> usize {
        let lines = if self.line_buffered {
            self.buffer
                .iter()
                .rposition(|&byte| byte == b'\n')
                .map_or(0, |end| end + 1)
        } else {
            0
        };
        // A full buffer is written even when line buffered.
        let full = if self.bufsiz_writes && block_size <= libc::BUFSIZ as usize {
            self.buffer.len()
        } else {
            self.buffer.len().saturating_sub(1)
        };
        let blocks = full / block_size * block_size;
        lines.max(blocks)
    }

    /// Writes the first `len` buffered bytes, or discards everything if writing fails.
    fn write_out(&mut self, len: usize) -> io::Result<()> {
        // Stdout may be non-blocking if it shares its open file description with stdin.
        let mut stdout = AbortOnSignal::nonblocking(stdout());
        let result = stdout
            .write_all(&self.buffer[..len])
            .and_then(|()| stdout.flush());
        match result {
            Ok(()) => {
                self.buffer.drain(..len);
                Ok(())
            }
            Err(err) => {
                self.failed = true;
                self.buffer = Vec::new();
                Err(err)
            }
        }
    }
}

impl Default for BufferedStdout {
    fn default() -> Self {
        Self::new()
    }
}

impl Write for BufferedStdout {
    /// Buffers `buf` and writes what libc would: complete lines on a terminal and full
    /// blocks. After a failure, `buf` is discarded.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.failed || buf.is_empty() {
            return Ok(buf.len());
        }
        let block_size = match self.block_size {
            Some(size) => size,
            None => *self.block_size.insert(self.stdout_buffer_size()),
        };
        self.buffer.extend_from_slice(buf);
        let complete = self.complete_len(block_size);
        if complete > 0 {
            self.write_out(complete)?;
        }
        Ok(buf.len())
    }

    /// Does nothing: the C tools never flush `stdout` explicitly, so output is written only
    /// when complete or by [`BufferedStdout::finish`].
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Returns the buffer size libc picks for a file with preferred `block_size` (`None` if the
/// file isn't open).
///
/// glibc uses the block size only below `BUFSIZ`, musl always uses `BUFSIZ`, and other libcs
/// use the block size when there is one.
#[cfg(unix)]
fn buffer_size_for(block_size: Option<u64>) -> usize {
    let default = libc::BUFSIZ as usize;
    if cfg!(target_env = "musl") {
        return default;
    }
    match block_size.map(usize::try_from) {
        Some(Ok(size)) if size > 0 && !(cfg!(target_env = "gnu") && size >= default) => size,
        _ => default,
    }
}

/// Returns stdout's preferred block size, or `None` if `fstat()` fails.
#[cfg(unix)]
fn stdout_block_size() -> Option<u64> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `stat` is valid for writes of a `struct stat`, which `fstat()` initializes if
    // it succeeds.
    if unsafe { libc::fstat(libc::STDOUT_FILENO, stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `fstat()` has succeeded.
    let block_size = unsafe { stat.assume_init() }.st_blksize;
    // The type of `st_blksize` differs between platforms and is never negative.
    u64::try_from(block_size).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the output buffered by lines if `line_buffered` is `true`, holding `buffered`.
    fn output(line_buffered: bool, buffered: &[u8]) -> BufferedStdout {
        BufferedStdout {
            buffer: buffered.to_vec(),
            line_buffered,
            bufsiz_writes: false,
            block_size: None,
            #[cfg(unix)]
            input_block_size: None,
            failed: false,
        }
    }

    /// Without line buffering only full blocks followed by more data are written.
    #[test]
    fn full_blocks_are_complete() {
        assert_eq!(output(false, b"").complete_len(4), 0);
        assert_eq!(output(false, b"a\nb").complete_len(4), 0);
        assert_eq!(output(false, b"abcd").complete_len(4), 0);
        assert_eq!(output(false, b"abcde").complete_len(4), 4);
        assert_eq!(output(false, b"abcdefgh").complete_len(4), 4);
        assert_eq!(output(false, b"a\nbcdefghi").complete_len(4), 8);
    }

    /// With `BUFSIZ` pieces no smaller than the buffer, all full blocks are written.
    #[test]
    fn full_blocks_are_complete_with_bufsiz_writes() {
        let bufsiz = libc::BUFSIZ as usize;
        let mut stdout = output(false, &vec![b'a'; 2 * bufsiz]);
        stdout.bufsiz_writes = true;
        assert_eq!(stdout.complete_len(bufsiz), 2 * bufsiz);
        assert_eq!(stdout.complete_len(bufsiz / 2), 2 * bufsiz);
        assert_eq!(stdout.complete_len(2 * bufsiz), 0);
    }

    /// With line buffering complete lines and full blocks are written.
    #[test]
    fn lines_are_complete_if_line_buffered() {
        assert_eq!(output(true, b"abc").complete_len(4), 0);
        assert_eq!(output(true, b"a\nb").complete_len(4), 2);
        assert_eq!(output(true, b"abcd").complete_len(4), 0);
        assert_eq!(output(true, b"abcdef").complete_len(4), 4);
        assert_eq!(output(true, b"abcde\nf").complete_len(4), 6);
    }

    /// The buffer size follows the file's preferred block size as libc does.
    #[cfg(unix)]
    #[test]
    fn buffer_size_follows_block_size() {
        let default = libc::BUFSIZ as usize;
        assert_eq!(buffer_size_for(None), default);
        assert_eq!(buffer_size_for(Some(0)), default);
        if cfg!(target_env = "musl") {
            assert_eq!(buffer_size_for(Some(512)), default);
        } else {
            assert_eq!(buffer_size_for(Some(512)), 512);
        }
        if cfg!(target_env = "gnu") || cfg!(target_env = "musl") {
            assert_eq!(buffer_size_for(Some(1 << 20)), default);
        } else {
            assert_eq!(buffer_size_for(Some(1 << 20)), 1 << 20);
        }
    }
}
