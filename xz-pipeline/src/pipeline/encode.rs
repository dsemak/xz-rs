//! Shared encoder state machine used by sync and async pipelines.

use std::io;
use std::num::NonZeroU64;

use lzma_safe::Action;

use crate::buffer::Buffer;
use crate::config::StreamSummary;
use crate::error::{Error, Result};
use crate::options::{AbortCheck, BlockListEntry, BuiltEncoder, CompressionOptions};

/// Read error that asks the encoder to flush (see
/// [`CompressionOptions::with_flush_on_timeout`]).
///
/// A reader signals it by returning [`FlushTimeout::error`]. Other
/// [`io::ErrorKind::TimedOut`] errors, e.g. from the OS, fail compression like any other
/// read error.
#[derive(Debug)]
pub struct FlushTimeout;

impl FlushTimeout {
    /// Returns the error a read should return to make the encoder flush.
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

/// Tracks where `.xz` Blocks end and which filter chain they use (`--block-size` and
/// `--block-list` of `xz`).
///
/// The multi-threaded encoder splits input by the Block size itself, so only the Block list
/// is followed for it. With the single-threaded encoder a new Block starts every Block size
/// bytes, which also splits larger Blocks of the list; the parts keep the Block's chain.
#[derive(Debug)]
struct BlockSplitter {
    /// Block size of the single-threaded encoder, or `None` if Blocks aren't split by size
    block_size: Option<u64>,
    /// Sizes of the Blocks given with the Block list, where `u64::MAX` means the rest of the
    /// input
    list: Vec<u64>,
    /// Numbers of the filter chains of the Blocks given with the Block list
    chains: Vec<u32>,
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
    /// Creates a splitter for the given Block size and list.
    fn new(block_size: Option<NonZeroU64>, list: &[BlockListEntry], multithreaded: bool) -> Self {
        let block_size = block_size.filter(|_| !multithreaded).map(NonZeroU64::get);
        let mut splitter = Self {
            block_size,
            list: list.iter().map(|entry| entry.size.get()).collect(),
            chains: list.iter().map(|entry| entry.chain).collect(),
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

    /// Returns how much of a `capacity`-byte read buffer may be filled without crossing the
    /// end of the current Block.
    fn read_limit(&self, capacity: usize) -> usize {
        usize::try_from(self.remaining).map_or(capacity, |remaining| remaining.min(capacity))
    }

    /// Records `read` bytes (at most [`Self::read_limit`]) read into the current Block.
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

    /// Starts the next Block after the current one has been finished.
    ///
    /// # Returns
    ///
    /// The filter chain of the new Block if it differs from the previous one.
    fn start_next_block(&mut self) -> Option<u32> {
        if self.next_remaining > 0 {
            // Only a Block size splits a Block of the list.
            let block_size = self.block_size.unwrap_or(u64::MAX);
            self.remaining = self.next_remaining.min(block_size);
            self.next_remaining -= self.remaining;
            return None;
        }

        if self.list.is_empty() {
            self.remaining = self.block_size.unwrap_or(u64::MAX);
            return None;
        }

        // Once the list is used up, its last entry applies to the remaining Blocks.
        let previous_chain = self.chains[self.list_pos];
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
        let chain = self.chains[self.list_pos];
        (chain != previous_chain).then_some(chain)
    }
}

/// What the caller should do after advancing the encoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncodeAction {
    /// Advance the encoder again.
    Continue,
    /// Fill [`EncoderSession::read_buffer_mut`] and commit it with
    /// [`EncoderSession::commit_read`].
    Read,
    /// The encoder has flushed: write the returned output, flush the writer so that all
    /// input so far can be decompressed, and advance the encoder again.
    Flushed,
    /// The encoder has written the whole stream.
    Finished,
}

/// Result of one encoder step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EncodeOutcome {
    /// Bytes of output at the start of the output buffer (see
    /// [`EncoderSession::output_chunk`]).
    pub written: usize,
    /// What the wrapper should do next.
    pub action: EncodeAction,
}

impl EncodeOutcome {
    fn new(written: usize, action: EncodeAction) -> Self {
        Self { written, action }
    }
}

/// Encoder state machine shared by the sync and async pipelines.
pub struct EncoderSession {
    encoder: BuiltEncoder,
    abort_check: Option<AbortCheck>,
    input: Buffer,
    output: Buffer,
    /// Bytes at the start of `output` not yet recorded with [`Self::record_output`].
    buffered: usize,
    pending_len: usize,
    consumed: usize,
    finishing: bool,
    /// Flushing action to complete before reading more input, if any
    flushing: Option<Action>,
    blocks: BlockSplitter,
    flush_on_timeout: bool,
    total_in: u64,
    total_out: u64,
    /// Error to return from the next [`Self::run`], deferred so that the output collected
    /// before it is handed out first.
    pending_error: Option<Error>,
}

impl EncoderSession {
    /// Builds the encoder and allocates its buffers.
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
            buffered: 0,
            pending_len: 0,
            consumed: 0,
            finishing: false,
            flushing: None,
            blocks,
            flush_on_timeout: options.flushes_on_timeout(),
            total_in: 0,
            total_out: 0,
            pending_error: None,
        })
    }

    /// Advances the encoder by one call, asking for input only once the pending input has
    /// been consumed.
    ///
    /// Output is collected in the output buffer and returned only when it is full, the
    /// encoder has flushed or the stream is finished. It must be recorded with
    /// [`Self::record_output`] before the next call.
    ///
    /// A call without progress is retried rather than taken as a request for input or the
    /// end of the stream: the multi-threaded encoder returns without progress whenever its
    /// timeout expires. Any other stall makes liblzma return `LZMA_BUF_ERROR` on the second
    /// such call, which ends the retries.
    ///
    /// The abort check runs before each call, so waiting for the multi-threaded encoder
    /// stops at its next timeout.
    ///
    /// When the encoder fails, the output collected so far (including what the failing call
    /// produced, e.g. a Stream Header) is returned first and the error on the next call, so
    /// the output matches `xz`. A failed filter chain change is returned at once, as `xz`
    /// exits without writing its output buffer then.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Aborted`] if the abort check asks to stop,
    /// [`Error::FilterChainChange`] if the encoder can't change to the filter chain of the
    /// next Block, or the backend error reported by the encoder.
    pub fn run(&mut self) -> Result<EncodeOutcome> {
        if let Some(err) = self.pending_error.take() {
            return Err(err);
        }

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
        let output = &mut self.output[self.buffered..];
        let progress = match self.encoder.process(input, output, action) {
            Ok(progress) => progress,
            Err(failure) => {
                self.buffered += failure.bytes_written;
                self.consumed += failure.bytes_read;
                self.total_in += failure.bytes_read as u64;
                return self.fail_after_output(Error::Backend(failure.error));
            }
        };
        self.buffered += progress.bytes_written;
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
                if let Some(chain) = self.blocks.start_next_block() {
                    if let Err(err) = self.encoder.change_chain(chain) {
                        // `xz` still writes a full output buffer before reporting this
                        // error, but not a partial one.
                        if self.buffered == self.output.len() {
                            self.pending_error = Some(err);
                            return Ok(EncodeOutcome::new(self.buffered, EncodeAction::Continue));
                        }
                        return Err(err);
                    }
                }
                EncodeAction::Continue
            }
            _ => EncodeAction::Continue,
        };
        let returned = match next {
            EncodeAction::Flushed | EncodeAction::Finished => self.buffered,
            _ if self.buffered == self.output.len() => self.buffered,
            _ => 0,
        };
        Ok(EncodeOutcome::new(returned, next))
    }

    /// Returns the collected output, if any, and defers `err` to the next [`Self::run`];
    /// otherwise fails with `err` right away.
    fn fail_after_output(&mut self, err: Error) -> Result<EncodeOutcome> {
        if self.buffered == 0 {
            return Err(err);
        }
        self.pending_error = Some(err);
        Ok(EncodeOutcome::new(self.buffered, EncodeAction::Continue))
    }

    /// Returns the buffer the next read should fill. It ends at the end of the current
    /// Block, so the Block can be finished right after its input is compressed.
    pub fn read_buffer_mut(&mut self) -> &mut [u8] {
        let len = self.blocks.read_limit(self.input.len());
        &mut self.input[..len]
    }

    /// Commits the result of reading into [`Self::read_buffer_mut`].
    ///
    /// Zero bytes means end of input and finishes the stream. A read that fills the current
    /// Block finishes it once compressed. With flushing on timeout enabled, a
    /// [`FlushTimeout`] error makes the encoder flush.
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

    /// Returns the first `written` bytes of the output buffer.
    pub fn output_chunk(&self, written: usize) -> &[u8] {
        &self.output[..written]
    }

    /// Records that the caller has written `written` bytes of the returned output.
    pub fn record_output(&mut self, written: usize) {
        self.total_out += written as u64;
        self.buffered = self.buffered.saturating_sub(written);
    }

    /// Returns the bytes read and the output recorded so far.
    pub fn summary(&self) -> StreamSummary {
        StreamSummary::new(self.total_in, self.total_out)
    }

    /// Returns the input processed and output produced so far, for a progress indicator.
    ///
    /// Unlike [`Self::summary`], this includes unrecorded output and, with the
    /// multi-threaded encoder, the work still inside its threads.
    pub fn progress(&mut self) -> StreamSummary {
        let (progress_in, unreturned_out) = self.encoder.progress();
        StreamSummary::new(
            progress_in,
            self.total_out + self.buffered as u64 + unreturned_out,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use super::{BlockListEntry, BlockSplitter};

    /// Returns the Block sizes `splitter` makes of `total` bytes read in the largest reads it
    /// allows, each with the filter chain changed to for the Block, if any.
    fn split_with_chains(mut splitter: BlockSplitter, total: u64) -> Vec<(u64, Option<u32>)> {
        const CAPACITY: usize = 4096;

        let mut blocks = Vec::new();
        let mut current = 0;
        let mut chain = None;
        let mut left = total;
        while left > 0 {
            let read = splitter.read_limit(CAPACITY).min(left as usize);
            current += read as u64;
            left -= read as u64;
            if splitter.consume(read) {
                blocks.push((current, chain));
                current = 0;
                chain = splitter.start_next_block();
            }
        }
        if current > 0 {
            blocks.push((current, chain));
        }
        blocks
    }

    /// Returns the Block sizes of [`split_with_chains`].
    fn split(splitter: BlockSplitter, total: u64) -> Vec<u64> {
        split_with_chains(splitter, total)
            .into_iter()
            .map(|(size, _)| size)
            .collect()
    }

    /// Converts `blocks` of sizes and filter chain numbers into a Block list.
    fn chain_list(blocks: &[(u64, u32)]) -> Vec<BlockListEntry> {
        blocks
            .iter()
            .map(|&(size, chain)| BlockListEntry {
                chain,
                size: NonZeroU64::new(size).unwrap(),
            })
            .collect()
    }

    /// Converts `sizes` into a Block list using the default filter chain.
    fn list(sizes: &[u64]) -> Vec<BlockListEntry> {
        let blocks: Vec<_> = sizes.iter().map(|&size| (size, 0)).collect();
        chain_list(&blocks)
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

    /// Test that the single-threaded encoder splits Blocks of the list larger than the Block
    /// size.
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

    /// Test that the filter chain changes only when a Block of the list uses a different
    /// chain than the previous one, not between parts of a split Block or after the list
    /// is used up.
    #[test]
    fn block_list_changes_filter_chains() {
        let blocks = chain_list(&[(1000, 1), (1000, 1), (4500, 2), (1000, 0)]);
        let splitter = BlockSplitter::new(NonZeroU64::new(2000), &blocks, false);
        assert_eq!(
            split_with_chains(splitter, 10_000),
            [
                (1000, None),
                (1000, None),
                (2000, Some(2)),
                (2000, None),
                (500, None),
                (1000, Some(0)),
                (1000, None),
                (1000, None),
                (500, None),
            ]
        );
    }
}
