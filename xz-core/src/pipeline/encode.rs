//! Shared encoder state machine used by sync and async pipelines.

use std::io;
use std::num::NonZeroU64;

use lzma_safe::Action;

use crate::buffer::Buffer;
use crate::config::StreamSummary;
use crate::error::{Error, Result};
use crate::options::{AbortCheck, BlockListEntry, BuiltEncoder, CompressionOptions};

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

/// Tracks where the Blocks of `.xz` output end and which filter chain they use, like
/// upstream `xz` does with `--block-size` and `--block-list`.
///
/// The multi-threaded encoder splits its input into Blocks of the Block size by itself, so
/// only the Block list is followed with it. The single-threaded encoder starts a new Block
/// after every Block size bytes, also splitting larger Blocks of the list, whose parts use the
/// filter chain of the Block.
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
    /// Creates the splitter for the given Block size and list of the `.xz` encoder, which is
    /// the multi-threaded one if `multithreaded`.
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
    ///
    /// # Returns
    ///
    /// The number of the filter chain of the new Block if it differs from that of the
    /// finished one.
    fn start_next_block(&mut self) -> Option<u32> {
        if self.next_remaining > 0 {
            // Continue splitting the current Block of the list, which is done only with a
            // Block size.
            let block_size = self.block_size.unwrap_or(u64::MAX);
            self.remaining = self.next_remaining.min(block_size);
            self.next_remaining -= self.remaining;
            return None;
        }

        if self.list.is_empty() {
            self.remaining = self.block_size.unwrap_or(u64::MAX);
            return None;
        }

        // Once the list has been used up, its last size and chain are used for the rest of
        // the Blocks.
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

/// Describes what the wrapper should do after advancing the encoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncodeAction {
    /// Advance the encoder again.
    Continue,
    /// Fill [`EncoderSession::read_buffer_mut`] and commit it with
    /// [`EncoderSession::commit_read`].
    Read,
    /// The encoder has been flushed: flush the writer once the output returned by this step
    /// has been written, so that all input read so far can be decompressed, and advance the
    /// encoder again.
    Flushed,
    /// The encoder has written the whole stream.
    Finished,
}

/// Result of one encoder state-machine step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EncodeOutcome {
    /// Bytes of output returned by this step, at the start of the output buffer (see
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

/// Shared encoder session state.
pub struct EncoderSession {
    encoder: BuiltEncoder,
    abort_check: Option<AbortCheck>,
    input: Buffer,
    output: Buffer,
    /// Bytes at the start of `output` that the encoder has produced and that haven't been
    /// recorded with [`Self::record_output`] yet.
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
    /// Error of a step after which the output collected in the output buffer is returned,
    /// returned by the next call of [`Self::run`] once that output has been handed to the
    /// caller.
    pending_error: Option<Error>,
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

    /// Advances the encoder by one call, asking for more input only once all pending input
    /// has been consumed.
    ///
    /// Like upstream `xz` does with its output buffer, the output of the calls is collected in
    /// the output buffer, which is returned only once it is full, the encoder has been
    /// flushed or the stream has been finished. The returned output must be recorded with
    /// [`Self::record_output`] before the next call.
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
    /// Like upstream `xz`, which writes out its output buffer even if the encoder fails, a
    /// call that fails returns the output collected in the output buffer, including what the
    /// failing call has produced (e.g. the Stream Header written before the options of the
    /// first Block turn out to be unsupported), and the error is returned by the next call.
    /// Failing to change to the filter chain of the next Block is instead returned right
    /// away, since upstream exits at once then without writing out its output buffer.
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
                        // Like upstream, a full output buffer is still written before the
                        // error is reported, unlike output that doesn't fill the buffer.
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

    /// Fails with `err` after returning the output collected in the output buffer, if any,
    /// in which case `err` is returned by the next call of [`Self::run`].
    fn fail_after_output(&mut self, err: Error) -> Result<EncodeOutcome> {
        if self.buffered == 0 {
            return Err(err);
        }
        self.pending_error = Some(err);
        Ok(EncodeOutcome::new(self.buffered, EncodeAction::Continue))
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

    /// Returns the output bytes returned by the last encoder step.
    pub fn output_chunk(&self, written: usize) -> &[u8] {
        &self.output[..written]
    }

    /// Records the output returned by the last encoder step as written by the wrapper.
    pub fn record_output(&mut self, written: usize) {
        self.total_out += written as u64;
        self.buffered = self.buffered.saturating_sub(written);
    }

    /// Builds the final stream summary.
    pub fn summary(&self) -> StreamSummary {
        StreamSummary::new(self.total_in, self.total_out)
    }

    /// Returns the input the encoder has processed and the output it has produced so far,
    /// like upstream `xz` shows in its progress indicator with `lzma_get_progress()`.
    ///
    /// Unlike [`Self::summary`], this counts the output that hasn't been recorded with
    /// [`Self::record_output`] yet, and with the multi-threaded encoder, the input and output
    /// of its threads, which compress the input after it has been consumed and whose output
    /// is returned after it has been produced.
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

    /// Returns the sizes of the Blocks that `splitter` makes of `total` bytes of input read
    /// in reads as large as it allows, each with the number of the filter chain that the
    /// encoder changes to for the Block, if any.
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

    /// Returns the sizes of the Blocks that `splitter` makes of `total` bytes of input like
    /// [`split_with_chains`].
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

    /// Test that the filter chain is changed when a Block of the list uses a different chain
    /// than the previous one, but not between the parts of a split Block or once the list
    /// has been used up, like upstream `split_block()` does.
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
