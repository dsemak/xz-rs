//! High-level configuration builders for XZ compression and decompression operations.

use std::collections::BTreeMap;
use std::fmt;
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Arc;
use std::time::Duration;

use lzma_safe::decoder::options::{Flags as DecoderFlags, Options as DecoderMtOptions};
use lzma_safe::decoder::{Failure, Progress};
use lzma_safe::encoder::options::Options as EncoderMtOptions;
use lzma_safe::encoder::Progress as EncoderProgress;
use lzma_safe::{AloneEncoder, Decoder, Encoder, RawDecoder, RawEncoder, Stream};

pub use lzma_safe::decoder::options::Flags;
pub use lzma_safe::encoder::options::{
    encoder_filters_help, encoder_filters_string, mt_block_size, parse_filter_chain,
    raw_decoder_memusage, BcjOptions, Compression, DeltaOptions, FilterChainError, FilterConfig,
    FilterOptions, FilterType, IntegrityCheck, LzmaOptions,
};

/// LZMA1 encoder tuning options exposed for `.lzma` (`LZMA_Alone`) usage.
pub mod lzma1 {
    pub use lzma_safe::encoder::options::{Lzma1Options, MatchFinder, Mode};
}

use crate::config::DecodeMode;
use crate::config::{EncodeFormat, StreamSummary, UnknownInputPolicy};
use crate::error::{BackendError, Error, Result};
use crate::header::InputFormat;
use crate::threading::{sanitize_threads, Threading};

mod memlimit;

pub use memlimit::{default_mt_memlimit, total_ram, MemlimitAdjustment, MemoryUsage};

const DEFAULT_INPUT_BUFFER: usize = 64 * 1024;
const DEFAULT_OUTPUT_BUFFER: usize = 64 * 1024;

/// Configuration builder for XZ compression operations.
#[derive(Debug, Clone)]
pub struct CompressionOptions {
    level: Compression,
    /// Integrity check, or `None` to use the default of the output format.
    check: Option<IntegrityCheck>,
    threads: Threading,
    /// Whether the `.xz` encoder is multi-threaded even with one thread.
    force_mt: bool,
    block_size: Option<NonZeroU64>,
    /// Blocks to start, see [`Self::with_block_list`].
    block_list: Vec<BlockListEntry>,
    /// Filter chains of the Blocks by number, see [`Self::with_block_filters`].
    block_filters: BTreeMap<u32, Vec<FilterConfig>>,
    /// Whether a read that times out flushes the encoder, see [`Self::with_flush_on_timeout`].
    flush_on_timeout: bool,
    timeout: Option<Duration>,
    abort_check: Option<AbortCheck>,
    filters: Vec<FilterConfig>,
    format: EncodeFormat,
    lzma1: Option<lzma1::Lzma1Options>,
    memlimit: Option<NonZeroU64>,
    auto_adjust: bool,
    input_buffer_size: NonZeroUsize,
    output_buffer_size: NonZeroUsize,
}

impl Default for CompressionOptions {
    fn default() -> Self {
        Self {
            level: Compression::Level6,
            check: None,
            threads: Threading::Auto,
            force_mt: false,
            block_size: None,
            block_list: Vec::new(),
            block_filters: BTreeMap::new(),
            flush_on_timeout: false,
            timeout: None,
            abort_check: None,
            filters: Vec::new(),
            format: EncodeFormat::Xz,
            lzma1: None,
            memlimit: None,
            auto_adjust: true,
            input_buffer_size: NonZeroUsize::new(DEFAULT_INPUT_BUFFER).unwrap(),
            output_buffer_size: NonZeroUsize::new(DEFAULT_OUTPUT_BUFFER).unwrap(),
        }
    }
}

/// A Block of `.xz` output in the list set with [`CompressionOptions::with_block_list`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockListEntry {
    /// Number of the filter chain of the Block, where 0 is the default filter chain and the
    /// others are set with [`CompressionOptions::with_block_filters`]
    pub chain: u32,
    /// Uncompressed size of the Block in bytes, where [`NonZeroU64::MAX`] means all the rest
    /// of the input
    pub size: NonZeroU64,
}

/// Callback set with [`CompressionOptions::with_abort_check`] or
/// [`DecompressionOptions::with_abort_check`] that tells whether to stop.
#[derive(Clone)]
pub(crate) struct AbortCheck(Arc<dyn Fn() -> bool + Send + Sync>);

impl AbortCheck {
    /// Returns `true` if the operation must be stopped.
    pub(crate) fn is_requested(&self) -> bool {
        (self.0)()
    }
}

impl fmt::Debug for AbortCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AbortCheck(..)")
    }
}

/// Callback set with [`DecompressionOptions::with_unsupported_check_handler`] that learns
/// about the Streams whose integrity check isn't supported.
#[derive(Clone)]
pub(crate) struct UnsupportedCheckHandler(Arc<dyn Fn(u32, StreamSummary) + Send + Sync>);

impl UnsupportedCheckHandler {
    /// Reports a Stream whose integrity check with the Check ID `check_id` isn't supported,
    /// reached at `position`.
    pub(crate) fn report(&self, check_id: u32, position: StreamSummary) {
        (self.0)(check_id, position);
    }
}

impl fmt::Debug for UnsupportedCheckHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UnsupportedCheckHandler(..)")
    }
}

/// Encoder built from [`CompressionOptions`].
pub(crate) enum BuiltEncoder {
    Xz {
        encoder: Encoder,
        /// Whether this is the multi-threaded encoder
        multithreaded: bool,
        /// Filter chains of the Blocks by number, fitted to the memory usage limit
        chains: BTreeMap<u32, Vec<FilterConfig>>,
    },
    Lzma(AloneEncoder),
    Raw(RawEncoder),
}

impl BuiltEncoder {
    /// Advances the encoder by one step like [`Encoder::process_with_status`].
    ///
    /// Only the `.xz` encoder supports all flushing actions. The raw encoder supports
    /// [`lzma_safe::Action::SyncFlush`] if its filter chain does.
    pub(crate) fn process(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        action: lzma_safe::Action,
    ) -> std::result::Result<EncoderProgress, lzma_safe::Error> {
        let (bytes_read, bytes_written) = match self {
            BuiltEncoder::Xz { encoder, .. } => {
                return encoder.process_with_status(input, output, action);
            }
            BuiltEncoder::Raw(enc) => return enc.process_with_status(input, output, action),
            BuiltEncoder::Lzma(enc) => enc.process(input, output, action)?,
        };
        Ok(EncoderProgress {
            bytes_read,
            bytes_written,
            completed: self.is_finished(),
        })
    }

    /// Changes the filter chain of the `.xz` encoder to `chain`, which must be one of the
    /// chains of the Blocks, for the following Blocks.
    ///
    /// # Errors
    ///
    /// Returns the error of liblzma if the chain can't be changed.
    pub(crate) fn change_chain(&mut self, chain: u32) -> Result<()> {
        match self {
            BuiltEncoder::Xz {
                encoder, chains, ..
            } => match chains.get(&chain) {
                Some(filters) => encoder.update_filters(filters).map_err(Error::from),
                None => Err(Error::InvalidOption(missing_chain_message(chain))),
            },
            BuiltEncoder::Lzma(_) | BuiltEncoder::Raw(_) => {
                Err(Error::Backend(BackendError::ProgError))
            }
        }
    }

