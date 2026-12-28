//! Sparse output writer implementation.

use std::fmt;
use std::fs::File;
use std::io;
use std::io::{Seek, SeekFrom, Write};

/// Size of the output blocks that become holes when all zero; matches xz's I/O buffer.
const BLOCK_SIZE: usize = 8192;

/// The largest pending hole. A zero block that would exceed it is written out instead, so
/// seeking over the hole can't overflow `off_t`.
#[cfg(unix)]
const MAX_PENDING_HOLE: u64 = 1 << (std::mem::size_of::<libc::off_t>() * 8 - 2);

/// The largest pending hole. A zero block that would exceed it is written out instead, so
/// seeking over the hole can't overflow the 64-bit file offset.
#[cfg(not(unix))]
const MAX_PENDING_HOLE: u64 = 1 << (u64::BITS - 2);

/// Zeros that are written as they are.
const ZEROS: [u8; BLOCK_SIZE] = [0; BLOCK_SIZE];

/// A failed seek over a hole in [`SparseFileWriter`], reported as "Seeking failed when trying
/// to create a sparse file" rather than as a write error.
///
/// It travels inside an [`io::Error`] of the same kind; [`io::Error::downcast`] recovers it.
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

/// Transparent: it displays as the seek error, so it also reports that error's source to
/// keep chain-walking reporters from printing the text twice.
impl std::error::Error for SeekError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

/// A writer that turns all-zero blocks into holes, as xz does when decompressing to a regular
/// file.
///
/// The output is split into [`BLOCK_SIZE`] blocks from its start; each all-zero block is
/// seeked over, except an incomplete last block. Seeks are relative, so output can be
/// appended to existing data.
///
/// Each write reaches `inner` before returning, except trailing zeros that may still become a
/// hole. Call [`Write::flush`] at the end to write them so the output gets its full length
/// (see also [`Self::write_incomplete_block`]). Seek failures are returned as [`SeekError`].
pub(crate) struct SparseFileWriter<W = File> {
    inner: W,
    /// Bytes written to this writer
    position: u64,
    /// Trailing zeros not yet written to `inner`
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

    /// Flushes pending zeros (see [`Write::flush`]) and returns the underlying writer.
    ///
    /// # Errors
    ///
    /// Returns an error if seeking or writing fails.
    pub(crate) fn into_inner(mut self) -> io::Result<W> {
        self.flush()?;
        Ok(self.inner)
    }

    /// Writes the pending zeros of the incomplete last block, used when decoding fails.
    ///
    /// Unlike [`Write::flush`], a trailing hole is left out of the output.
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

    /// Returns the length of the current (last) block.
    fn block_len(&self) -> usize {
        // The remainder is smaller than `BLOCK_SIZE`.
        (self.position % BLOCK_SIZE as u64) as usize
    }

    /// Returns the number of pending zeros in the current block.
    fn pending_zeros_in_block(&self) -> usize {
        // The result is at most the length of the block.
        self.pending_zeros.min(self.block_len() as u64) as usize
    }

    /// Seeks over the pending whole-block hole, then writes the last `in_block` zeros (at most
    /// [`BLOCK_SIZE`]) of the current block.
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
            // The hole is at most a block over `MAX_PENDING_HOLE`, so this can't fail; if it
            // did, it would surface as a seek error like `EOVERFLOW` from `lseek()`.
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
            // A completed block stays a hole only if it is entirely pending zeros and the
            // hole isn't at its size limit.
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

    /// Writes the pending zeros: an incomplete last block as is, and a trailing hole by
    /// seeking over all but its last byte and writing that byte.
    ///
    /// `ftruncate()` isn't used: it doesn't work on every file system and would cut off data
    /// following the output.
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
