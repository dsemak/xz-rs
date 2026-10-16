//! Shared encoder state machine used by sync and async pipelines.

use std::io;
use std::num::NonZeroU64;

use lzma_safe::Action;

use crate::buffer::Buffer;
use crate::config::StreamSummary;
use crate::error::{Error, Result};
use crate::options::{AbortCheck, BuiltEncoder, CompressionOptions};

/// Error of a read of the input that timed out so that the encoder flushes, see
/// [`CompressionOptions::with_flush_on_timeout`].
///
/// A reader signals the timeout with the [`io::Error`] returned by [`FlushTimeout::error`].
/// Other errors of kind [`io::ErrorKind::TimedOut`], such as one reported by the operating
/// system, fail compression like any other read error.
#[derive(Debug)]
pub struct FlushTimeout;

impl FlushTimeout {
    /// Returns the error that a read returns when it times out to make the encoder flush.
    pub fn error() -> io::Error {
        io::Error::new(io::ErrorKind::TimedOut, FlushTimeout)
    }

    /// Returns `true` if `err` was returned by [`Self::error`].
    pub(crate) fn is(err: &io::Error) -> bool {
        err.kind() == io::ErrorKind::TimedOut
            && err
                .get_ref()
                .is_some_and(|inner| inner.is::<FlushTimeout>())
    }
}

impl std::fmt::Display for FlushTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("reading timed out to flush the encoder")
    }
}

impl std::error::Error for FlushTimeout {}

/// Tracks where the Blocks of `.xz` output end, like upstream `xz` does with
/// `--block-size` and `--block-list`.
///
/// The multi-threaded encoder splits its input into Blocks of the Block size by itself, so
/// only the Block list is followed with it. The single-threaded encoder starts a new Block
/// after every Block size bytes, also splitting larger Blocks of the list.
#[derive(Debug)]
struct BlockSplitter {
    /// Block size of the single-threaded encoder, or `None` if Blocks aren't split by size
    block_size: Option<u64>,
    /// Sizes of the Blocks given with the Block list, where `u64::MAX` means the rest of the
    /// input
    list: Vec<u64>,
    /// Position of the current Block in `list`
    list_pos: usize,
    /// Input left to read into the current Block, or `u64::MAX` if it doesn't end
    remaining: u64,
    /// Input left of the current Block of the list after the current split of it
    next_remaining: u64,
}

impl Default for BlockSplitter {
    /// Returns a splitter that puts all input into one Block.
    fn default() -> Self {
        Self::new(None, &[], false)
    }
}

impl BlockSplitter {
    /// Creates the splitter for the given Block size and list of the `.xz` encoder, which is
    /// the multi-threaded one if `multithreaded`.
    fn new(block_size: Option<NonZeroU64>, list: &[NonZeroU64], multithreaded: bool) -> Self {
        let block_size = block_size.filter(|_| !multithreaded).map(NonZeroU64::get);
        let mut splitter = Self {
            block_size,
            list: list.iter().map(|size| size.get()).collect(),
            list_pos: 0,
            remaining: block_size.unwrap_or(u64::MAX),
            next_remaining: 0,
        };
        if let Some(&first) = splitter.list.first() {
            if splitter.remaining < first {
                splitter.next_remaining = first - splitter.remaining;
            } else {
                splitter.remaining = first;
            }
        }
        splitter
    }

    /// Returns how many of the `capacity` bytes of the read buffer may be filled without
    /// reading past the end of the current Block.
    fn read_limit(&self, capacity: usize) -> usize {
        usize::try_from(self.remaining).map_or(capacity, |remaining| remaining.min(capacity))
    }

    /// Records that `read` bytes have been read into the current Block, which must not be
    /// more than [`Self::read_limit`] allows.
    ///
    /// # Returns
    ///
    /// `true` if the current Block is full and must be finished.
    fn consume(&mut self, read: usize) -> bool {
        if self.remaining == u64::MAX {
            return false;
        }
        self.remaining -= read as u64;
        self.remaining == 0
    }

    /// Starts the next Block once the current one has been finished.
    fn start_next_block(&mut self) {
        if self.next_remaining > 0 {
            // Continue splitting the current Block of the list, which is done only with a
            // Block size.
            let block_size = self.block_size.unwrap_or(u64::MAX);
            self.remaining = self.next_remaining.min(block_size);
            self.next_remaining -= self.remaining;
            return;
        }

        if self.list.is_empty() {
            self.remaining = self.block_size.unwrap_or(u64::MAX);
            return;
        }

        // Once the list has been used up, its last size is used for the rest of the Blocks.
        if self.list_pos + 1 < self.list.len() {
            self.list_pos += 1;
        }
        self.remaining = self.list[self.list_pos];
        if let Some(block_size) = self.block_size {
            if self.remaining > block_size {
                self.next_remaining = self.remaining - block_size;
                self.remaining = block_size;
            }
        }
    }
}

