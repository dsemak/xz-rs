//! Shared decoder state machine used by sync and async pipelines.

use std::io::{self, Read};

use lzma_safe::Action;

use crate::buffer::Buffer;
use crate::config::{
    DecodeMode, DecompressionOutcome, DecompressionStatus, StreamSummary, UnknownInputPolicy,
};
use crate::error::{BackendError, Error, Result};
use crate::header::{
    detect_unsupported_xz_check_id, is_decode_format_for_mode, read_decode_format_probe_prefix,
    LZIP_HEADER_MAGIC, XZ_STREAM_HEADER_SIZE,
};
use crate::options::{BuiltDecoder, DecompressionOptions, Flags};

/// Size of the I/O buffer used by the decoder during passthrough.
const IO_BUFFER_SIZE: usize = 8192;

/// Describes how the next read should populate the input buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadMode {
    Replace,
    Append,
}

/// Describes what the wrapper should do after advancing the decoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunAction {
    Continue,
    Read(ReadMode),
    Finished,
}

/// Result of one decoder state-machine step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunOutcome {
    pub written: usize,
    pub action: RunAction,
}

impl RunOutcome {
    fn new(written: usize, action: RunAction) -> Self {
        Self { written, action }
    }
}

/// Probe result captured before starting decompression.
///
/// Input that is neither decoded nor passed through is rejected only by
/// [`Self::check_format`], so callers must check it before decoding any input that isn't
/// passed through.
pub struct DecompressionProbe {
    prefix: Vec<u8>,
    status: DecompressionStatus,
    unsupported_check_id: Option<u32>,
    /// Error to report for input that isn't in a format accepted by the decode mode.
    rejection: Option<BackendError>,
}

impl DecompressionProbe {
    /// Probe a synchronous reader before creating the decode stream.
    pub fn read_sync<R: Read>(reader: &mut R, options: &DecompressionOptions) -> io::Result<Self> {
        if options.mode() == DecodeMode::Raw {
            return Ok(Self::decoded(Vec::new(), None));
        }

        let prefix = read_decode_format_probe_prefix(reader)?;
        Ok(Self::classify(prefix, options))
    }

    /// Returns `true` if the pipeline should passthrough the input.
    pub fn is_passthrough(&self) -> bool {
        self.status == DecompressionStatus::Passthrough
    }

    /// Fails like upstream `xz` if the input must be decoded but isn't in a format accepted
    /// by the decode mode.
    ///
    /// The pipelines check this after creating the decoder on purpose, so that invalid
    /// options are reported the same way whatever the input is. Creating the decoder is
    /// cheap: even the multithreaded `.xz` decoder starts its worker threads only once it
    /// decodes blocks.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError::FormatError`] for unrecognized input that isn't passed
    /// through, or [`BackendError::BufError`] for input too short to be recognized under
    /// [`UnknownInputPolicy::ErrorUnlessTruncated`].
    pub fn check_format(&self) -> Result<()> {
        match self.rejection {
            Some(err) => Err(err.into()),
            None => Ok(()),
        }
    }

    /// Returns the preserved probe prefix.
    pub fn prefix(&self) -> &[u8] {
        &self.prefix
    }

    /// Builds the final decompression outcome from a stream summary.
    pub fn build_outcome(&self, summary: StreamSummary) -> DecompressionOutcome {
        DecompressionOutcome::new(summary, self.status, self.unsupported_check_id)
    }

    fn decoded(prefix: Vec<u8>, unsupported_check_id: Option<u32>) -> Self {
        Self {
            prefix,
            status: DecompressionStatus::Decompressed,
            unsupported_check_id,
            rejection: None,
        }
    }

    /// Classifies the probe prefix like upstream `xz` does before initializing a decoder.
    ///
    /// Input that isn't in a format accepted by the decode mode (including empty input) is
    /// either passed through unchanged or marked to be rejected by [`Self::check_format`],
    /// depending on the unknown-input policy.
    fn classify(prefix: Vec<u8>, options: &DecompressionOptions) -> Self {
        if is_decode_format_for_mode(&prefix, options.mode()) {
            let unsupported_check_id = detect_unsupported_xz_check_id(&prefix);
            return Self::decoded(prefix, unsupported_check_id);
        }

        match options.unknown_input_policy() {
            UnknownInputPolicy::Passthrough => Self {
                prefix,
                status: DecompressionStatus::Passthrough,
                unsupported_check_id: None,
                rejection: None,
            },
            UnknownInputPolicy::ErrorUnlessTruncated if prefix.len() < XZ_STREAM_HEADER_SIZE => {
                Self::rejected(prefix, BackendError::BufError)
            }
            UnknownInputPolicy::Error | UnknownInputPolicy::ErrorUnlessTruncated => {
                Self::rejected(prefix, BackendError::FormatError)
            }
        }
    }

