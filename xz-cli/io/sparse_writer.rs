//! Sparse output writer implementation.

use std::fmt;
use std::fs::File;
use std::io;
use std::io::{Seek, SeekFrom, Write};

/// The size of the blocks of the output that are turned into holes if they contain only
/// zeros, which is the size of the I/O buffer of upstream `xz` (`IO_BUFFER_SIZE`).
const BLOCK_SIZE: usize = 8192;

/// The largest hole that is left pending. Like upstream, a block of zeros that would make
/// the pending hole larger is written as it is, so that seeking over the hole cannot
/// overflow `off_t`.
#[cfg(unix)]
const MAX_PENDING_HOLE: u64 = 1 << (std::mem::size_of::<libc::off_t>() * 8 - 2);

/// The largest hole that is left pending. Like upstream, a block of zeros that would make
/// the pending hole larger is written as it is, so that seeking over the hole cannot
/// overflow the 64-bit file offset.
#[cfg(not(unix))]
const MAX_PENDING_HOLE: u64 = 1 << (u64::BITS - 2);

/// Zeros that are written as they are.
const ZEROS: [u8; BLOCK_SIZE] = [0; BLOCK_SIZE];

/// The error of a [`SparseFileWriter`] whose seek over a hole has failed, which upstream
/// `xz` reports as "Seeking failed when trying to create a sparse file" instead of as a write
/// error.
///
/// The writer returns it wrapped into an [`io::Error`] of the same kind as the error from
/// seeking, from which [`io::Error::downcast`] takes it back.
#[derive(Debug)]
pub(crate) struct SeekError(io::Error);

impl SeekError {
    /// Wraps `source`, the error from seeking, into an [`io::Error`].
    pub(crate) fn wrap(source: io::Error) -> io::Error {
        io::Error::new(source.kind(), Self(source))
    }

    /// Returns the error from seeking if `err` is a [`SeekError`].
    pub(crate) fn inner_of(err: &io::Error) -> Option<&io::Error> {
        err.get_ref()
            .and_then(|inner| inner.downcast_ref::<Self>())
            .map(|seek| &seek.0)
    }

    /// Returns the error from seeking.
    pub(crate) fn into_inner(self) -> io::Error {
        self.0
    }
}

impl fmt::Display for SeekError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The error is transparent: it is displayed as the error from seeking, so its source is
/// that error's source, which keeps a reporter that walks the chain from repeating the text.
impl std::error::Error for SeekError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

/// A writer that creates sparse files by turning blocks of zeros into holes.
///
/// This mimics upstream `xz`, which does this when decompressing to a regular file: the
/// output is divided into blocks of [`BLOCK_SIZE`] bytes from its start, and each block that
/// contains only zeros is skipped over by seeking, except the last block if it is incomplete.
/// The other blocks are written as they are. Since the output is written at the position of
/// `inner` and seeking is relative to it, the output can be appended to existing data.
///
/// The data of each write reaches the output before the write returns, except for the zeros
/// at its end that may still become a hole. Once all data has been
/// written, [`Write::flush`] must be called to write out the zeros that are still pending,
/// which makes the output as long as the data written to it (see also
/// [`Self::write_incomplete_block`]). If seeking over a hole fails, the error returned is a
/// [`SeekError`].
pub(crate) struct SparseFileWriter<W = File> {
    inner: W,
    /// The number of bytes written to this writer
    position: u64,
    /// The number of zeros at the end of the data written that haven't been written out
    pending_zeros: u64,
}

impl<W: Write + Seek> SparseFileWriter<W> {
    /// Creates a sparse writer that writes to `inner` at its current position.
    pub(crate) fn new(inner: W) -> Self {
        Self {
            inner,
            position: 0,
            pending_zeros: 0,
        }
    }

    /// Finishes the output and returns the underlying writer.
    ///
    /// The zeros that are still pending are written out (see [`Write::flush`]).
    ///
    /// # Errors
    ///
    /// Returns an error if seeking or writing fails.
    pub(crate) fn into_inner(mut self) -> io::Result<W> {
        self.flush()?;
        Ok(self.inner)
    }

    /// Writes out the pending zeros of the incomplete block at the end of the data written so
    /// far, if any, like upstream `xz` writes the data it has decoded before decoding fails.
    ///
    /// Unlike [`Write::flush`], a hole at the end is left out of the output, as upstream
    /// does.
    ///
    /// # Errors
    ///
    /// Returns an error if seeking or writing fails.
    pub(crate) fn write_incomplete_block(&mut self) -> io::Result<()> {
        let in_block = self.pending_zeros_in_block();
        if in_block > 0 {
            self.write_pending_zeros(in_block)?;
        }
        Ok(())
    }