/// Describes what the wrapper should do after advancing the encoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncodeAction {
    /// Advance the encoder again.
    Continue,
    /// Fill [`EncoderSession::read_buffer_mut`] and commit it with
    /// [`EncoderSession::commit_read`].
    Read,
    /// The encoder has been flushed: flush the writer once the output of this step has been
    /// written, so that all input read so far can be decompressed, and advance the encoder
    /// again.
    Flushed,
    /// The encoder has written the whole stream.
    Finished,
}

/// Result of one encoder state-machine step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EncodeOutcome {
    /// Bytes written into the output buffer by this step.
    pub written: usize,
    /// What the wrapper should do next.
    pub action: EncodeAction,
}

impl EncodeOutcome {
    fn new(written: usize, action: EncodeAction) -> Self {
        Self { written, action }
    }
}

/// Shared encoder session state.
pub struct EncoderSession {
    encoder: BuiltEncoder,
    abort_check: Option<AbortCheck>,
    input: Buffer,
    output: Buffer,
    pending_len: usize,
    consumed: usize,
    finishing: bool,
    /// Flushing action to complete before reading more input, if any
    flushing: Option<Action>,
    blocks: BlockSplitter,
    flush_on_timeout: bool,
    total_in: u64,
    total_out: u64,
}

impl EncoderSession {
    /// Creates a new encoder session with allocated input/output buffers.
    ///
    /// # Errors
    ///
    /// Returns an error if the encoder cannot be built from `options` or the buffers cannot
    /// be allocated.
    pub fn new(options: &CompressionOptions) -> Result<Self> {
        let encoder = options.build_encoder()?;
        let (block_size, block_list) = options.block_sizes();
        let blocks = match encoder {
            BuiltEncoder::Xz { multithreaded, .. } => {
                BlockSplitter::new(block_size, block_list, multithreaded)
            }
            BuiltEncoder::Lzma(_) | BuiltEncoder::Raw(_) => BlockSplitter::default(),
        };
        Ok(Self {
            encoder,
            abort_check: options.abort_check(),
            input: Buffer::new(options.input_capacity())?,
            output: Buffer::new(options.output_capacity())?,
            pending_len: 0,
            consumed: 0,
            finishing: false,
            flushing: None,
            blocks,
            flush_on_timeout: options.flushes_on_timeout(),
            total_in: 0,
            total_out: 0,
        })
    }

    /// Advances the encoder by one call, asking for more input only once all pending input
    /// has been consumed.
    ///
    /// A call that makes no progress is retried instead of being taken as a request for
    /// more input or as the end of the stream: the multithreaded encoder returns without
    /// progress whenever its timeout expires (liblzma reports `LZMA_TIMED_OUT` as
    /// `LZMA_OK`). Any other stall makes liblzma fail with `LZMA_BUF_ERROR` on the second
    /// consecutive call without progress, which ends the retries with an error.
    ///
    /// While a Block is finished or the encoder is flushed, the encoder is advanced with the
    /// flushing action until it has been completed.
    ///
    /// The abort check of the options is called before each call, so that waiting for the
    /// multithreaded encoder ends with the next timeout once it asks to stop.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Aborted`] if the abort check asks to stop, or the backend error
    /// reported by the encoder.
    pub fn run(&mut self) -> Result<EncodeOutcome> {
        if self
            .abort_check
            .as_ref()
            .is_some_and(AbortCheck::is_requested)
        {
            return Err(Error::Aborted);
        }

        let action = if self.finishing {
            Action::Finish
        } else if let Some(flushing) = self.flushing {
            flushing
        } else if self.consumed < self.pending_len {
            Action::Run
        } else {
            return Ok(EncodeOutcome::new(0, EncodeAction::Read));
        };

        let input = &self.input[self.consumed..self.pending_len];
        let progress = self.encoder.process(input, &mut self.output, action)?;
        self.consumed += progress.bytes_read;
        self.total_in += progress.bytes_read as u64;

        let next = match action {
            _ if self.encoder.is_finished() => EncodeAction::Finished,
            Action::SyncFlush if progress.completed => {
                self.flushing = None;
                EncodeAction::Flushed
            }
            Action::FullBarrier if progress.completed => {
                self.flushing = None;
                self.blocks.start_next_block();
                EncodeAction::Continue
            }
            _ => EncodeAction::Continue,
        };
        Ok(EncodeOutcome::new(progress.bytes_written, next))
    }

    /// Returns the buffer that the next read should fill.
    ///
    /// It never extends past the end of the current Block, so that the Block can be
    /// finished once the input read into it has been compressed.
    pub fn read_buffer_mut(&mut self) -> &mut [u8] {
        let len = self.blocks.read_limit(self.input.len());
        &mut self.input[..len]
    }