    /// Creates a probe whose input is rejected with `err` by [`Self::check_format`].
    fn rejected(prefix: Vec<u8>, err: BackendError) -> Self {
        Self {
            rejection: Some(err),
            ..Self::decoded(prefix, None)
        }
    }
}

/// Copy already-read prefix and the remaining reader contents to the output unchanged.
pub fn passthrough_sync<R: Read, W: io::Write>(
    prefix: &[u8],
    reader: &mut R,
    writer: &mut W,
) -> io::Result<StreamSummary> {
    let mut bytes_read = 0_u64;
    let mut bytes_written = 0_u64;

    if !prefix.is_empty() {
        writer.write_all(prefix)?;
        let prefix_len = prefix.len() as u64;
        bytes_read += prefix_len;
        bytes_written += prefix_len;
    }

    let mut buffer = [0_u8; IO_BUFFER_SIZE];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }

        writer.write_all(&buffer[..read])?;
        bytes_read += read as u64;
        bytes_written += read as u64;
    }

    writer.flush()?;
    Ok(StreamSummary::new(bytes_read, bytes_written))
}

#[cfg(feature = "async")]
/// Async reader wrapper that drains a prefetched prefix before polling the inner reader.
pub struct PrefixedAsyncReader<R> {
    prefix: Vec<u8>,
    prefix_pos: usize,
    inner: R,
}

#[cfg(feature = "async")]
impl<R> PrefixedAsyncReader<R> {
    /// Creates a new async reader wrapper with a preserved prefix.
    pub fn new(prefix: Vec<u8>, inner: R) -> Self {
        Self {
            prefix,
            prefix_pos: 0,
            inner,
        }
    }
}

#[cfg(feature = "async")]
impl<R> tokio::io::AsyncRead for PrefixedAsyncReader<R>
where
    R: tokio::io::AsyncRead + Unpin,
{
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        if self.prefix_pos < self.prefix.len() {
            let remaining = self.prefix.len() - self.prefix_pos;
            let to_copy = remaining.min(buf.remaining());
            let end = self.prefix_pos + to_copy;
            buf.put_slice(&self.prefix[self.prefix_pos..end]);
            self.prefix_pos = end;
            return std::task::Poll::Ready(Ok(()));
        }

        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

#[cfg(feature = "async")]
/// Probe an async reader before starting decompression.
pub async fn probe_async<R>(
    reader: &mut R,
    options: &DecompressionOptions,
) -> io::Result<DecompressionProbe>
where
    R: tokio::io::AsyncRead + Unpin,
{
    if options.mode() == DecodeMode::Raw {
        return Ok(DecompressionProbe::decoded(Vec::new(), None));
    }

    let mut prefix = Vec::with_capacity(crate::header::DECODE_FORMAT_PROBE_SIZE);
    let mut buffer = [0_u8; crate::header::DECODE_FORMAT_PROBE_SIZE];

    while prefix.len() < buffer.len() {
        let offset = prefix.len();
        let read = tokio::io::AsyncReadExt::read(reader, &mut buffer[offset..]).await?;
        if read == 0 {
            break;
        }
        prefix.extend_from_slice(&buffer[offset..offset + read]);
    }

    Ok(DecompressionProbe::classify(prefix, options))
}

#[cfg(feature = "async")]
/// Copy already-read prefix and the remaining async reader contents to the output unchanged.
pub async fn passthrough_async<R, W>(
    prefix: &[u8],
    reader: &mut R,
    writer: &mut W,
) -> io::Result<StreamSummary>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut bytes_read = 0_u64;
    let mut bytes_written = 0_u64;

    if !prefix.is_empty() {
        tokio::io::AsyncWriteExt::write_all(writer, prefix).await?;
        let prefix_len = prefix.len() as u64;
        bytes_read += prefix_len;
        bytes_written += prefix_len;
    }

    let mut buffer = [0_u8; IO_BUFFER_SIZE];
    loop {
        let read = tokio::io::AsyncReadExt::read(reader, &mut buffer).await?;
        if read == 0 {
            break;
        }

        tokio::io::AsyncWriteExt::write_all(writer, &buffer[..read]).await?;
        bytes_read += read as u64;
        bytes_written += read as u64;
    }

    tokio::io::AsyncWriteExt::flush(writer).await?;
    Ok(StreamSummary::new(bytes_read, bytes_written))
}