    /// Returns the input the encoder has processed and how far the output it has produced
    /// runs ahead of the output it has returned, as `(progress_in, unreturned_out)`.
    ///
    /// The multi-threaded `.xz` encoder buffers input that its threads haven't compressed
    /// yet and output that it hasn't returned yet (see [`Encoder::progress`]). The other
    /// encoders process all the input they consume and return all the output they produce.
    pub(crate) fn progress(&mut self) -> (u64, u64) {
        match self {
            BuiltEncoder::Xz { encoder, .. } => {
                let (progress_in, progress_out) = encoder.progress();
                (
                    progress_in,
                    progress_out.saturating_sub(encoder.total_out()),
                )
            }
            BuiltEncoder::Lzma(enc) => (enc.total_in(), 0),
            BuiltEncoder::Raw(enc) => (enc.total_in(), 0),
        }
    }

    pub(crate) fn is_finished(&self) -> bool {
        match self {
            BuiltEncoder::Xz { encoder, .. } => encoder.is_finished(),
            BuiltEncoder::Lzma(enc) => enc.is_finished(),
            BuiltEncoder::Raw(enc) => enc.is_finished(),
        }
    }
}

/// Decoder built from [`DecompressionOptions`].
pub(crate) enum BuiltDecoder {
    Standard(Decoder),
    Raw(RawDecoder),
}

impl BuiltDecoder {
    /// Advances the decoder by one step, reporting its status like
    /// [`Decoder::process_with_status`].
    ///
    /// # Errors
    ///
    /// Returns the error of the decoder together with the input consumed and the output
    /// produced by the step before the error was detected.
    pub(crate) fn process(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        action: lzma_safe::Action,
    ) -> std::result::Result<Progress, Failure> {
        match self {
            BuiltDecoder::Standard(dec) => dec.process_with_status(input, output, action),
            BuiltDecoder::Raw(dec) => dec.process_with_status(input, output, action),
        }
    }

    pub(crate) fn is_finished(&self) -> bool {
        match self {
            BuiltDecoder::Standard(dec) => dec.is_finished(),
            BuiltDecoder::Raw(dec) => dec.is_finished(),
        }
    }

    /// Returns how far the progress of the decoder lags behind the input passed to it and
    /// runs ahead of the output it has returned, as `(unprocessed_in, unreturned_out)`.
    ///
    /// The multi-threaded decoder buffers input that its threads haven't decoded yet and
    /// output that it hasn't returned yet (see [`Decoder::progress`]). The other decoders
    /// process all the input they consume and return all the output they produce.
    pub(crate) fn progress_backlog(&mut self) -> (u64, u64) {
        match self {
            BuiltDecoder::Standard(dec) => {
                let (progress_in, progress_out) = dec.progress();
                (
                    dec.total_in().saturating_sub(progress_in),
                    progress_out.saturating_sub(dec.total_out()),
                )
            }
            BuiltDecoder::Raw(_) => (0, 0),
        }
    }

    /// Converts an error returned by [`Self::process`] into the crate error.
    ///
    /// [`BackendError::MemLimitError`] becomes [`Error::MemlimitExceeded`] with the memory
    /// usage the decoder needs, which upstream `xz` reports after the error.
    pub(crate) fn error(&self, err: BackendError) -> Error {
        match (self, err) {
            (BuiltDecoder::Standard(dec), BackendError::MemLimitError) => Error::MemlimitExceeded {
                required: dec.memusage(),
                limit: dec.memlimit(),
            },
            _ => Error::Backend(err),
        }
    }
}

impl CompressionOptions {
    /// Sets the compression level (preset).
    ///
    /// Compression levels balance between speed and compression ratio:
    ///
    /// - `Level0-Level3`: Fast compression, lower ratios
    /// - `Level4-Level6`: Balanced (Level6 is default)
    /// - `Level7-Level9`: Slower compression, higher ratios
    #[must_use]
    pub fn with_level(mut self, level: Compression) -> Self {
        self.level = level;
        self
    }

    /// Sets the integrity check algorithm for the compressed stream.
    ///
    /// Available options:
    ///
    /// - `None`: No integrity check (fastest, least secure)
    /// - `Crc32`: Fast CRC32 checksum
    /// - `Crc64`: Balanced CRC64 checksum (default for [`EncodeFormat::Xz`])
    /// - `Sha256`: Cryptographic SHA-256 hash (slowest, most secure)
    ///
    /// If no check is set, `.xz` output uses `Crc64`, like upstream `xz`. The
    /// [`EncodeFormat::Lzma`] and [`EncodeFormat::Raw`] formats can't store an integrity
    /// check, so they use none by default and building the encoder fails if any check other
    /// than `None` is set.
    #[must_use]
    pub fn with_check(mut self, check: IntegrityCheck) -> Self {
        self.check = Some(check);
        self
    }

    /// Configures the threading strategy for compression.
    ///
    /// - `Threading::Auto`: Automatically choose a safe thread count
    /// - `Threading::Exact(n)`: Use exactly `n` threads (subject to system limits)
    #[must_use]
    pub fn with_threads(mut self, threads: Threading) -> Self {
        self.threads = threads;
        self
    }

    /// Sets whether the `.xz` encoder is the multi-threaded one even if only one thread is
    /// used (default `false`), like with `xz --threads=+1`.
    ///
    /// The multi-threaded encoder splits the input into blocks, so its output differs from
    /// that of the single-threaded encoder.
    #[must_use]
    pub fn with_force_mt(mut self, force_mt: bool) -> Self {
        self.force_mt = force_mt;
        self
    }

    /// Sets the size of the Blocks of `.xz` output in bytes of uncompressed data, like
    /// `xz --block-size`.
    ///
    /// Block size affects both compression ratio and memory usage:
    ///
    /// - Larger blocks: Better compression ratio, more memory usage
    /// - Smaller blocks: Lower memory usage, potentially worse compression
    ///
    /// The multi-threaded encoder splits the input into Blocks of this size, and the
    /// single-threaded encoder starts a new Block whenever this much input has been
    /// compressed into the current one. If `None` (default), the multi-threaded encoder uses
    /// a size determined by the filter chain, and the single-threaded encoder puts all input
    /// into one Block unless [`Self::with_block_list`] is used.
    #[must_use]
    pub fn with_block_size(mut self, block_size: Option<NonZeroU64>) -> Self {
        self.block_size = block_size;
        self
    }

    /// Sets the sizes and filter chains of the Blocks of `.xz` output, like `xz --block-list`
    /// (default none).
    ///
    /// A new Block is started after each of the given sizes of uncompressed data in turn,
    /// and once the list has been used up, after every last size. A size of
    /// [`NonZeroU64::MAX`] puts all the rest of the input into one Block. Blocks of the
    /// single-threaded encoder larger than the size set with [`Self::with_block_size`] are
    /// split further.
    ///
    /// Each Block is compressed with its filter chain: 0 is the default filter chain (see
    /// [`Self::with_filters`]), and the others are those set with
    /// [`Self::with_block_filters`]. Like upstream, only the chains of the list are used,
    /// and building the encoder fails if one of them is not set.
    ///
    /// Unless a Block size is set, the Block size of the multi-threaded encoder is the largest
    /// default Block size of the filter chains (see
    /// [`lzma_safe::encoder::options::mt_block_size`]), reduced to the largest size in the
    /// list, which saves memory, like upstream `xz` does.
    #[must_use]
    pub fn with_block_list(mut self, block_list: Vec<BlockListEntry>) -> Self {
        self.block_list = block_list;
        self
    }