    /// Closes the output without writing out the zeros that are still pending.
    pub(crate) fn discard(self) {
        drop(self.inner);
    }

    /// Returns the underlying writer.
    #[cfg(test)]
    pub(crate) fn get_mut(&mut self) -> &mut W {
        &mut self.inner
    }

    /// Returns the number of bytes of the block at the end of the data written so far.
    fn block_len(&self) -> usize {
        // The remainder is smaller than `BLOCK_SIZE`.
        (self.position % BLOCK_SIZE as u64) as usize
    }

    /// Returns the number of pending zeros in the block at the end of the data written so
    /// far.
    fn pending_zeros_in_block(&self) -> usize {
        // The result is at most the length of the block.
        self.pending_zeros.min(self.block_len() as u64) as usize
    }

    /// Writes out the pending zeros, the last `in_block` of which belong to the current
    /// block (at most [`BLOCK_SIZE`]), after seeking over those before them, which are a
    /// hole of complete blocks.
    fn write_pending_zeros(&mut self, in_block: usize) -> io::Result<()> {
        let hole = self.pending_zeros - in_block as u64;
        self.pending_zeros = 0;
        self.skip(hole)?;
        self.inner.write_all(&ZEROS[..in_block])
    }

    /// Seeks forward over a hole of `len` bytes.
    ///
    /// # Errors
    ///
    /// Returns a [`SeekError`] if seeking fails.
    fn skip(&mut self, len: u64) -> io::Result<()> {
        if len > 0 {
            // The hole is at most a block larger than `MAX_PENDING_HOLE`, so it fits in `i64`.
            // If it didn't, seeking would fail like `lseek()` with `EOVERFLOW` in upstream.
            let offset = i64::try_from(len)
                .map_err(io::Error::other)
                .map_err(SeekError::wrap)?;
            self.inner
                .seek(SeekFrom::Current(offset))
                .map_err(SeekError::wrap)?;
        }
        Ok(())
    }

    /// Writes `data`, which doesn't extend past the end of the current block.
    fn write_in_block(&mut self, data: &[u8]) -> io::Result<()> {
        let len = data.len() as u64;
        if data.iter().all(|&byte| byte == 0) {
            self.pending_zeros += len;
            self.position += len;
            // A complete block is turned into a hole only if all of it is pending zeros and
            // the hole before it isn't too large already.
            if self.block_len() == 0
                && (self.pending_zeros < BLOCK_SIZE as u64
                    || self.pending_zeros - BLOCK_SIZE as u64 >= MAX_PENDING_HOLE)
            {
                // The result is at most `BLOCK_SIZE`.
                let in_block = self.pending_zeros.min(BLOCK_SIZE as u64) as usize;
                self.write_pending_zeros(in_block)?;
            }
            return Ok(());
        }

        self.write_pending_zeros(self.pending_zeros_in_block())?;
        self.inner.write_all(data)?;
        self.position += len;
        Ok(())
    }
}

impl<W: Write + Seek> Write for SparseFileWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // We always consume the whole buffer or return an error.
        self.write_all(buf)?;
        Ok(buf.len())
    }

    fn write_all(&mut self, mut buf: &[u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let block_left = BLOCK_SIZE - self.block_len();
            let (data, rest) = buf.split_at(buf.len().min(block_left));
            self.write_in_block(data)?;
            buf = rest;
        }
        Ok(())
    }

    /// Writes out the zeros that are still pending, like upstream `xz` does when it closes
    /// the output: the zeros of an incomplete last block are written as they are, and a
    /// hole at the end is created by seeking over all but its last byte, which is written.
    ///
    /// Like upstream, the length of the output isn't set with `ftruncate()`, which doesn't
    /// work on all file systems and would cut data that follows the output.
    fn flush(&mut self) -> io::Result<()> {
        if self.pending_zeros > 0 {
            let in_block = self.pending_zeros_in_block();
            if in_block == 0 {
                let hole = self.pending_zeros - 1;
                self.pending_zeros = 0;
                self.skip(hole)?;
                self.inner.write_all(&ZEROS[..1])?;
            } else {
                self.write_pending_zeros(in_block)?;
            }
        }
        self.inner.flush()
    }
}