/// Shared decoder session state.
pub struct DecoderSession {
    decoder: Option<BuiltDecoder>,
    input: Vec<u8>,
    output: Buffer,
    pending_len: usize,
    consumed: usize,
    total_in: u64,
    total_out: u64,
    detected_lzip_input: bool,
    lzip_decoder_options: Option<DecompressionOptions>,
    bootstrapped: bool,
    finishing: bool,
}

impl DecoderSession {
    /// Creates a new decoder session with allocated input/output buffers.
    pub fn new(options: &DecompressionOptions) -> Result<Self> {
        Ok(Self {
            decoder: Some(options.build_decoder()?),
            input: vec![0u8; options.input_capacity()],
            output: Buffer::new(options.output_capacity())?,
            pending_len: 0,
            consumed: 0,
            total_in: 0,
            total_out: 0,
            detected_lzip_input: false,
            lzip_decoder_options: None,
            bootstrapped: false,
            finishing: false,
        })
    }

    /// Advances the decoder until it produces output, needs more input, or finishes.
    ///
    /// Once the input has ended (see [`Self::commit_read`]), each call makes a single
    /// [`Action::Finish`] step instead and may return [`RunAction::Continue`] without output.
    ///
    /// A call that makes no progress is retried instead of being taken as a request for
    /// more input: the multithreaded decoder returns without progress whenever its timeout
    /// expires (liblzma reports `LZMA_TIMED_OUT` as `LZMA_OK`), even though it still has
    /// pending input to consume. Any other stall makes liblzma fail with `LZMA_BUF_ERROR` on
    /// the second consecutive call without progress. While decoding, that means the decoder
    /// needs more input than is pending, so the pending input is kept and more is appended
    /// to it. Once the input has ended, it is reported as an error.
    pub fn run(&mut self, options: &DecompressionOptions) -> Result<RunOutcome> {
        if self.finishing {
            return self.finish(options);
        }

        loop {
            if self.pending_len == 0 {
                self.consumed = 0;
                return Ok(RunOutcome::new(0, RunAction::Read(ReadMode::Replace)));
            }

            if self.consumed >= self.pending_len {
                self.pending_len = 0;
                self.consumed = 0;
                return Ok(RunOutcome::new(0, RunAction::Read(ReadMode::Replace)));
            }

            let consumed = self.consumed;
            let pending_len = self.pending_len;
            let result = {
                let Some(decoder) = self.decoder.as_mut() else {
                    unreachable!("decoder session always retains a decoder")
                };
                let input = &self.input[consumed..pending_len];
                let output = &mut self.output;
                decoder.process(input, output, Action::Run)
            };
            let (used, written) = match result {
                Ok(progress) => progress,
                Err(BackendError::BufError) => {
                    self.prepare_append_window();
                    return Ok(RunOutcome::new(0, RunAction::Read(ReadMode::Append)));
                }
                Err(err) => return Err(err.into()),
            };

            self.consumed += used;
            self.total_in += used as u64;

            let is_finished = match self.decoder.as_ref() {
                Some(decoder) => decoder.is_finished(),
                None => unreachable!("decoder session always retains a decoder"),
            };
            if is_finished {
                let next_bytes = &self.input[self.consumed..self.pending_len];
                if should_stop_after_stream_end(options, self.detected_lzip_input, next_bytes) {
                    self.pending_len = 0;
                    self.consumed = 0;
                    return Ok(RunOutcome::new(written, RunAction::Finished));
                }

                self.rebuild_for_next_member(options)?;
                let action = if self.pending_len == 0 {
                    RunAction::Read(ReadMode::Replace)
                } else {
                    RunAction::Continue
                };
                if written > 0 {
                    return Ok(RunOutcome::new(written, action));
                }
                continue;
            }

            if written > 0 {
                return Ok(RunOutcome::new(written, RunAction::Continue));
            }
        }
    }