    /// Sets the filter chain `chain`, which the Blocks of the list set with
    /// [`Self::with_block_list`] can use, like `xz --filters1` to `--filters9` set the chains
    /// 1 to 9. Setting chain 0 has no effect, as it is the default filter chain.
    ///
    /// The encoder changes the filter chain between Blocks, so the chains can be used only
    /// with `.xz` output.
    #[must_use]
    pub fn with_block_filters(mut self, chain: u32, filters: Vec<FilterConfig>) -> Self {
        if chain != 0 {
            self.block_filters.insert(chain, filters);
        }
        self
    }

    /// Sets whether a read of the input that fails with the error of
    /// [`crate::pipeline::FlushTimeout`] flushes the `.xz` encoder instead of failing
    /// compression (default `false`).
    ///
    /// This is how `xz --flush-timeout` is implemented: a reader that times out when no
    /// input has arrived for a while makes all the input read so far get compressed and
    /// written to the writer, which is then flushed, so that the output can be decompressed
    /// up to that point. Reading then continues.
    ///
    /// The multi-threaded encoder can't flush, so the single-threaded one is used. Flushing
    /// also requires that all filters in the chain support it, which only LZMA2 and Delta
    /// do.
    #[must_use]
    pub fn with_flush_on_timeout(mut self, flush_on_timeout: bool) -> Self {
        self.flush_on_timeout = flush_on_timeout;
        self
    }

    /// Returns the Block size set with [`Self::with_block_size`] and the list set with
    /// [`Self::with_block_list`].
    pub(crate) fn block_sizes(&self) -> (Option<NonZeroU64>, &[BlockListEntry]) {
        (self.block_size, &self.block_list)
    }

    /// Returns `true` if a read that times out flushes the encoder (see
    /// [`Self::with_flush_on_timeout`]).
    pub(crate) fn flushes_on_timeout(&self) -> bool {
        self.flush_on_timeout
    }

    /// Sets a timeout for multi-threaded compression operations.
    ///
    /// This timeout applies to internal synchronization in the multi-threaded
    /// encoder. It does not limit the total compression time, but rather prevents
    /// indefinite blocking on thread coordination.
    ///
    /// If `None` (default), no timeout is applied. This setting only affects
    /// multi-threaded compression.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets a callback that is called before each step of the encoder and stops compression
    /// with [`Error::Aborted`] once it returns `true`.
    ///
    /// Without a timeout (see [`Self::with_timeout`]), a step of the multi-threaded encoder
    /// can wait until a worker thread has compressed a whole block, so the callback may not
    /// be called for a long time. With a timeout, it is called at least that often.
    #[must_use]
    pub fn with_abort_check(mut self, check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.abort_check = Some(AbortCheck(Arc::new(check)));
        self
    }

    /// Sets a custom filter chain (advanced usage).
    ///
    /// Filters define the compression algorithm and its parameters. By default,
    /// filters are chosen based on the compression level preset: LZMA2 with the options of
    /// the preset, and with [`EncodeFormat::Raw`], LZMA1 if LZMA1 options are set (see
    /// [`Self::with_lzma1_options`]).
    ///
    /// The `.xz` and raw formats use the chain. The [`EncodeFormat::Lzma`] format supports
    /// only LZMA1, whose options are set with [`Self::with_lzma1_options`] instead.
    ///
    /// # Warning
    ///
    /// Custom filter chains require deep understanding of LZMA2 compression.
    /// Incorrect filter configurations can result in poor compression ratios
    /// or compression failures. Most users should rely on compression level presets.
    #[must_use]
    pub fn with_filters(mut self, filters: Vec<FilterConfig>) -> Self {
        self.filters = filters;
        self
    }

    /// Selects the output container format.
    #[must_use]
    pub fn with_format(mut self, format: EncodeFormat) -> Self {
        self.format = format;
        self
    }

    /// Sets explicit LZMA1 parameters, used by [`EncodeFormat::Lzma`] and, without a custom
    /// filter chain (see [`Self::with_filters`]), by [`EncodeFormat::Raw`].
    ///
    /// If not specified, the `.lzma` format derives the LZMA1 options from the selected
    /// compression preset.
    #[must_use]
    pub fn with_lzma1_options(mut self, options: Option<lzma1::Lzma1Options>) -> Self {
        self.lzma1 = options;
        self
    }

    /// Sets the memory usage limit for compression.
    ///
    /// Like upstream `xz`, if the multi-threaded encoder would need more memory, the number of
    /// threads is reduced first. If even one thread needs too much, the single-threaded
    /// encoder is used instead, and if that is not enough either, the dictionary size of the
    /// LZMA1 or LZMA2 filter is reduced. Both of these change the compressed output, so they
    /// can be disabled with [`Self::with_auto_adjust`]. The single-threaded encoder ignores
    /// the timeout setting. With [`EncodeFormat::Raw`], the settings are never adjusted.
    ///
    /// If `None` (default), the memory usage isn't limited, except that with
    /// [`Threading::Auto`] the number of threads is reduced to keep the memory usage of the
    /// multi-threaded encoder within a quarter of the physical memory if possible.
    ///
    /// Use [`Self::memlimit_adjustments`] to find out how the settings are adjusted.
    #[must_use]
    pub fn with_memlimit(mut self, limit: Option<NonZeroU64>) -> Self {
        self.memlimit = limit;
        self
    }

    /// Sets whether settings that change the compressed output may be adjusted to meet the
    /// memory usage limit set with [`Self::with_memlimit`] (default `true`).
    ///
    /// The number of threads of the multi-threaded encoder is reduced either way.
    #[must_use]
    pub fn with_auto_adjust(mut self, auto_adjust: bool) -> Self {
        self.auto_adjust = auto_adjust;
        self
    }

    /// Sets the input buffer size for reading source data.
    ///
    /// Larger buffers can improve performance by reducing the number of read
    /// operations, but use more memory. The default (64KB) works well for most cases.
    #[must_use]
    pub fn with_input_buffer_size(mut self, size: NonZeroUsize) -> Self {
        self.input_buffer_size = size;
        self
    }

    /// Sets the output buffer size for compressed data.
    ///
    /// This buffer holds compressed data before it's written to the output.
    /// Larger buffers can improve performance by reducing write operations.
    #[must_use]
    pub fn with_output_buffer_size(mut self, size: NonZeroUsize) -> Self {
        self.output_buffer_size = size;
        self
    }

    pub(crate) fn build_encoder(&self) -> Result<BuiltEncoder> {
        match self.format {
            EncodeFormat::Xz => self.build_xz_encoder(),
            EncodeFormat::Lzma => self.build_lzma_encoder().map(BuiltEncoder::Lzma),
            EncodeFormat::Raw => self.build_raw_encoder().map(BuiltEncoder::Raw),
        }
    }

    fn build_xz_encoder(&self) -> Result<BuiltEncoder> {
        let setup = self.xz_setup()?;
        let stream = Stream::default();

        let initial = self.initial_chain();
        let filters = setup
            .chains
            .get(&initial)
            .ok_or_else(|| Error::InvalidOption(missing_chain_message(initial)))?;
        let multithreaded = setup.threads.is_some();
        let result = match setup.threads {
            Some(threads) => {
                Encoder::new_mt(self.mt_options(threads, filters, &setup.chains), stream)
            }
            None => Encoder::new_with_filters(filters.clone(), self.xz_check(), stream),
        };
        let encoder = result.map_err(Error::from)?;
        Ok(BuiltEncoder::Xz {
            encoder,
            multithreaded,
            chains: setup.chains,
        })
    }