    /// Commits the result of reading into [`Self::read_buffer_mut`].
    ///
    /// The number of bytes read is passed on to the encoder; zero means end of input, after
    /// which the encoder finishes the stream. If the read has filled the current Block, the
    /// Block is finished once these bytes have been compressed.
    ///
    /// If flushing on timeout is enabled (see
    /// [`CompressionOptions::with_flush_on_timeout`]), a read that failed with the error of
    /// [`FlushTimeout`] makes the encoder flush instead.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Read`] with the error of a failed read that doesn't flush.
    pub fn commit_read(&mut self, read: io::Result<usize>) -> Result<()> {
        match read {
            Ok(0) => self.finishing = true,
            Ok(read) => {
                self.pending_len = read;
                self.consumed = 0;
                if self.blocks.consume(read) {
                    self.flushing = Some(Action::FullBarrier);
                }
            }
            Err(err) if self.flush_on_timeout && FlushTimeout::is(&err) => {
                self.flushing = Some(Action::SyncFlush);
            }
            Err(err) => return Err(Error::Read(err)),
        }
        Ok(())
    }

    /// Returns the output bytes produced by the last encoder step.
    pub fn output_chunk(&self, written: usize) -> &[u8] {
        &self.output[..written]
    }

    /// Records bytes successfully written by the wrapper.
    pub fn record_output(&mut self, written: usize) {
        self.total_out += written as u64;
    }

    /// Builds the final stream summary.
    pub fn summary(&self) -> StreamSummary {
        StreamSummary::new(self.total_in, self.total_out)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use super::BlockSplitter;

    /// Returns the sizes of the Blocks that `splitter` makes of `total` bytes of input read
    /// in reads as large as it allows.
    fn split(mut splitter: BlockSplitter, total: u64) -> Vec<u64> {
        const CAPACITY: usize = 4096;

        let mut blocks = Vec::new();
        let mut current = 0;
        let mut left = total;
        while left > 0 {
            let read = splitter.read_limit(CAPACITY).min(left as usize);
            current += read as u64;
            left -= read as u64;
            if splitter.consume(read) {
                blocks.push(current);
                current = 0;
                splitter.start_next_block();
            }
        }
        if current > 0 {
            blocks.push(current);
        }
        blocks
    }

    /// Converts `sizes` into a Block list.
    fn list(sizes: &[u64]) -> Vec<NonZeroU64> {
        sizes
            .iter()
            .map(|&size| NonZeroU64::new(size).unwrap())
            .collect()
    }

    /// Test that all input goes into one Block without a Block size or list.
    #[test]
    fn default_makes_one_block() {
        assert_eq!(split(BlockSplitter::default(), 10_000), [10_000]);
    }

    /// Test that the single-threaded encoder starts a new Block after every Block size, while
    /// the multi-threaded one splits its input by itself.
    #[test]
    fn block_size_splits_single_threaded_input() {
        let block_size = NonZeroU64::new(3000);
        let splitter = BlockSplitter::new(block_size, &[], false);
        assert_eq!(split(splitter, 10_000), [3000, 3000, 3000, 1000]);

        let splitter = BlockSplitter::new(block_size, &[], true);
        assert_eq!(split(splitter, 10_000), [10_000]);
    }

    /// Test that the Block list is followed in turn and its last size is repeated, and that
    /// the largest size means the rest of the input.
    #[test]
    fn block_list_repeats_last_size() {
        for multithreaded in [false, true] {
            let splitter = BlockSplitter::new(None, &list(&[1000, 2500]), multithreaded);
            assert_eq!(split(splitter, 10_000), [1000, 2500, 2500, 2500, 1500]);

            let splitter = BlockSplitter::new(None, &list(&[1000, u64::MAX]), multithreaded);
            assert_eq!(split(splitter, 10_000), [1000, 9000]);
        }
    }

    /// Test that the single-threaded encoder splits Blocks of the list that are larger than
    /// the Block size, like upstream `split_block()` does.
    #[test]
    fn block_size_splits_larger_blocks_of_list() {
        let block_size = NonZeroU64::new(2000);
        let sizes = list(&[1000, 4500, u64::MAX]);
        let splitter = BlockSplitter::new(block_size, &sizes, false);
        assert_eq!(
            split(splitter, 10_000),
            [1000, 2000, 2000, 500, 2000, 2000, 500]
        );

        let splitter = BlockSplitter::new(block_size, &list(&[5000]), false);
        assert_eq!(
            split(splitter, 12_000),
            [2000, 2000, 1000, 2000, 2000, 1000, 2000]
        );

        let splitter = BlockSplitter::new(block_size, &sizes, true);
        assert_eq!(split(splitter, 10_000), [1000, 4500, 4500]);
    }
}
