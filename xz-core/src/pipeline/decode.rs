//! Shared decoder state machine used by sync and async pipelines.

use std::io::{self, Read};

use lzma_safe::decoder::{Failure, Progress, Status};
use lzma_safe::Action;

use crate::buffer::Buffer;
use crate::config::{
    DecodeMode, DecompressionOutcome, DecompressionStatus, StreamSummary, UnknownInputPolicy,
};
use crate::error::{BackendError, Error, Result};
use crate::header::{
    is_decode_format_for_mode, read_decode_format_probe_prefix, InputFormat,
    DECODE_FORMAT_PROBE_SIZE, LZIP_HEADER_MAGIC,
};
#[cfg(feature = "async")]
use crate::io::read_retrying_async;
use crate::io::FillingReader;
use crate::options::{AbortCheck, BuiltDecoder, DecompressionOptions, UnsupportedCheckHandler};

use super::ProgressSink;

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
    /// Error to report for input that isn't in a format accepted by the decode mode.
    rejection: Option<BackendError>,
}

impl DecompressionProbe {
    /// Probe a synchronous reader before creating the decode stream.
    pub fn read_sync<R: Read>(reader: &mut R, options: &DecompressionOptions) -> Result<Self> {
        if options.mode() == DecodeMode::Raw {
            return Ok(Self::decoded(Vec::new()));
        }

        let prefix = read_decode_format_probe_prefix(reader).map_err(Error::Read)?;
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
    /// Returns [`BackendError::FormatError`] for unrecognized input that is neither passed
    /// through nor left to the decoder.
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
        DecompressionOutcome::new(summary, self.status)
    }

    fn decoded(prefix: Vec<u8>) -> Self {
        Self {
            prefix,
            status: DecompressionStatus::Decompressed,
            rejection: None,
        }
    }

    /// Classifies the probe prefix like upstream `xz` does before initializing a decoder.
    ///
    /// Input that isn't in a format accepted by the decode mode (including empty input) is
    /// passed through unchanged, left to the decoder, or marked to be rejected by
    /// [`Self::check_format`], depending on the unknown-input policy.
    fn classify(prefix: Vec<u8>, options: &DecompressionOptions) -> Self {
        if is_decode_format_for_mode(&prefix, options.mode()) {
            return Self::decoded(prefix);
        }

        match options.unknown_input_policy() {
            UnknownInputPolicy::Decode => Self::decoded(prefix),
            UnknownInputPolicy::Passthrough => Self {
                prefix,
                status: DecompressionStatus::Passthrough,
                rejection: None,
            },
            UnknownInputPolicy::Error => Self::rejected(prefix, BackendError::FormatError),
        }
    }

    /// Creates a probe whose input is rejected with `err` by [`Self::check_format`].
    fn rejected(prefix: Vec<u8>, err: BackendError) -> Self {
        Self {
            rejection: Some(err),
            ..Self::decoded(prefix)
        }
    }
}