    /// Returns the number of the filter chain of the first Block.
    fn initial_chain(&self) -> u32 {
        self.block_list.first().map_or(0, |entry| entry.chain)
    }

    /// Returns the filter chains of the Blocks by number: those of the Block list (see
    /// [`Self::with_block_list`]), or only the default one without a list.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidOption`] if a chain of the list isn't set, and the error of
    /// the preset if the default chain is the preset and it isn't supported.
    pub(super) fn block_chains(&self) -> Result<BTreeMap<u32, Vec<FilterConfig>>> {
        let mut numbers: Vec<u32> = self.block_list.iter().map(|entry| entry.chain).collect();
        if numbers.is_empty() {
            numbers.push(0);
        }
        numbers
            .into_iter()
            .map(|chain| {
                let filters = match chain {
                    0 if self.filters.is_empty() => memlimit::preset_filters(self.level)?,
                    0 => self.filters.clone(),
                    _ => self
                        .block_filters
                        .get(&chain)
                        .cloned()
                        .ok_or_else(|| Error::InvalidOption(missing_chain_message(chain)))?,
                };
                Ok((chain, filters))
            })
            .collect()
    }

    /// Returns the integrity check of the `.xz` encoder.
    fn xz_check(&self) -> IntegrityCheck {
        self.check.unwrap_or(IntegrityCheck::Crc64)
    }

    /// Returns `true` if an integrity check other than `None` has been set, which the
    /// `.lzma` and raw formats can't store.
    fn stores_check(&self) -> bool {
        self.check
            .is_some_and(|check| check != IntegrityCheck::None)
    }

    /// Returns the number of threads to use, which is at least one.
    fn thread_count(&self) -> Result<u32> {
        match sanitize_threads(self.threads) {
            Ok(count) => Ok(count.max(1)),
            Err(Error::InvalidThreadCount { maximum, .. }) => Ok(maximum.max(1)),
            Err(other) => Err(other),
        }
    }

    /// Returns the options of the multi-threaded `.xz` encoder using `threads` threads and
    /// the filter chain `filters`, where `chains` are the filter chains of the Blocks (see
    /// [`Self::block_chains`]).
    fn mt_options(
        &self,
        threads: u32,
        filters: &[FilterConfig],
        chains: &BTreeMap<u32, Vec<FilterConfig>>,
    ) -> EncoderMtOptions {
        let mut options = EncoderMtOptions::default()
            .with_level(self.level)
            .with_check(self.xz_check())
            .with_threads(threads)
            .with_filters(filters.to_vec());

        if let Some(block_size) = self.mt_block_size(chains) {
            options = options.with_block_size(block_size);
        }

        if let Some(timeout) = self.timeout {
            options = options.with_timeout(duration_to_timeout(timeout));
        }

        options
    }

    /// Returns the Block size of the multi-threaded encoder with the filter chains of the
    /// Blocks `chains`, or `None` for the default of the chain.
    ///
    /// Without an explicit Block size, upstream `xz` uses the largest default Block size of
    /// the chains of the Block list, reduced to the largest size in the list, since larger
    /// Blocks would only waste memory.
    fn mt_block_size(&self, chains: &BTreeMap<u32, Vec<FilterConfig>>) -> Option<u64> {
        if let Some(block_size) = self.block_size {
            return Some(block_size.get());
        }

        let largest = self.block_list.iter().map(|entry| entry.size.get()).max()?;
        // Invalid filter chains are reported when the encoder is initialized.
        let default = chains
            .values()
            .filter_map(|filters| lzma_safe::encoder::options::mt_block_size(filters))
            .max()?;
        Some(default.min(largest))
    }

    fn build_lzma_encoder(&self) -> Result<AloneEncoder> {
        if self.stores_check() {
            return Err(Error::InvalidOption(
                "integrity checks are not supported in .lzma format".into(),
            ));
        }
        if let Threading::Exact(requested) = self.threads {
            if requested > 1 {
                return Err(Error::ThreadingUnsupported {
                    requested,
                    mode: DecodeMode::Lzma,
                });
            }
        }
        if self.block_size.is_some() || !self.block_list.is_empty() {
            return Err(Error::InvalidOption(
                "block size is not supported in .lzma format".into(),
            ));
        }
        if self.flush_on_timeout {
            return Err(Error::InvalidOption(
                "flushing is not supported in .lzma format".into(),
            ));
        }
        if self.timeout.is_some() {
            return Err(Error::InvalidOption(
                "timeout is not supported in .lzma format".into(),
            ));
        }
        if !self.filters.is_empty() {
            return Err(Error::InvalidOption(
                "custom filter chains are not supported in .lzma format".into(),
            ));
        }

        let (options, _) = self.fit_lzma1_to_memlimit(self.alone_lzma1_options()?, true)?;
        AloneEncoder::new(options, Stream::default()).map_err(Error::from)
    }

    /// Returns the LZMA1 options of the `.lzma` encoder.
    fn alone_lzma1_options(&self) -> Result<lzma1::Lzma1Options> {
        match self.lzma1.clone() {
            Some(options) => Ok(options),
            None => lzma1::Lzma1Options::from_preset(self.level).map_err(Error::from),
        }
    }

    fn build_raw_encoder(&self) -> Result<RawEncoder> {
        if self.stores_check() {
            return Err(Error::InvalidOption(
                "integrity checks are not supported in raw format".into(),
            ));
        }
        if let Threading::Exact(requested) = self.threads {
            if requested > 1 {
                return Err(Error::InvalidOption(
                    "multi-threaded compression is not supported in raw format".into(),
                ));
            }
        }
        if self.block_size.is_some() || !self.block_list.is_empty() {
            return Err(Error::InvalidOption(
                "block size is not supported in raw format".into(),
            ));
        }
        if self.timeout.is_some() {
            return Err(Error::InvalidOption(
                "timeout is not supported in raw format".into(),
            ));
        }
        let filters = self.raw_filters()?;
        // Only LZMA2 and Delta support flushing.
        let flushable = filters
            .iter()
            .all(|filter| matches!(filter.filter_type, FilterType::Lzma2 | FilterType::Delta));
        if self.flush_on_timeout && !flushable {
            return Err(Error::InvalidOption(
                "flushing is not supported by the filter chain".into(),
            ));
        }

        let filters = self.fit_raw_filters_to_memlimit(filters)?;
        RawEncoder::new(&filters, Stream::default()).map_err(Error::from)
    }

    /// Returns the filter chain of the raw encoder: the custom one (see
    /// [`Self::with_filters`]), LZMA1 with the options set with
    /// [`Self::with_lzma1_options`], or LZMA2 with the options of the preset.
    pub(super) fn raw_filters(&self) -> Result<Vec<FilterConfig>> {
        if !self.filters.is_empty() {
            return Ok(self.filters.clone());
        }
        match &self.lzma1 {
            Some(lzma1) => Ok(vec![FilterConfig {
                filter_type: FilterType::Lzma1,
                options: Some(FilterOptions::Lzma(LzmaOptions::from(lzma1))),
            }]),
            None => memlimit::preset_filters(self.level),
        }
    }

    pub(crate) fn input_capacity(&self) -> usize {
        self.input_buffer_size.get()
    }