    /// Returns the mutable slice that should be filled by the next read.
    pub fn read_buffer_mut(
        &mut self,
        options: &DecompressionOptions,
        mode: ReadMode,
    ) -> Result<&mut [u8]> {
        match mode {
            ReadMode::Replace => Ok(&mut self.input),
            ReadMode::Append => {
                self.ensure_append_capacity(options)?;
                Ok(&mut self.input[self.pending_len..])
            }
        }
    }

    /// Commits newly read bytes; zero means end of input, after which [`Self::run`] drives
    /// the decoder to the end of the stream.
    pub fn commit_read(
        &mut self,
        options: &DecompressionOptions,
        mode: ReadMode,
        read: usize,
    ) -> Result<()> {
        if read == 0 {
            if mode == ReadMode::Replace && self.total_in == 0 {
                return Err(BackendError::DataError.into());
            }
            self.finishing = true;
            return Ok(());
        }

        match mode {
            ReadMode::Replace => {
                self.pending_len = read;
                self.consumed = 0;
                self.bootstrap_if_needed(options)?;
            }
            ReadMode::Append => {
                self.pending_len += read;
                self.consumed = 0;
            }
        }

        Ok(())
    }

    /// Returns the output bytes produced by the last decoder step.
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

    /// Advances the decoder by one call once the input has ended, feeding it the input that
    /// is still pending.
    ///
    /// Calls without progress are retried like in [`Self::run`]: a stall of a decoder that
    /// can't reach the end of the stream (truncated or corrupt input) is reported by liblzma
    /// as an error rather than by an endless series of calls without progress.
    ///
    /// When the decoder reaches the end of a stream while input is still pending, that input
    /// is handled like in [`Self::run`]: it either ends decoding or is fed to a new decoder
    /// for the next concatenated stream or member.
    fn finish(&mut self, options: &DecompressionOptions) -> Result<RunOutcome> {
        let Some(decoder) = self.decoder.as_mut() else {
            unreachable!("decoder session always retains a decoder")
        };
        let input = &self.input[self.consumed..self.pending_len];
        let (used, written) = decoder.process(input, &mut self.output, Action::Finish)?;
        self.consumed += used;
        self.total_in += used as u64;

        if !decoder.is_finished() {
            return Ok(RunOutcome::new(written, RunAction::Continue));
        }

        let next_bytes = &self.input[self.consumed..self.pending_len];
        if next_bytes.is_empty()
            || should_stop_after_stream_end(options, self.detected_lzip_input, next_bytes)
        {
            self.pending_len = 0;
            self.consumed = 0;
            return Ok(RunOutcome::new(written, RunAction::Finished));
        }

        self.rebuild_for_next_member(options)?;
        Ok(RunOutcome::new(written, RunAction::Continue))
    }

    fn bootstrap_if_needed(&mut self, options: &DecompressionOptions) -> Result<()> {
        if self.bootstrapped {
            return Ok(());
        }

        let Some(decoder) = self.decoder.take() else {
            unreachable!("decoder session always retains a decoder")
        };
        let bootstrap = DecoderBootstrap::new(decoder, options, &self.input[..self.pending_len])?;
        self.decoder = Some(bootstrap.decoder);
        self.detected_lzip_input = bootstrap.detected_lzip_input;
        self.lzip_decoder_options = bootstrap.lzip_decoder_options;
        self.bootstrapped = true;
        Ok(())
    }

    fn prepare_append_window(&mut self) {
        self.pending_len =
            shift_unconsumed_to_front(&mut self.input, self.consumed, self.pending_len);
        self.consumed = 0;
    }

    fn ensure_append_capacity(&mut self, options: &DecompressionOptions) -> Result<()> {
        if self.pending_len < self.input.len() {
            return Ok(());
        }

        let grow_by = options.input_capacity().max(1);
        self.input
            .try_reserve(grow_by)
            .map_err(|_| Error::AllocationFailed {
                capacity: self.input.len() + grow_by,
            })?;
        self.input.resize(self.input.len() + grow_by, 0);
        Ok(())
    }

