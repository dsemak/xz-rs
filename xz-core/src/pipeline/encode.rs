//! Shared encoder state machine used by sync and async pipelines.

use lzma_safe::Action;

use crate::buffer::Buffer;
use crate::config::StreamSummary;
use crate::error::{Error, Result};
use crate::options::{AbortCheck, BuiltEncoder, CompressionOptions};

/// Describes what the wrapper should do after advancing the encoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncodeAction {
    /// Advance the encoder again.
    Continue,
    /// Fill [`EncoderSession::read_buffer_mut`] and commit it with
    /// [`EncoderSession::commit_read`].
    Read,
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
        Ok(Self {
            encoder,
            abort_check: options.abort_check(),
            input: Buffer::new(options.input_capacity())?,
            output: Buffer::new(options.output_capacity())?,
            pending_len: 0,
            consumed: 0,
            finishing: false,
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
        } else if self.consumed < self.pending_len {
            Action::Run
        } else {
            return Ok(EncodeOutcome::new(0, EncodeAction::Read));
        };

        let input = &self.input[self.consumed..self.pending_len];
        let (used, written) = self.encoder.process(input, &mut self.output, action)?;
        self.consumed += used;
        self.total_in += used as u64;

        let action = if self.encoder.is_finished() {
            EncodeAction::Finished
        } else {
            EncodeAction::Continue
        };
        Ok(EncodeOutcome::new(written, action))
    }

    /// Returns the buffer that the next read should fill.
    pub fn read_buffer_mut(&mut self) -> &mut [u8] {
        &mut self.input
    }

    /// Commits `read` bytes read into [`Self::read_buffer_mut`]; zero means end of input,
    /// after which the encoder finishes the stream.
    pub fn commit_read(&mut self, read: usize) {
        if read == 0 {
            self.finishing = true;
        } else {
            self.pending_len = read;
            self.consumed = 0;
        }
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