    pub(crate) fn output_capacity(&self) -> usize {
        self.output_buffer_size.get()
    }

    /// Returns the callback set with [`Self::with_abort_check`], if any.
    pub(crate) fn abort_check(&self) -> Option<AbortCheck> {
        self.abort_check.clone()
    }
}

/// Configuration builder for XZ decompression operations with security-focused defaults.
#[derive(Debug, Clone)]
pub struct DecompressionOptions {
    threads: Threading,
    memlimit: NonZeroU64,
    memlimit_stop: Option<NonZeroU64>,
    flags: DecoderFlags,
    mode: DecodeMode,
    unknown_input_policy: UnknownInputPolicy,
    raw_filters: Vec<FilterConfig>,
    timeout: Option<Duration>,
    abort_check: Option<AbortCheck>,
    unsupported_check_handler: Option<UnsupportedCheckHandler>,
    input_buffer_size: NonZeroUsize,
    output_buffer_size: NonZeroUsize,
}

impl Default for DecompressionOptions {
    fn default() -> Self {
        Self {
            threads: Threading::Auto,
            memlimit: NonZeroU64::new(256 * 1024 * 1024).unwrap(),
            memlimit_stop: None,
            flags: DecoderFlags::CONCATENATED,
            mode: DecodeMode::Auto,
            unknown_input_policy: UnknownInputPolicy::Error,
            raw_filters: Vec::new(),
            timeout: None,
            abort_check: None,
            unsupported_check_handler: None,
            input_buffer_size: NonZeroUsize::new(DEFAULT_INPUT_BUFFER).unwrap(),
            output_buffer_size: NonZeroUsize::new(DEFAULT_OUTPUT_BUFFER).unwrap(),
        }
    }
}

impl DecompressionOptions {
    /// Configures the threading strategy for decompression.
    ///
    /// - `Threading::Auto`: Automatically choose a safe thread count
    /// - `Threading::Exact(n)`: Use exactly `n` threads (subject to format limitations)
    #[must_use]
    pub fn with_threads(mut self, threads: Threading) -> Self {
        self.threads = threads;
        self
    }

    /// Sets the soft memory limit for decompression.
    ///
    /// This is the preferred memory limit of multi-threaded decompression (of `.xz` input
    /// in [`DecodeMode::Xz`] and [`DecodeMode::Auto`]): when exceeded, the decoder falls
    /// back to using fewer threads or single-threaded operation to reduce memory usage. It
    /// never makes decompression fail by itself, apart from being the hard limit too when
    /// [`Self::with_memlimit_stop`] is `None`. Single-threaded decompression uses only the
    /// hard limit.
    ///
    /// The default is 256 MiB.
    #[must_use]
    pub fn with_memlimit(mut self, limit: NonZeroU64) -> Self {
        self.memlimit = limit;
        self
    }

    /// Sets the hard memory limit for decompression.
    ///
    /// If memory usage exceeds this limit, decompression fails with
    /// [`Error::MemlimitExceeded`] in every decode mode. This provides a hard boundary
    /// against memory exhaustion attacks. In [`DecodeMode::Raw`], the memory usage of the
    /// filter chain is known in advance, so building the decoder fails with
    /// [`Error::MemlimitTooLow`] instead, like upstream `xz` does.
    ///
    /// If `None` (default), the hard limit equals the soft limit (see
    /// [`Self::with_memlimit`]). The hard limit must be greater than or equal to the soft
    /// limit. Use [`NonZeroU64::MAX`] to disable the hard limit.
    #[must_use]
    pub fn with_memlimit_stop(mut self, limit: Option<NonZeroU64>) -> Self {
        self.memlimit_stop = limit;
        self
    }

    /// Sets decoder flags to control parsing behavior.
    ///
    /// Available flags:
    ///
    /// - `CONCATENATED`: Decode the whole input instead of stopping after the first stream
    /// - `IGNORE_CHECK`: Skip integrity check verification (not recommended)
    ///
    /// The default is `CONCATENATED`, which handles the input like upstream `xz` does unless
    /// `--single-stream` is used: all concatenated `.xz` streams and `.lz` members are
    /// decoded, and the `.lzma` and raw formats, which can't be concatenated, fail with
    /// [`BackendError::DataError`] if any input follows their stream. Without it, decoding
    /// stops after the first stream or member and the remaining input is ignored. Flags set
    /// here replace the default rather than being added to it.
    ///
    /// # Warning
    ///
    /// Using `IGNORE_CHECK` disables integrity verification and should only be used
    /// when you have other means of ensuring data integrity.
    #[must_use]
    pub fn with_flags(mut self, flags: DecoderFlags) -> Self {
        self.flags = flags;
        self
    }

    /// Selects the decompression format and decoder type.
    ///
    /// Available modes:
    ///
    /// - `DecodeMode::Auto`: Automatically detect XZ, legacy `.lzma` or lzip `.lz` format
    ///   (multi-threading applies to XZ input only)
    /// - `DecodeMode::Xz`: Force XZ format parsing (supports multi-threading)
    /// - `DecodeMode::Lzma`: Force LZMA format parsing (single-threaded only)
    /// - `DecodeMode::Lzip`: Force lzip format parsing (single-threaded only)
    #[must_use]
    pub fn with_mode(mut self, mode: DecodeMode) -> Self {
        self.mode = mode;
        self
    }

    /// Controls how input that doesn't look like a container of the selected mode is handled.
    #[must_use]
    pub fn with_unknown_input_policy(mut self, policy: UnknownInputPolicy) -> Self {
        self.unknown_input_policy = policy;
        self
    }

    /// Sets explicit LZMA1 filter parameters for raw decoding, which sets the filter chain
    /// (see [`Self::with_raw_filters`]) to LZMA1 with these options, or clears it if `None`.
    #[must_use]
    pub fn with_raw_lzma1_options(mut self, options: Option<lzma1::Lzma1Options>) -> Self {
        self.raw_filters = options
            .map(|options| {
                vec![FilterConfig {
                    filter_type: FilterType::Lzma1,
                    options: Some(FilterOptions::Lzma(LzmaOptions::from(&options))),
                }]
            })
            .unwrap_or_default();
        self
    }

    /// Sets the filter chain that raw data was compressed with, which raw decoding requires
    /// (see [`DecodeMode::Raw`]).
    #[must_use]
    pub fn with_raw_filters(mut self, filters: Vec<FilterConfig>) -> Self {
        self.raw_filters = filters;
        self
    }

    /// Sets a timeout for multi-threaded decompression operations.
    ///
    /// This timeout applies to internal thread coordination in the multi-threaded
    /// decoder. It does not limit the total decompression time, but prevents
    /// indefinite blocking on thread synchronization.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets a callback that is called before each step of the decoder and stops
    /// decompression with [`Error::Aborted`] once it returns `true`.
    ///
    /// Without a timeout (see [`Self::with_timeout`]), a step of the multi-threaded decoder
    /// can wait until a worker thread has decoded a large part of a Block, so the callback
    /// may not be called for a long time. With a timeout, it is called at least that often.
    #[must_use]
    pub fn with_abort_check(mut self, check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.abort_check = Some(AbortCheck(Arc::new(check)));
        self
    }

