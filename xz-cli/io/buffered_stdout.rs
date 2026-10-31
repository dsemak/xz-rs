//! Standard output buffered like the `stdout` of the C library.

use std::io::{self, IsTerminal, Write};
use std::path::Path;

use crate::signals::AbortOnSignal;
#[cfg(unix)]
use crate::utils::std_streams::closed_at_start;

use super::stdout;

/// Standard output, buffered like that of the C library that upstream `xzdec` and `lzmainfo`
/// write to: by lines on a terminal, and otherwise in blocks of the size that the C library
/// chooses for the file, which are written once they are full, so that the output is
/// interleaved with the error messages like that of upstream.
///
/// The output still buffered is written by [`Self::finish`], like the C library writes it
/// when the program exits. Like with the C library, nothing more is written once writing has
/// failed.
pub struct BufferedStdout {
    /// Output not written yet
    buffer: Vec<u8>,
    /// Whether each complete line is written as soon as it is buffered
    line_buffered: bool,
    /// Whether upstream writes the output in pieces of `BUFSIZ` bytes (see
    /// [`Self::for_xzdec`])
    bufsiz_writes: bool,
    /// Size of the blocks in which the output is written, which is chosen when output is
    /// first buffered, like the C library allocates the buffer then
    block_size: Option<usize>,
    /// Preferred block size of the input file that upstream reads as file descriptor 1, if
    /// any (see [`Self::set_input`])
    #[cfg(unix)]
    input_block_size: Option<u64>,
    /// Whether writing has failed
    failed: bool,
}

impl BufferedStdout {
    /// Creates the buffered standard output, for output that upstream writes in pieces much
    /// smaller than the buffer, like `lzmainfo` prints its lines.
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

    /// Creates the buffered standard output for upstream `xzdec`, which writes the output of
    /// each file in pieces of `BUFSIZ` bytes, apart from the last one.
    ///
    /// The C library writes such a piece at once if the buffer isn't larger, so that each
    /// full buffer is written as soon as it is, rather than once more output doesn't fit
    /// into it.
    #[must_use]
    pub fn for_xzdec() -> Self {
        Self {
            bufsiz_writes: true,
            ..Self::new()
        }
    }

    /// Tells that the input file `path`, or standard input if it is `None`, is read next.
    ///
    /// If standard output was closed when the program was started, upstream leaves it
    /// closed, so that the input file it opens gets file descriptor 1 unless standard input
    /// was closed too. The C library then chooses the size of the buffer of standard output
    /// for the input file that is open when output is first written, which is done likewise.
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

    /// Writes the output that is still buffered, like the C library does when the program
    /// exits.
    ///
    /// # Errors
    ///
    /// Returns the error that writing fails with. Nothing is written if writing has failed
    /// before, which has been reported by [`Write::write`] then.
    pub fn finish(&mut self) -> io::Result<()> {
        if self.failed || self.buffer.is_empty() {
            return Ok(());
        }
        self.write_out(self.buffer.len())
    }

    /// Returns the size of the buffer that the C library would use for standard output: for
    /// the file open as standard output, or, if it was closed when the program was started,
    /// for the input file that upstream reads as file descriptor 1 (see [`Self::set_input`]).
    #[cfg(unix)]
    fn stdout_buffer_size(&self) -> usize {
        buffer_size_for(if closed_at_start(libc::STDOUT_FILENO) {
            self.input_block_size
        } else {
            stdout_block_size()
        })
    }

    /// Returns the size of the buffer of standard output of the C library of Windows.
    #[cfg(not(unix))]
    #[allow(clippy::unused_self)]
    fn stdout_buffer_size(&self) -> usize {
        4096
    }

    /// Returns how much of the buffered output the C library would write now: the complete
    /// lines if it is buffered by lines, or else the full blocks that are followed by more
    /// output, as a full buffer is written only once more output doesn't fit into it, or all
    /// full blocks if upstream writes pieces that aren't smaller (see [`Self::for_xzdec`]).
    fn complete_len(&self, block_size: usize) -> usize {
        let lines = if self.line_buffered {
            self.buffer
                .iter()
                .rposition(|&byte| byte == b'\n')
                .map_or(0, |end| end + 1)
        } else {
            0
        };
        // Like the C library, a full buffer is written also if it is buffered by lines.
        let full = if self.bufsiz_writes && block_size <= libc::BUFSIZ as usize {
            self.buffer.len()
        } else {
            self.buffer.len().saturating_sub(1)
        };
        let blocks = full / block_size * block_size;
        lines.max(blocks)
    }

    /// Writes the first `len` bytes of the buffered output, or discards all of it if writing
    /// fails.
    fn write_out(&mut self, len: usize) -> io::Result<()> {
        // Standard output may be in non-blocking mode if it shares its open file description
        // with standard input, which the shared pipeline reads in non-blocking mode.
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
    /// Buffers `buf` and writes the complete lines on a terminal, and the full blocks,
    /// like the C library does. Once writing has failed, `buf` is discarded.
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

    /// Does nothing, as the buffered output is written only once it is complete, or by
    /// [`BufferedStdout::finish`], like upstream never flushes `stdout` explicitly.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Returns the size of the buffer that the C library chooses for a file whose preferred
/// block size is `block_size`, or `None` if the file isn't open.
///
/// Like glibc, the preferred block size is used if it is smaller than `BUFSIZ`; musl always
/// uses `BUFSIZ`, and the other C libraries use the preferred block size if there is one.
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

/// Returns the preferred block size of the file open as standard output, or `None` if
/// `fstat()` fails.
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

    /// Test that only full blocks followed by more output are written if the output isn't
    /// buffered by lines.
    #[test]
    fn full_blocks_are_complete() {
        assert_eq!(output(false, b"").complete_len(4), 0);
        assert_eq!(output(false, b"a\nb").complete_len(4), 0);
        assert_eq!(output(false, b"abcd").complete_len(4), 0);
        assert_eq!(output(false, b"abcde").complete_len(4), 4);
        assert_eq!(output(false, b"abcdefgh").complete_len(4), 4);
        assert_eq!(output(false, b"a\nbcdefghi").complete_len(4), 8);
    }

    /// Test that all full blocks are written if upstream writes pieces of `BUFSIZ` bytes that
    /// aren't smaller than the buffer, and otherwise those followed by more output.
    #[test]
    fn full_blocks_are_complete_with_bufsiz_writes() {
        let bufsiz = libc::BUFSIZ as usize;
        let mut stdout = output(false, &vec![b'a'; 2 * bufsiz]);
        stdout.bufsiz_writes = true;
        assert_eq!(stdout.complete_len(bufsiz), 2 * bufsiz);
        assert_eq!(stdout.complete_len(bufsiz / 2), 2 * bufsiz);
        assert_eq!(stdout.complete_len(2 * bufsiz), 0);
    }

    /// Test that the complete lines are written if the output is buffered by lines, and full
    /// blocks too.
    #[test]
    fn lines_are_complete_if_line_buffered() {
        assert_eq!(output(true, b"abc").complete_len(4), 0);
        assert_eq!(output(true, b"a\nb").complete_len(4), 2);
        assert_eq!(output(true, b"abcd").complete_len(4), 0);
        assert_eq!(output(true, b"abcdef").complete_len(4), 4);
        assert_eq!(output(true, b"abcde\nf").complete_len(4), 6);
    }

    /// Test that the buffer has the preferred block size of the file like with the C library.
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