/// Copy the reader contents to the output unchanged, keeping `progress` up to date with the
/// number of bytes copied so far, where copying each chunk is a step (see [`ProgressSink`]).
///
/// Like upstream `xz`, each chunk fills the I/O buffer unless the input ends first.
pub fn passthrough_sync<R: Read, W: io::Write, P: ProgressSink + ?Sized>(
    reader: &mut FillingReader<R>,
    writer: &mut W,
    progress: &mut P,
) -> Result<StreamSummary> {
    let mut copied = 0_u64;
    let mut buffer = [0_u8; IO_BUFFER_SIZE];
    loop {
        let read = reader.fill(&mut buffer).map_err(Error::Read)?;
        if read == 0 {
            break;
        }

        writer.write_all(&buffer[..read]).map_err(Error::Write)?;
        copied += read as u64;
        progress.record(StreamSummary::new(copied, copied));
        progress.step();
    }

    writer.flush().map_err(Error::Write)?;
    Ok(StreamSummary::new(copied, copied))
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
) -> Result<DecompressionProbe>
where
    R: tokio::io::AsyncRead + Unpin,
{
    if options.mode() == DecodeMode::Raw {
        return Ok(DecompressionProbe::decoded(Vec::new()));
    }

    let mut prefix = Vec::with_capacity(crate::header::DECODE_FORMAT_PROBE_SIZE);
    let mut buffer = [0_u8; crate::header::DECODE_FORMAT_PROBE_SIZE];

    while prefix.len() < buffer.len() {
        let offset = prefix.len();
        let read = read_retrying_async(reader, &mut buffer[offset..])
            .await
            .map_err(Error::Read)?;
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
) -> Result<StreamSummary>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut bytes_read = 0_u64;
    let mut bytes_written = 0_u64;

    if !prefix.is_empty() {
        tokio::io::AsyncWriteExt::write_all(writer, prefix)
            .await
            .map_err(Error::Write)?;
        let prefix_len = prefix.len() as u64;
        bytes_read += prefix_len;
        bytes_written += prefix_len;
    }

    let mut buffer = [0_u8; IO_BUFFER_SIZE];
    loop {
        let read = read_retrying_async(reader, &mut buffer)
            .await
            .map_err(Error::Read)?;
        if read == 0 {
            break;
        }

        tokio::io::AsyncWriteExt::write_all(writer, &buffer[..read])
            .await
            .map_err(Error::Write)?;
        bytes_read += read as u64;
        bytes_written += read as u64;
    }

    tokio::io::AsyncWriteExt::flush(writer)
        .await
        .map_err(Error::Write)?;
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
    /// Bytes of output at the start of the output buffer that the decoder has produced but
    /// [`Self::run`] hasn't returned yet, because the buffer isn't full.
    buffered: usize,
    /// Bytes of output returned by the last call of [`Self::run`] that haven't been
    /// recorded with [`Self::record_output`] yet.
    unwritten: usize,
    /// Format of the input, which the decoder has been built for: the format detected from
    /// the first bytes of the input once the session has bootstrapped, and before that the
    /// format whose decoder [`DecompressionOptions::build_decoder`] builds.
    format: InputFormat,
    bootstrapped: bool,
    finishing: bool,
    /// The decoder has reached the end of a stream or member, and the input that follows
    /// hasn't been classified yet.
    stream_ended: bool,
    /// Callback that tells whether to stop before each step of the decoder.
    abort_check: Option<AbortCheck>,
    /// Callback that learns about the Streams whose integrity check the decoder reports as
    /// unsupported.
    unsupported_check_handler: Option<UnsupportedCheckHandler>,
    /// Error of a step that has produced output before failing, returned by the next call
    /// of [`Self::run`] once that output has been handed to the caller.
    pending_error: Option<Error>,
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
            buffered: 0,
            unwritten: 0,
            format: InputFormat::of_input(options.mode(), &[]),
            bootstrapped: false,
            finishing: false,
            stream_ended: false,
            abort_check: options.abort_check(),
            unsupported_check_handler: options.unsupported_check_handler(),
            pending_error: None,
        })
    }

    /// Advances the decoder until it has filled the output buffer, needs more input, or
    /// finishes.
    ///
    /// Like upstream `xz`, the output is returned only once it fills the output buffer, at
    /// the end of decoding, or before an error: the output of the steps that don't fill the
    /// buffer is kept in it, and the next steps append to it.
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
    ///
    /// Reads are also requested before decoding the first bytes while they are too short to
    /// detect the format of the input (see [`Self::commit_read`]), and after the end of a
    /// stream or member while the pending input is too short to tell what follows (see
    /// [`Self::stream_end_action`]).
    ///
    /// Like upstream `xz`, a step that fails after producing output (e.g. the data before
    /// corrupt input, or a complete stream followed by invalid data) returns that output
    /// first, and the error is returned by the next call. The same goes for the output of
    /// the previous stream or member if the decoder of a concatenated one cannot be created.
    /// The output kept in the buffer is discarded if the abort check asks to stop, like
    /// upstream discards it after a signal.
    ///
    /// The abort check of the options is called before each step of the decoder, also when
    /// a call without progress is retried, so that waiting for the multithreaded decoder
    /// ends with the next timeout once it asks to stop.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Aborted`] if the abort check asks to stop, or the error of the
    /// decoder.
    pub fn run(&mut self, options: &DecompressionOptions) -> Result<RunOutcome> {
        let outcome = self.advance(options)?;
        self.unwritten = outcome.written;
        Ok(outcome)
    }

    /// Performs [`Self::run`] apart from keeping track of the output it returns.
    fn advance(&mut self, options: &DecompressionOptions) -> Result<RunOutcome> {
        if let Some(err) = self.pending_error.take() {
            return Err(err);
        }

        if self.finishing {
            return self.finish(options);
        }

        loop {
            if self.stream_ended {
                match self.stream_end_action(options) {
                    StreamEndAction::NextMember => {
                        if let Err(err) = self.rebuild_for_next_member(options) {
                            return self.fail_after_output(err);
                        }
                    }
                    StreamEndAction::Stop => return Ok(self.stop(options)),
                    StreamEndAction::TrailingData => {
                        return self.fail_after_output(trailing_data_error())
                    }
                    StreamEndAction::NeedInput => {
                        self.prepare_append_window();
                        return Ok(RunOutcome::new(0, RunAction::Read(ReadMode::Append)));
                    }
                }
            }

            if self.pending_len == 0 {
                self.consumed = 0;
                return Ok(RunOutcome::new(0, RunAction::Read(ReadMode::Replace)));
            }

            if self.consumed >= self.pending_len {
                self.pending_len = 0;
                self.consumed = 0;
                return Ok(RunOutcome::new(0, RunAction::Read(ReadMode::Replace)));
            }

            // `commit_read` bootstraps as soon as input is pending, unless the pending bytes
            // are too short to detect the format of the input.
            if !self.bootstrapped {
                self.prepare_append_window();
                return Ok(RunOutcome::new(0, RunAction::Read(ReadMode::Append)));
            }

            self.check_abort()?;
            let consumed = self.consumed;
            let pending_len = self.pending_len;
            let Some(decoder) = self.decoder.as_mut() else {
                unreachable!("decoder session always retains a decoder")
            };
            let input = &self.input[consumed..pending_len];
            let output = &mut self.output[self.buffered..];
            let progress = match decoder.process(input, output, Action::Run) {
                Ok(progress) => progress,
                // liblzma reports `LZMA_BUF_ERROR` only for a call without progress.
                Err(Failure {
                    error: BackendError::BufError,
                    ..
                }) => {
                    self.prepare_append_window();
                    return Ok(RunOutcome::new(0, RunAction::Read(ReadMode::Append)));
                }
                Err(failure) => return self.fail_step(failure),
            };
            let (used, written) = self.record_progress(progress);

            self.consumed += used;
            self.total_in += used as u64;
            self.buffered += written;

            self.stream_ended = match self.decoder.as_ref() {
                Some(decoder) => decoder.is_finished(),
                None => unreachable!("decoder session always retains a decoder"),
            };
            // The decoder is never called with a full output buffer, which it would take as
            // a call without progress.
            if self.buffered == self.output.len() {
                return Ok(RunOutcome::new(self.take_output(), RunAction::Continue));
            }
        }
    }

    /// Returns the mutable slice that should be filled by the next read.
    ///
    /// Like upstream `xz`, the input replacing the consumed input is read into a buffer of
    /// the input buffer size of the options, even if the buffer has grown to append input.
    pub fn read_buffer_mut(
        &mut self,
        options: &DecompressionOptions,
        mode: ReadMode,
    ) -> Result<&mut [u8]> {
        match mode {
            ReadMode::Replace => Ok(&mut self.input[..options.input_capacity()]),
            ReadMode::Append => {
                self.ensure_append_capacity(options)?;
                Ok(&mut self.input[self.pending_len..])
            }
        }
    }

    /// Commits newly read bytes; zero means end of input, after which [`Self::run`] drives
    /// the decoder to the end of the stream.
    ///
    /// The decoder of the format of the input is created once enough bytes are pending (see
    /// [`Self::bootstrap_if_needed`]).
    pub fn commit_read(
        &mut self,
        options: &DecompressionOptions,
        mode: ReadMode,
        read: usize,
    ) -> Result<()> {
        if read == 0 {
            self.finishing = true;
            return self.bootstrap_if_needed(options);
        }

        match mode {
            ReadMode::Replace => self.pending_len = read,
            ReadMode::Append => self.pending_len += read,
        }
        self.consumed = 0;
        self.bootstrap_if_needed(options)
    }

    /// Decodes the headers at the start of the pending input without producing any output,
    /// like upstream `xz` does before it opens the output file.
    ///
    /// The decoder is advanced until it would have to produce output or needs more input, so
    /// that e.g. a corrupt Stream Header or a first Block that needs more memory than allowed
    /// is reported before the output is opened. A Stream whose integrity check isn't
    /// supported is reported like in [`Self::run`], and decoding goes on after it as
    /// upstream does. Nothing is decoded in [`DecodeMode::Raw`], whose input has no headers,
    /// or before the first decoder has been created (see [`Self::commit_read`]).
    ///
    /// # Errors
    ///
    /// Returns the error of the decoder.
    pub fn decode_headers(&mut self, options: &DecompressionOptions) -> Result<()> {
        if options.mode() == DecodeMode::Raw || !self.bootstrapped {
            return Ok(());
        }

        while !self.stream_ended {
            let Some(decoder) = self.decoder.as_mut() else {
                unreachable!("decoder session always retains a decoder")
            };
            let input = &self.input[self.consumed..self.pending_len];
            let progress = match decoder.process(input, &mut [], Action::Run) {
                Ok(progress) => progress,
                Err(failure) => return self.fail_step(failure).map(drop),
            };
            self.stream_ended = decoder.is_finished();
            let (used, _) = self.record_progress(progress);
            self.consumed += used;
            self.total_in += used as u64;

            if !matches!(progress.status, Status::UnsupportedCheck { .. }) {
                break;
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
        self.unwritten = self.unwritten.saturating_sub(written);
    }

    /// Builds the final stream summary.
    pub fn summary(&self) -> StreamSummary {
        StreamSummary::new(self.total_in, self.total_out)
    }

    /// Returns the input the decoder has processed and the output it has produced so far,
    /// like upstream `xz` shows in its progress indicator with `lzma_get_progress()`.
    ///
    /// Unlike [`Self::summary`], this counts the output that [`Self::run`] hasn't returned
    /// yet, the output returned by its last call that hasn't been recorded with
    /// [`Self::record_output`] yet, e.g. because writing it has failed, and with the
    /// multi-threaded decoder, the input and output of its threads, which decode the input
    /// after it has been consumed and whose output is returned after it has been produced.
    pub fn progress(&mut self) -> StreamSummary {
        let produced = self.unwritten + self.buffered;
        self.decoder_position(self.total_in, self.total_out + produced as u64)
    }

    /// Returns the position of the decoder like [`Self::progress`] once `total_in` bytes have
    /// been consumed and `total_out` bytes returned.
    fn decoder_position(&mut self, total_in: u64, total_out: u64) -> StreamSummary {
        let Some(decoder) = self.decoder.as_mut() else {
            unreachable!("decoder session always retains a decoder")
        };
        let (unprocessed_in, unreturned_out) = decoder.progress_backlog();
        StreamSummary::new(
            total_in.saturating_sub(unprocessed_in),
            total_out + unreturned_out,
        )
    }

    /// Records the status of a decoder step, returning the input bytes it consumed and the
    /// output bytes it produced.
    ///
    /// A Stream whose integrity check isn't supported is reported to the callback set with
    /// [`DecompressionOptions::with_unsupported_check_handler`] right away, together with the
    /// position of the decoder after the step (see [`Self::progress`]).
    fn record_progress(&mut self, progress: Progress) -> (usize, usize) {
        if let Status::UnsupportedCheck { check_id } = progress.status {
            if let Some(handler) = self.unsupported_check_handler.clone() {
                let produced = self.buffered + progress.bytes_written;
                let position = self.decoder_position(
                    self.total_in + progress.bytes_read as u64,
                    self.total_out + produced as u64,
                );
                handler.report(check_id, position);
            }
        }
        (progress.bytes_read, progress.bytes_written)
    }

    /// Advances the decoder by one call once the input has ended, feeding it the input that
    /// is still pending.
    ///
    /// Calls without progress are retried like in [`Self::run`]: a stall of a decoder that
    /// can't reach the end of the stream (truncated or corrupt input) is reported by liblzma
    /// as an error rather than by an endless series of calls without progress.
    ///
    /// When the decoder reaches the end of a stream, the input that is still pending is
    /// handled like in [`Self::run`]: it either ends decoding or is fed to a new decoder for
    /// the next concatenated stream or member.
    fn finish(&mut self, options: &DecompressionOptions) -> Result<RunOutcome> {
        if !self.stream_ended {
            self.check_abort()?;
            let Some(decoder) = self.decoder.as_mut() else {
                unreachable!("decoder session always retains a decoder")
            };
            let input = &self.input[self.consumed..self.pending_len];
            let output = &mut self.output[self.buffered..];
            let progress = match decoder.process(input, output, Action::Finish) {
                Ok(progress) => progress,
                Err(failure) => return self.fail_step(failure),
            };
            let (used, written) = self.record_progress(progress);
            self.consumed += used;
            self.total_in += used as u64;
            self.buffered += written;

            if progress.status != Status::StreamEnd {
                return Ok(self.continue_with_full_output());
            }
            self.stream_ended = true;
        }

        match self.stream_end_action(options) {
            StreamEndAction::NextMember => match self.rebuild_for_next_member(options) {
                Ok(()) => Ok(self.continue_with_full_output()),
                Err(err) => self.fail_after_output(err),
            },
            StreamEndAction::TrailingData => self.fail_after_output(trailing_data_error()),
            // More input is never needed once the input has ended.
            StreamEndAction::Stop | StreamEndAction::NeedInput => Ok(self.stop(options)),
        }
    }

    /// Returns the output that the decoder has produced but [`Self::run`] hasn't returned
    /// yet, which is then no longer kept.
    fn take_output(&mut self) -> usize {
        std::mem::take(&mut self.buffered)
    }

    /// Goes on decoding after a step, returning the output kept in the output buffer if it
    /// has filled it (see [`Self::run`]).
    fn continue_with_full_output(&mut self) -> RunOutcome {
        let written = if self.buffered == self.output.len() {
            self.take_output()
        } else {
            0
        };
        RunOutcome::new(written, RunAction::Continue)
    }

    /// Fails with [`Error::Aborted`] if the abort check of the options asks to stop.
    fn check_abort(&self) -> Result<()> {
        if self
            .abort_check
            .as_ref()
            .is_some_and(AbortCheck::is_requested)
        {
            return Err(Error::Aborted);
        }
        Ok(())
    }

    /// Fails with the error of a decoder step, after returning the output that the step has
    /// produced before the error was detected (see [`Self::fail_after_output`]).
    fn fail_step(&mut self, failure: Failure) -> Result<RunOutcome> {
        let Some(decoder) = self.decoder.as_ref() else {
            unreachable!("decoder session always retains a decoder")
        };
        let err = decoder.error(failure.error);
        self.consumed += failure.bytes_read;
        self.total_in += failure.bytes_read as u64;
        self.buffered += failure.bytes_written;
        self.fail_after_output(err)
    }

    /// Fails with `err` after the output that the decoder has produced but [`Self::run`]
    /// hasn't returned yet.
    ///
    /// If there is such output, it is returned first, and `err` is returned by the next
    /// call of [`Self::run`].
    fn fail_after_output(&mut self, err: Error) -> Result<RunOutcome> {
        let written = self.take_output();
        if written == 0 {
            return Err(err);
        }
        self.pending_error = Some(err);
        Ok(RunOutcome::new(written, RunAction::Continue))
    }

    /// Decides how to go on after the decoder has reached the end of a stream or member.
    ///
    /// Without [`lzma_safe::decoder::options::Flags::CONCATENATED`], decoding stops and any
    /// remaining input is ignored.
    /// Otherwise, pending input after an lzip member is handled like liblzma's lzip decoder
    /// does in concatenated mode: another member follows only if the input starts with the
    /// complete lzip magic bytes, and any other data (including the first 1-3 magic bytes
    /// at the end of the input) is ignored as trailing data. The `.lzma` and raw formats
    /// can't be concatenated, so any input after their stream is corrupt data, like in
    /// upstream `xz`. After any other stream, a new decoder is started for whatever input
    /// follows. Decoding stops at the end of the input.
    fn stream_end_action(&self, options: &DecompressionOptions) -> StreamEndAction {
        if !options.flags().is_concatenated() {
            return StreamEndAction::Stop;
        }

        let next_bytes = &self.input[self.consumed..self.pending_len];
        match self.format {
            InputFormat::Lzma | InputFormat::Raw => {
                if !next_bytes.is_empty() {
                    return StreamEndAction::TrailingData;
                }
            }
            InputFormat::Lzip => match LzipMagic::of(next_bytes) {
                LzipMagic::Present => return StreamEndAction::NextMember,
                LzipMagic::Absent => return StreamEndAction::Stop,
                LzipMagic::Incomplete => {}
            },
            InputFormat::Xz => {
                if !next_bytes.is_empty() {
                    return StreamEndAction::NextMember;
                }
            }
        }

        if self.finishing {
            StreamEndAction::Stop
        } else {
            StreamEndAction::NeedInput
        }
    }

    /// Ends decoding, returning the output that [`Self::run`] hasn't returned yet and
    /// discarding any input that is still pending.
    ///
    /// Like liblzma's lzip decoder in concatenated mode, which consumes the bytes after the
    /// last member as long as they match the magic bytes, those bytes count as consumed.
    fn stop(&mut self, options: &DecompressionOptions) -> RunOutcome {
        if self.format == InputFormat::Lzip && options.flags().is_concatenated() {
            let trailing = &self.input[self.consumed..self.pending_len];
            let magic_bytes = trailing
                .iter()
                .zip(&LZIP_HEADER_MAGIC)
                .take_while(|(byte, magic)| byte == magic)
                .count();
            self.total_in += magic_bytes as u64;
        }
        self.pending_len = 0;
        self.consumed = 0;
        RunOutcome::new(self.take_output(), RunAction::Finished)
    }

    /// Creates the decoder of the format of the input for the first stream or member once
    /// the pending input shows the format, like upstream `xz` does (see
    /// [`InputFormat::of_input`]).
    ///
    /// In [`DecodeMode::Auto`], the only mode that depends on the input, this waits until
    /// the input has ended while fewer bytes are pending than the format detection of the
    /// probe uses, so that detection doesn't depend on how the first reads are split.
    fn bootstrap_if_needed(&mut self, options: &DecompressionOptions) -> Result<()> {
        if self.bootstrapped
            || (!self.finishing
                && options.mode() == DecodeMode::Auto
                && self.pending_len < DECODE_FORMAT_PROBE_SIZE)
        {
            return Ok(());
        }

        let format = InputFormat::of_input(options.mode(), &self.input[..self.pending_len]);
        if format != self.format {
            self.decoder = Some(options.build_decoder_for(format)?);
            self.format = format;
        }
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
        self.decoder = Some(options.build_decoder_for(self.format)?);
        self.stream_ended = false;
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

/// Moves the unconsumed input tail to the beginning of the buffer.
fn shift_unconsumed_to_front(input: &mut [u8], consumed: usize, pending_len: usize) -> usize {
    let remaining = pending_len - consumed;
    if remaining > 0 {
        input.copy_within(consumed..pending_len, 0);
    }
    remaining
}

/// How decoding goes on after the decoder has reached the end of a stream or member.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StreamEndAction {
    /// Decode the pending input with a new decoder.
    NextMember,
    /// End decoding successfully, ignoring any remaining input.
    Stop,
    /// Read more input before deciding.
    NeedInput,
    /// Fail because input follows a stream that can't be concatenated.
    TrailingData,
}

/// Returns the error for input that follows a `.lzma` or raw stream, which upstream `xz`
/// reports as corrupt data.
fn trailing_data_error() -> Error {
    Error::Backend(BackendError::DataError)
}

/// How the start of some input matches the lzip magic bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LzipMagic {
    /// The input starts with the complete magic bytes.
    Present,
    /// The input is a proper prefix of the magic bytes, possibly empty.
    Incomplete,
    /// The input differs from the magic bytes.
    Absent,
}

impl LzipMagic {
    fn of(input: &[u8]) -> Self {
        let len = input.len().min(LZIP_HEADER_MAGIC.len());
        if input[..len] != LZIP_HEADER_MAGIC[..len] {
            Self::Absent
        } else if len == LZIP_HEADER_MAGIC.len() {
            Self::Present
        } else {
            Self::Incomplete
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use crate::config::EncodeFormat;
    use crate::options::{CompressionOptions, Flags};
    use crate::pipeline::compress;
    use crate::threading::Threading;

    use super::*;

    /// Two concatenated lzip members decompressing to `"Hello\n"` and `"World!\n"`.
    const TWO_LZIP_MEMBERS: &[u8] =
        include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/good-2-v1-v1.lz");

    /// A version 1 lzip member decompressing to `"Hello\nWorld!\n"`.
    const LZIP_V1_MEMBER: &[u8] =
        include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/good-1-v1.lz");

    /// A version 0 lzip member decompressing to `"Hello\nWorld!\n"`.
    const LZIP_V0_MEMBER: &[u8] =
        include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/good-1-v0.lz");

    /// An lzip member followed by trailing data that starts with `"LZI"`.
    const LZIP_TRAILING_PARTIAL_MAGIC: &[u8] =
        include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/good-1-v1-trailing-2.lz");

    /// An lzip member followed by the complete lzip magic bytes and nothing else.
    const LZIP_TRAILING_MAGIC: &[u8] =
        include_bytes!("../../../lzma-safe/liblzma-sys/xz/tests/files/bad-1-v1-trailing-magic.lz");

    /// Output of one [`LZIP_V1_MEMBER`] or of [`TWO_LZIP_MEMBERS`].
    const HELLO_WORLD: &[u8] = b"Hello\nWorld!\n";

    fn concatenated_options() -> DecompressionOptions {
        DecompressionOptions::default()
            .with_mode(DecodeMode::Auto)
            .with_flags(Flags::CONCATENATED)
            .with_threads(Threading::Exact(1))
    }

    /// Drives a session like the pipelines do, reading `input` up to `read_end(position)`
    /// with each read.
    fn decode_with_reads(input: &[u8], read_end: impl Fn(usize) -> usize) -> Result<Vec<u8>> {
        decode_with_options_and_reads(&concatenated_options(), input, read_end)
    }

    /// Drives a session with `options` like [`decode_with_reads`], reading all of `input` at
    /// once.
    fn decode_with_options(options: &DecompressionOptions, input: &[u8]) -> Result<Vec<u8>> {
        decode_with_options_and_reads(options, input, |_| input.len())
    }

    /// Drives a session with `options` like [`decode_with_reads`].
    fn decode_with_options_and_reads(
        options: &DecompressionOptions,
        input: &[u8],
        read_end: impl Fn(usize) -> usize,
    ) -> Result<Vec<u8>> {
        decode_with_summary(options, input, read_end).map(|(decompressed, _)| decompressed)
    }

    /// Drives a session with `options` like [`decode_with_reads`], returning the output
    /// together with the summary of the session.
    fn decode_with_summary(
        options: &DecompressionOptions,
        input: &[u8],
        read_end: impl Fn(usize) -> usize,
    ) -> Result<(Vec<u8>, StreamSummary)> {
        let mut session = DecoderSession::new(options)?;
        let mut position = 0;
        let mut decompressed = Vec::new();

        loop {
            let outcome = session.run(options)?;
            decompressed.extend_from_slice(session.output_chunk(outcome.written));
            match outcome.action {
                RunAction::Continue => {}
                RunAction::Finished => return Ok((decompressed, session.summary())),
                RunAction::Read(mode) => {
                    let buffer = session.read_buffer_mut(options, mode)?;
                    let end = read_end(position).min(input.len());
                    let read = (end - position).min(buffer.len());
                    buffer[..read].copy_from_slice(&input[position..position + read]);
                    position += read;
                    session.commit_read(options, mode, read)?;
                }
            }
        }
    }

    /// Decodes `input` with reads that end at `split` and at the end of the input.
    fn decode_split_at(input: &[u8], split: usize) -> Result<Vec<u8>> {
        let read_end = |position| if position < split { split } else { input.len() };
        decode_with_reads(input, read_end)
    }

    /// Asserts that `input` decodes to `expected` however its reads are split.
    fn assert_decodes_with_any_reads(input: &[u8], expected: &[u8]) {
        for split in 1..=input.len() {
            let decompressed = decode_split_at(input, split);
            assert_eq!(
                decompressed.as_deref().ok(),
                Some(expected),
                "split at {split}: {decompressed:?}"
            );
        }

        let decompressed = decode_with_reads(input, |position| position + 1);
        assert_eq!(
            decompressed.as_deref().ok(),
            Some(expected),
            "one-byte reads: {decompressed:?}"
        );
    }

    /// Test that every concatenated lzip member is decoded wherever the reads end.
    #[test]
    fn lzip_members_are_decoded_across_read_boundaries() {
        assert_decodes_with_any_reads(TWO_LZIP_MEMBERS, HELLO_WORLD);

        let three_members = [LZIP_V1_MEMBER, LZIP_V0_MEMBER, TWO_LZIP_MEMBERS].concat();
        assert_decodes_with_any_reads(&three_members, &HELLO_WORLD.repeat(3));
    }

    /// Test that data after the last lzip member is ignored wherever the reads end.
    #[test]
    fn lzip_trailing_data_is_ignored_across_read_boundaries() {
        let garbage = [TWO_LZIP_MEMBERS, b"Trailing garbage\n"].concat();
        assert_decodes_with_any_reads(&garbage, HELLO_WORLD);

        assert_decodes_with_any_reads(LZIP_TRAILING_PARTIAL_MAGIC, HELLO_WORLD);

        for partial_magic in [&b"L"[..], b"LZ", b"LZI"] {
            let input = [TWO_LZIP_MEMBERS, partial_magic].concat();
            assert_decodes_with_any_reads(&input, HELLO_WORLD);
        }
    }

    /// Test that, like in liblzma, the bytes after the last lzip member that match the magic
    /// bytes count as consumed input wherever the reads end, unless only the first member is
    /// decoded.
    #[test]
    fn lzip_trailing_partial_magic_is_consumed() {
        let garbage = [TWO_LZIP_MEMBERS, b"Trailing garbage\n"].concat();
        let partial_magic = [TWO_LZIP_MEMBERS, b"LZ"].concat();
        let cases = [
            (&garbage[..], TWO_LZIP_MEMBERS.len()),
            (
                LZIP_TRAILING_PARTIAL_MAGIC,
                LZIP_TRAILING_PARTIAL_MAGIC.len() - 17,
            ),
            (&partial_magic, partial_magic.len()),
        ];
        for (input, consumed) in cases {
            for split in 1..=input.len() {
                let read_end = |position| if position < split { split } else { input.len() };
                let (_, summary) =
                    decode_with_summary(&concatenated_options(), input, read_end).unwrap();
                assert_eq!(summary.bytes_read, consumed as u64, "split at {split}");
            }
        }

        let options = concatenated_options().with_flags(Flags::empty());
        let (_, summary) =
            decode_with_summary(&options, LZIP_TRAILING_PARTIAL_MAGIC, |_| usize::MAX).unwrap();
        assert_eq!(
            summary.bytes_read,
            LZIP_TRAILING_PARTIAL_MAGIC.len() as u64 - 20
        );
    }

    /// Test that complete lzip magic bytes after a member start a member that must be valid,
    /// wherever the reads end.
    #[test]
    fn lzip_trailing_magic_is_rejected_across_read_boundaries() {
        for split in 1..=LZIP_TRAILING_MAGIC.len() {
            let result = decode_split_at(LZIP_TRAILING_MAGIC, split);
            assert!(
                matches!(result, Err(Error::Backend(BackendError::BufError))),
                "split at {split}: {result:?}"
            );
        }
    }

    /// Test that only automatic format detection waits for enough input to detect the format
    /// before creating the first decoder.
    #[test]
    fn only_auto_mode_waits_for_input_to_detect_format() {
        for (mode, waits) in [
            (DecodeMode::Auto, true),
            (DecodeMode::Xz, false),
            (DecodeMode::Lzma, false),
        ] {
            let options = concatenated_options().with_mode(mode);
            let mut session = DecoderSession::new(&options).unwrap();

            let buffer = session
                .read_buffer_mut(&options, ReadMode::Replace)
                .unwrap();
            buffer[..LZIP_HEADER_MAGIC.len()].copy_from_slice(&LZIP_HEADER_MAGIC);
            session
                .commit_read(&options, ReadMode::Replace, LZIP_HEADER_MAGIC.len())
                .unwrap();

            assert_eq!(session.bootstrapped, !waits, "{mode:?}");
            assert_ne!(session.format, InputFormat::Lzip, "{mode:?}");
        }
    }

    /// Compresses `data` in `format` with the default options.
    fn compressed(format: EncodeFormat, data: &[u8]) -> Vec<u8> {
        let mut compressed = Vec::new();
        let options = CompressionOptions::default()
            .with_format(format)
            .with_threads(Threading::Exact(1));
        compress(data, &mut compressed, &options).unwrap();
        compressed
    }

    /// Test that automatic format detection decodes `.xz` and `.lzma` input wherever the
    /// reads end, also when the first reads are too short to detect the format.
    #[test]
    fn auto_mode_detects_format_across_read_boundaries() {
        for format in [EncodeFormat::Xz, EncodeFormat::Lzma] {
            assert_decodes_with_any_reads(&compressed(format, HELLO_WORLD), HELLO_WORLD);
        }
    }

    /// Test that automatic format detection selects the decoder of the format of the input
    /// like upstream `xz`, so that it fails at the memory usage limit like the decode mode of
    /// that format, with the same memory usage: the multi-threaded decoder reports only the
    /// memory it has used, the others what the dictionary needs.
    #[test]
    fn auto_mode_uses_decoder_of_detected_format() {
        let limit = NonZeroU64::MIN;
        for (format, mode) in [
            (EncodeFormat::Xz, DecodeMode::Xz),
            (EncodeFormat::Lzma, DecodeMode::Lzma),
        ] {
            let input = compressed(format, HELLO_WORLD);
            let decode = |mode| {
                let options = concatenated_options()
                    .with_mode(mode)
                    .with_memlimit(limit)
                    .with_memlimit_stop(Some(limit));
                decode_with_options(&options, &input)
            };

            let auto = decode(DecodeMode::Auto);
            assert!(
                matches!(auto, Err(Error::MemlimitExceeded { limit: 1, .. })),
                "{format:?}: {auto:?}"
            );
            assert_eq!(
                format!("{auto:?}"),
                format!("{:?}", decode(mode)),
                "{format:?}"
            );
        }
    }

    /// Test that input after a `.lzma` stream is corrupt data with automatic format
    /// detection too, like upstream `xz`, unless decoding stops after the first stream.
    #[test]
    fn auto_mode_rejects_data_after_lzma_stream() {
        let input = [&compressed(EncodeFormat::Lzma, HELLO_WORLD)[..], b"garbage"].concat();

        let result = decode_with_options(&concatenated_options(), &input);
        assert!(
            matches!(result, Err(Error::Backend(BackendError::DataError))),
            "{result:?}"
        );

        let single_stream = concatenated_options().with_flags(Flags::empty());
        let result = decode_with_options(&single_stream, &input);
        assert_eq!(result.as_deref().ok(), Some(HELLO_WORLD), "{result:?}");
    }

    /// Test that finishing decodes every member still pending when the input ends.
    #[test]
    fn finish_decodes_members_pending_at_end_of_input() {
        let options = concatenated_options();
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