    /// Sets a callback that is called with the Check ID of each `.xz` Stream whose integrity
    /// check isn't supported by liblzma and so isn't verified, in input order.
    ///
    /// liblzma reports such Streams only if the decoder flags include
    /// [`DecoderFlags::UNSUPPORTED_CHECK`] (see [`Self::with_flags`]). The callback is called
    /// as soon as the decoder has read the Stream Header, so it also learns about the Streams
    /// met before decompression fails, which upstream `xz` warns about before reporting the
    /// error. Asynchronous decompression calls it on the thread of the decoder.
    ///
    /// The callback is also passed the position at which the Stream Header has been read:
    /// the input the decoder has consumed so far, including the Stream Header, and the output
    /// it has produced so far, like the progress indicator of upstream `xz` shows them before
    /// the warning.
    #[must_use]
    pub fn with_unsupported_check_handler(
        mut self,
        handler: impl Fn(u32, StreamSummary) + Send + Sync + 'static,
    ) -> Self {
        self.unsupported_check_handler = Some(UnsupportedCheckHandler(Arc::new(handler)));
        self
    }

    /// Sets the input buffer size for reading compressed data.
    ///
    /// Larger buffers can improve performance by reducing the number of read
    /// operations, but use more memory. The default (64KB) works well for most cases.
    #[must_use]
    pub fn with_input_buffer_size(mut self, size: NonZeroUsize) -> Self {
        self.input_buffer_size = size;
        self
    }

    /// Sets the output buffer size for decompressed data.
    ///
    /// This buffer holds decompressed data before it's written to the output.
    /// Larger buffers can improve performance by reducing write operations.
    #[must_use]
    pub fn with_output_buffer_size(mut self, size: NonZeroUsize) -> Self {
        self.output_buffer_size = size;
        self
    }

    /// Checks the options by building a decoder without decoding anything.
    ///
    /// In [`DecodeMode::Raw`], this includes checking the memory usage of the filter chain
    /// against the hard memory usage limit (see [`Self::with_memlimit_stop`]), like upstream
    /// `xz` does before decoding any raw data.
    ///
    /// # Errors
    ///
    /// Returns the error that decompressing with these options fails with before decoding
    /// any input, e.g. [`Error::InvalidOption`] for invalid limits or
    /// [`Error::MemlimitTooLow`] if the raw decoder needs more memory than allowed.
    pub fn validate(&self) -> Result<()> {
        self.build_decoder().map(drop)
    }

    /// Builds the decoder of the decode mode before the format of the input is known.
    ///
    /// In [`DecodeMode::Auto`], this is the `.xz` decoder, which checks all the options;
    /// [`Self::build_decoder_for`] builds the decoder of the detected format.
    pub(crate) fn build_decoder(&self) -> Result<BuiltDecoder> {
        self.build_decoder_for(InputFormat::of_input(self.mode, &[]))
    }

    /// Builds the decoder of input in `format`, like upstream `xz` does once it has detected
    /// the format: the multithreaded decoder for `.xz` input, and the single-threaded
    /// decoders of the other formats, which ignore the number of threads in
    /// [`DecodeMode::Auto`].
    ///
    /// The lzip decoder decodes a single member, as the decoder session decodes
    /// concatenated members with a new decoder each.
    pub(crate) fn build_decoder_for(&self, format: InputFormat) -> Result<BuiltDecoder> {
        let memlimit = self.memlimit.get();
        let memlimit_stop = self
            .memlimit_stop
            .map_or(self.memlimit.get(), NonZeroU64::get);

        if memlimit_stop < memlimit {
            return Err(Error::InvalidOption(
                "memlimit_stop must be greater than or equal to memlimit".into(),
            ));
        }

        if let (
            Threading::Exact(requested @ 2..),
            DecodeMode::Lzma | DecodeMode::Lzip | DecodeMode::Raw,
        ) = (self.threads, self.mode)
        {
            return Err(Error::ThreadingUnsupported {
                requested,
                mode: self.mode,
            });
        }

        let stream = Stream::default();

        match format {
            InputFormat::Xz => {
                let threads = match sanitize_threads(self.threads) {
                    Ok(count) => count.max(1),
                    Err(Error::InvalidThreadCount { maximum, .. }) => maximum.max(1),
                    Err(other) => return Err(other),
                };

                let options = DecoderMtOptions {
                    threads,
                    memlimit,
                    memlimit_stop,
                    flags: self.flags,
                    timeout: self.timeout.map_or(0, duration_to_timeout),
                };

                Decoder::new_mt(options, stream)
                    .map(BuiltDecoder::Standard)
                    .map_err(Error::from)
            }
            InputFormat::Lzma => Decoder::new_alone(memlimit_stop, stream)
                .map(BuiltDecoder::Standard)
                .map_err(Error::from),
            InputFormat::Lzip => {
                let mut flags = self.flags;
                flags.remove(DecoderFlags::CONCATENATED);
                Decoder::new_lzip(memlimit_stop, flags, stream)
                    .map(BuiltDecoder::Standard)
                    .map_err(Error::from)
            }
            InputFormat::Raw => {
                if self.raw_filters.is_empty() {
                    return Err(Error::InvalidOption(
                        "raw decode mode requires an explicit filter chain".into(),
                    ));
                }
                let filters = &self.raw_filters;
                RawDecoder::new(memlimit_stop, self.flags, filters, stream)
                    .map(BuiltDecoder::Raw)
                    .map_err(|err| match err {
                        // Like upstream `xz`, the memory usage of the raw decoder is checked
                        // before decoding anything, with the requirement in the error.
                        BackendError::MemLimitError => Error::MemlimitTooLow {
                            required: raw_decoder_memusage(filters).unwrap_or(u64::MAX),
                            limit: memlimit_stop,
                            adjustments: Vec::new(),
                        },
                        err => Error::from(err),
                    })
            }
        }
    }

    pub(crate) fn input_capacity(&self) -> usize {
        self.input_buffer_size.get()
    }

    pub(crate) fn output_capacity(&self) -> usize {
        self.output_buffer_size.get()
    }

    pub(crate) fn flags(&self) -> DecoderFlags {
        self.flags
    }

    pub(crate) fn mode(&self) -> DecodeMode {
        self.mode
    }

    pub(crate) fn unknown_input_policy(&self) -> UnknownInputPolicy {
        self.unknown_input_policy
    }

    /// Returns the callback set with [`Self::with_abort_check`], if any.
    pub(crate) fn abort_check(&self) -> Option<AbortCheck> {
        self.abort_check.clone()
    }

    /// Returns the callback set with [`Self::with_unsupported_check_handler`], if any.
    pub(crate) fn unsupported_check_handler(&self) -> Option<UnsupportedCheckHandler> {
        self.unsupported_check_handler.clone()
    }
}

/// Returns the message of the error that the filter chain `chain` isn't set although a Block
/// of the Block list uses it.
fn missing_chain_message(chain: u32) -> String {
    format!("filter chain {chain} is used by the Block list but not set")
}