    fn rebuild_for_next_member(&mut self, options: &DecompressionOptions) -> Result<()> {
        self.decoder = Some(rebuild_decoder_for_next_member(
            options,
            self.lzip_decoder_options.as_ref(),
        )?);
        if self.pending_len > self.consumed {
            self.pending_len =
                shift_unconsumed_to_front(&mut self.input, self.consumed, self.pending_len);
        } else {
            self.pending_len = 0;
        }
        self.consumed = 0;
        Ok(())
    }
}

/// Decoder state derived from the first input chunk.
struct DecoderBootstrap {
    decoder: BuiltDecoder,
    detected_lzip_input: bool,
    lzip_decoder_options: Option<DecompressionOptions>,
}

impl DecoderBootstrap {
    /// Builds first-chunk decoder state.
    fn new(
        decoder: BuiltDecoder,
        options: &DecompressionOptions,
        first_chunk: &[u8],
    ) -> Result<Self> {
        let detected_lzip_input = first_chunk.starts_with(&LZIP_HEADER_MAGIC);
        if detected_lzip_input && options.flags().is_concatenated() {
            let mut lzip_flags = options.flags();
            lzip_flags.remove(Flags::CONCATENATED);
            let lzip_options = options.clone().with_flags(lzip_flags);
            return Ok(Self {
                decoder: lzip_options.build_decoder()?,
                detected_lzip_input,
                lzip_decoder_options: Some(lzip_options),
            });
        }

        Ok(Self {
            decoder,
            detected_lzip_input,
            lzip_decoder_options: None,
        })
    }
}

/// Builds a new decoder for the next concatenated stream/member.
fn rebuild_decoder_for_next_member(
    options: &DecompressionOptions,
    lzip_decoder_options: Option<&DecompressionOptions>,
) -> Result<BuiltDecoder> {
    if let Some(lzip_options) = lzip_decoder_options {
        return lzip_options.build_decoder();
    }
    options.build_decoder()
}

/// Moves the unconsumed input tail to the beginning of the buffer.
fn shift_unconsumed_to_front(input: &mut [u8], consumed: usize, pending_len: usize) -> usize {
    let remaining = pending_len - consumed;
    if remaining > 0 {
        input.copy_within(consumed..pending_len, 0);
    }
    remaining
}

/// Returns `true` when stream decoding should stop successfully after `StreamEnd`.
pub fn should_stop_after_stream_end(
    options: &DecompressionOptions,
    detected_lzip_input: bool,
    next_bytes: &[u8],
) -> bool {
    if !options.flags().is_concatenated() {
        return true;
    }

    detected_lzip_input && !next_bytes.is_empty() && !next_bytes.starts_with(&LZIP_HEADER_MAGIC)
}

#[cfg(test)]
mod tests {
    use crate::threading::Threading;

    use super::*;

    /// Two concatenated lzip members decompressing to `"Hello\n"` and `"World!\n"`.
    const TWO_LZIP_MEMBERS: &[u8] =
        include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/good-2-v1-v1.lz");

    /// Test that finishing decodes every member still pending when the input ends.
    #[test]
    fn finish_decodes_members_pending_at_end_of_input() {
        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Auto)
            .with_flags(Flags::CONCATENATED)
            .with_threads(Threading::Exact(1));
        let mut session = DecoderSession::new(&options).unwrap();

        let buffer = session
            .read_buffer_mut(&options, ReadMode::Replace)
            .unwrap();
        buffer[..TWO_LZIP_MEMBERS.len()].copy_from_slice(TWO_LZIP_MEMBERS);
        session
            .commit_read(&options, ReadMode::Replace, TWO_LZIP_MEMBERS.len())
            .unwrap();
        // End the input while both members are still pending, as after a read that
        // appended nothing following a stall.
        session.commit_read(&options, ReadMode::Append, 0).unwrap();

        let mut decompressed = Vec::new();
        loop {
            let outcome = session.run(&options).unwrap();
            decompressed.extend_from_slice(session.output_chunk(outcome.written));
            match outcome.action {
                RunAction::Continue => {}
                RunAction::Finished => break,
                RunAction::Read(mode) => panic!("unexpected read request {mode:?}"),
            }
        }

        assert_eq!(decompressed, b"Hello\nWorld!\n");
        assert_eq!(session.summary().bytes_read, TWO_LZIP_MEMBERS.len() as u64);
    }
}