/// Converts a `Duration` to a timeout value in milliseconds for the LZMA library.
///
/// # Parameters
///
/// * `duration` - The timeout duration to convert
///
/// # Returns
///
/// The timeout in milliseconds as a `u32`.
fn duration_to_timeout(duration: Duration) -> u32 {
    duration.as_millis().try_into().unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use crate::error::Error;

    use super::*;

    /// Test that [`CompressionOptions`] has expected defaults.
    #[test]
    fn compression_options_defaults() {
        let options = CompressionOptions::default();
        assert_eq!(options.input_capacity(), DEFAULT_INPUT_BUFFER);
        assert_eq!(options.output_capacity(), DEFAULT_OUTPUT_BUFFER);
    }

    /// Test that custom buffer sizes are reflected in helper accessors.
    #[test]
    fn compression_buffer_sizes_follow_configuration() {
        let input_size = NonZeroUsize::new(8 * 1024).unwrap();
        let output_size = NonZeroUsize::new(16 * 1024).unwrap();
        let options = CompressionOptions::default()
            .with_input_buffer_size(input_size)
            .with_output_buffer_size(output_size);

        assert_eq!(options.input_capacity(), input_size.get());
        assert_eq!(options.output_capacity(), output_size.get());
    }

    /// Test that compression options builder methods work correctly.
    #[test]
    fn compression_options_builder_pattern() {
        use lzma_safe::encoder::options::{Compression, IntegrityCheck};
        use std::time::Duration;

        let options = CompressionOptions::default()
            .with_level(Compression::Level9)
            .with_check(IntegrityCheck::Sha256)
            .with_threads(Threading::Exact(4))
            .with_block_size(Some(NonZeroU64::new(1024 * 1024).unwrap()))
            .with_timeout(Some(Duration::from_secs(30)))
            .with_filters(vec![]);

        // Test that the builder pattern returns Self and allows chaining
        assert_eq!(options.level, Compression::Level9);
        assert_eq!(options.check, Some(IntegrityCheck::Sha256));
        assert_eq!(options.threads, Threading::Exact(4));
        assert_eq!(
            options.block_size,
            Some(NonZeroU64::new(1024 * 1024).unwrap())
        );
        assert_eq!(options.timeout, Some(Duration::from_secs(30)));
        assert!(options.filters.is_empty());
    }

    /// Test that zero-thread requests are handled gracefully in compression.
    #[test]
    fn compression_zero_thread_request_is_clamped() {
        let options = CompressionOptions::default().with_threads(Threading::Exact(0));
        options
            .build_encoder()
            .expect("sanitized thread count should construct encoder");
    }

    /// Test that single-threaded compression works with various configurations.
    #[test]
    fn compression_single_threaded_builds_successfully() {
        let options = CompressionOptions::default().with_threads(Threading::Exact(1));

        options
            .build_encoder()
            .expect("single-threaded encoder should build successfully");
    }

    /// Test that forcing the multi-threaded encoder selects it with one thread.
    #[test]
    fn compression_force_mt_uses_mt_encoder_with_one_thread() {
        let options = CompressionOptions::default().with_threads(Threading::Exact(1));
        assert_eq!(options.xz_setup().unwrap().threads, None);

        let options = options.with_force_mt(true);
        assert_eq!(options.xz_setup().unwrap().threads, Some(1));
        options
            .build_encoder()
            .expect("multi-threaded encoder with one thread should build successfully");
    }

    /// Test that auto-threading compression builds successfully.
    #[test]
    fn compression_auto_threading_builds_successfully() {
        let options = CompressionOptions::default().with_threads(Threading::Auto);

        options
            .build_encoder()
            .expect("auto-threaded encoder should build successfully");
    }

    /// Test that [`DecompressionOptions`] has expected defaults.
    #[test]
    fn decompression_options_defaults() {
        let options = DecompressionOptions::default();
        assert_eq!(options.input_capacity(), DEFAULT_INPUT_BUFFER);
        assert_eq!(options.output_capacity(), DEFAULT_OUTPUT_BUFFER);
        assert_eq!(options.memlimit.get(), 256 * 1024 * 1024); // 256MB default
        assert_eq!(options.threads, Threading::Auto);
        assert_eq!(options.mode, DecodeMode::Auto);
        assert_eq!(options.unknown_input_policy, UnknownInputPolicy::Error);
        assert_eq!(options.flags.bits(), Flags::CONCATENATED.bits());
    }

    /// Test that decompression buffer sizes follow configuration.
    #[test]
    fn decompression_buffer_sizes_follow_configuration() {
        let input_size = NonZeroUsize::new(32 * 1024).unwrap();
        let output_size = NonZeroUsize::new(128 * 1024).unwrap();
        let options = DecompressionOptions::default()
            .with_input_buffer_size(input_size)
            .with_output_buffer_size(output_size);

        assert_eq!(options.input_capacity(), input_size.get());
        assert_eq!(options.output_capacity(), output_size.get());
    }

    /// Test that decompression options builder pattern works.
    #[test]
    fn decompression_options_builder_pattern() {
        use lzma_safe::decoder::options::Flags;
        use std::time::Duration;

        let memlimit = NonZeroU64::new(128 * 1024 * 1024).unwrap();
        let memlimit_stop = NonZeroU64::new(256 * 1024 * 1024).unwrap();

        let options = DecompressionOptions::default()
            .with_threads(Threading::Exact(2))
            .with_memlimit(memlimit)
            .with_memlimit_stop(Some(memlimit_stop))
            .with_flags(Flags::IGNORE_CHECK)
            .with_mode(DecodeMode::Xz)
            .with_unknown_input_policy(UnknownInputPolicy::Passthrough)
            .with_timeout(Some(Duration::from_secs(10)));

        assert_eq!(options.threads, Threading::Exact(2));
        assert_eq!(options.memlimit, memlimit);
        assert_eq!(options.memlimit_stop, Some(memlimit_stop));
        // The flags replace the default `CONCATENATED` rather than being added to it.
        assert_eq!(options.flags.bits(), Flags::IGNORE_CHECK.bits());
        assert_eq!(options.mode, DecodeMode::Xz);
        assert_eq!(
            options.unknown_input_policy,
            UnknownInputPolicy::Passthrough
        );
        assert_eq!(options.timeout, Some(Duration::from_secs(10)));
    }

    /// Test that `memlimit_stop` validation rejects unsafe configurations.
    #[test]
    fn decompression_memlimit_stop_must_exceed_soft_limit() {
        let options = DecompressionOptions::default()
            .with_memlimit(NonZeroU64::new(2_048).unwrap())
            .with_memlimit_stop(Some(NonZeroU64::new(1_024).unwrap()));

        assert!(matches!(
            options.build_decoder(),
            Err(Error::InvalidOption(_))
        ));
    }

    /// Test that `memlimit_stop` equal to `memlimit` is allowed.
    #[test]
    fn decompression_memlimit_stop_equal_to_soft_limit_allowed() {
        let limit = NonZeroU64::new(64 * 1024 * 1024).unwrap();
        let options = DecompressionOptions::default()
            .with_memlimit(limit)
            .with_memlimit_stop(Some(limit));

        // Should not fail validation
        let result = options.build_decoder();
        assert!(result.is_ok() || matches!(result, Err(Error::ThreadingUnsupported { .. })));
    }

    /// Test that the Block size of the multi-threaded encoder is reduced to the largest size
    /// in the Block list unless a Block size is set.
    #[test]
    fn mt_block_size_is_reduced_to_largest_block_list_size() {
        /// Returns the Block size of the multi-threaded encoder with `options`.
        fn block_size(options: &CompressionOptions) -> u64 {
            let chains = options.block_chains().unwrap();
            options.mt_options(2, &chains[&0], &chains).block_size
        }
        let entry = |chain, size| BlockListEntry {
            chain,
            size: NonZeroU64::new(size).unwrap(),
        };

        let options = CompressionOptions::default().with_level(Compression::Level1);
        assert_eq!(block_size(&options), 0);

        let options = options.with_block_list(vec![entry(0, 1), entry(0, 1 << 20), entry(0, 1)]);
        assert_eq!(block_size(&options), 1 << 20);

        // Larger sizes than the default, including the rest of the input, keep the default.
        let default = lzma_safe::encoder::options::mt_block_size(
            &memlimit::preset_filters(Compression::Level1).unwrap(),
        )
        .unwrap();
        let unlimited = options
            .clone()
            .with_block_list(vec![entry(0, 1 << 20), entry(0, u64::MAX)]);
        assert_eq!(block_size(&unlimited), default);

        // The default is the largest one of the filter chains of the list.
        let level9 = memlimit::preset_filters(Compression::Level9).unwrap();
        let level9_default = lzma_safe::encoder::options::mt_block_size(&level9).unwrap();
        assert!(level9_default > default);
        let chains = unlimited
            .clone()
            .with_block_filters(1, level9)
            .with_block_list(vec![entry(0, u64::MAX), entry(1, u64::MAX)]);
        assert_eq!(block_size(&chains), level9_default);

        let options = options.with_block_size(NonZeroU64::new(5 << 20));
        assert_eq!(block_size(&options), 5 << 20);
    }

    /// Test that the `.lzma` and raw formats reject the options that only `.xz` supports.
    #[test]
    fn lzma_and_raw_formats_reject_block_list_and_flushing() {
        let lzma1 = lzma1::Lzma1Options::from_preset(Compression::Level1).unwrap();
        for format in [EncodeFormat::Lzma, EncodeFormat::Raw] {
            let options = CompressionOptions::default()
                .with_format(format)
                .with_lzma1_options(Some(lzma1.clone()));
            assert!(options.build_encoder().is_ok(), "{format:?}");

            let list = options.clone().with_block_list(vec![BlockListEntry {
                chain: 0,
                size: NonZeroU64::MIN,
            }]);
            assert!(
                matches!(list.build_encoder(), Err(Error::InvalidOption(_))),
                "{format:?}"
            );
            let flushing = options.with_flush_on_timeout(true);
            assert!(
                matches!(flushing.build_encoder(), Err(Error::InvalidOption(_))),
                "{format:?}"
            );
        }
    }

    /// Test that the single-threaded encoder is used when it must be able to flush, as the
    /// multi-threaded one can't.
    #[test]
    fn flushing_selects_single_threaded_encoder() {
        let options = CompressionOptions::default()
            .with_level(Compression::Level1)
            .with_threads(Threading::Exact(1))
            .with_force_mt(true);
        assert_eq!(options.xz_setup().unwrap().threads, Some(1));
        assert_eq!(
            options
                .with_flush_on_timeout(true)
                .xz_setup()
                .unwrap()
                .threads,
            None
        );
    }

    /// Test that the LZMA and lzip modes reject multi-threading.
    #[test]
    fn lzma_and_lzip_modes_reject_multi_threading() {
        for mode in [DecodeMode::Lzma, DecodeMode::Lzip] {
            let options = DecompressionOptions::default()
                .with_mode(mode)
                .with_threads(Threading::Exact(2));

            assert!(
                matches!(
                    options.build_decoder(),
                    Err(Error::ThreadingUnsupported { requested: 2, mode: rejected })
                        if rejected == mode
                ),
                "{mode:?}"
            );
        }
    }

    /// Test that Auto mode accepts explicit multi-threading, which applies to `.xz` input,
    /// and builds the decoders of the other formats with it, which ignore it like upstream.
    #[test]
    fn auto_mode_accepts_explicit_multi_threading() {
        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Auto)
            .with_threads(Threading::Exact(2));

        options
            .build_decoder()
            .expect("Auto mode should accept multi-threading");
        for format in [InputFormat::Xz, InputFormat::Lzma, InputFormat::Lzip] {
            assert!(options.build_decoder_for(format).is_ok(), "{format:?}");
        }
    }

    /// Test that Auto mode accepts single-threading.
    #[test]
    fn auto_mode_accepts_single_threading() {
        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Auto)
            .with_threads(Threading::Exact(1));

        options
            .build_decoder()
            .expect("Auto mode should accept single threading");
    }

    /// Test that XZ mode accepts multi-threading.
    #[test]
    fn xz_mode_accepts_multi_threading() {
        let options = DecompressionOptions::default()
            .with_mode(DecodeMode::Xz)
            .with_threads(Threading::Exact(2));

        options
            .build_decoder()
            .expect("XZ mode should accept multi-threading");
    }

    /// Test that timeout conversion handles various durations correctly.
    #[test]
    fn timeout_conversion_handles_normal_durations() {
        assert_eq!(duration_to_timeout(Duration::from_millis(0)), 0);
        assert_eq!(duration_to_timeout(Duration::from_millis(1)), 1);
        assert_eq!(duration_to_timeout(Duration::from_millis(1000)), 1000);
        assert_eq!(duration_to_timeout(Duration::from_secs(1)), 1000);
        assert_eq!(duration_to_timeout(Duration::from_secs(60)), 60000);
    }

    /// Test that timeout conversion saturates at `u32::MAX`.
    #[test]
    fn timeout_conversion_saturates() {
        let overflowing = Duration::from_millis(u64::from(u32::MAX) + 5);
        assert_eq!(duration_to_timeout(overflowing), u32::MAX);

        let exact_max = Duration::from_millis(u64::from(u32::MAX));
        assert_eq!(duration_to_timeout(exact_max), u32::MAX);

        let just_under_max = Duration::from_millis(u64::from(u32::MAX) - 1);
        assert_eq!(duration_to_timeout(just_under_max), u32::MAX - 1);
    }

    /// Test that timeout conversion handles edge cases.
    #[test]
    fn timeout_conversion_edge_cases() {
        // Test maximum safe Duration that fits in u32 milliseconds
        let max_safe = Duration::from_millis(u64::from(u32::MAX));
        assert_eq!(duration_to_timeout(max_safe), u32::MAX);

        // Test very large Duration
        let huge = Duration::from_secs(u64::MAX);
        assert_eq!(duration_to_timeout(huge), u32::MAX);
    }

    /// Test that Default trait works for both option types.
    #[test]
    fn options_default_trait_works() {
        let compression_default = CompressionOptions::default();
        let compression_new = CompressionOptions::default();

        // Both should have the same buffer sizes
        assert_eq!(
            compression_default.input_capacity(),
            compression_new.input_capacity()
        );
        assert_eq!(
            compression_default.output_capacity(),
            compression_new.output_capacity()
        );

        let decompression_default = DecompressionOptions::default();
        let decompression_new = DecompressionOptions::default();

        assert_eq!(
            decompression_default.input_capacity(),
            decompression_new.input_capacity()
        );
        assert_eq!(
            decompression_default.output_capacity(),
            decompression_new.output_capacity()
        );
    }

    /// Test that Clone trait works correctly for options.
    #[test]
    fn options_clone_works() {
        let original = CompressionOptions::default()
            .with_level(lzma_safe::encoder::options::Compression::Level9);
        let cloned = original.clone();

        assert_eq!(original.level, cloned.level);
        assert_eq!(original.input_capacity(), cloned.input_capacity());

        let original_decomp = DecompressionOptions::default()
            .with_memlimit(NonZeroU64::new(128 * 1024 * 1024).unwrap());
        let cloned_decomp = original_decomp.clone();

        assert_eq!(original_decomp.memlimit, cloned_decomp.memlimit);
        assert_eq!(
            original_decomp.input_capacity(),
            cloned_decomp.input_capacity()
        );
    }
}
