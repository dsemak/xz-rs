//! Builders for compression and decompression options.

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
use crate::threading::Threading;

mod memlimit;

pub use memlimit::{default_mt_memlimit, total_ram, MemlimitAdjustment, MemoryUsage};

const DEFAULT_INPUT_BUFFER: usize = 64 * 1024;
const DEFAULT_OUTPUT_BUFFER: usize = 64 * 1024;

/// Compression options.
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
    /// Filter chain of the Block: 0 is the default chain, others are set with
    /// [`CompressionOptions::with_block_filters`]
    pub chain: u32,
    /// Uncompressed size of the Block in bytes; [`NonZeroU64::MAX`] means the rest of the
    /// input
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

/// Callback set with [`DecompressionOptions::with_unsupported_check_handler`].
#[derive(Clone)]
pub(crate) struct UnsupportedCheckHandler(Arc<dyn Fn(u32, StreamSummary) + Send + Sync>);

impl UnsupportedCheckHandler {
    /// Reports a Stream with the unsupported Check ID `check_id`, reached at `position`.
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
    /// Only the `.xz` encoder supports every flushing action; the raw encoder supports
    /// [`lzma_safe::Action::SyncFlush`] if its filter chain does.
    pub(crate) fn process(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        action: lzma_safe::Action,
    ) -> std::result::Result<EncoderProgress, lzma_safe::Failure> {
        match self {
            BuiltEncoder::Xz { encoder, .. } => encoder.process_with_status(input, output, action),
            BuiltEncoder::Lzma(enc) => enc.process_with_status(input, output, action),
            BuiltEncoder::Raw(enc) => enc.process_with_status(input, output, action),
        }
    }

    /// Switches the `.xz` encoder to filter chain `chain` for the following Blocks.
    ///
    /// # Errors
    ///
    /// Returns [`Error::FilterChainChange`] if liblzma can't change the chain.
    pub(crate) fn change_chain(&mut self, chain: u32) -> Result<()> {
        match self {
            BuiltEncoder::Xz {
                encoder, chains, ..
            } => match chains.get(&chain) {
                Some(filters) => encoder
                    .update_filters(filters)
                    .map_err(|source| Error::FilterChainChange { chain, source }),
                None => Err(Error::InvalidOption(missing_chain_message(chain))),
            },
            BuiltEncoder::Lzma(_) | BuiltEncoder::Raw(_) => {
                Err(Error::Backend(BackendError::ProgError))
            }
        }
    }

    /// Returns `(progress_in, unreturned_out)`: the input processed and the output produced
    /// but not yet returned. Only the multi-threaded encoder has unreturned output.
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

    /// Returns `true` once the whole stream has been written.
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
    /// Advances the decoder by one step like [`Decoder::process_with_status`].
    ///
    /// # Errors
    ///
    /// Returns the error with the input consumed and output produced before it.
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

    /// Returns `true` once the end of the stream has been reached.
    pub(crate) fn is_finished(&self) -> bool {
        match self {
            BuiltDecoder::Standard(dec) => dec.is_finished(),
            BuiltDecoder::Raw(dec) => dec.is_finished(),
        }
    }

    /// Returns `(unprocessed_in, unreturned_out)`: input passed in but not yet decoded and
    /// output decoded but not yet returned. Only the multi-threaded decoder has either.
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

    /// Converts an error of [`Self::process`] into the crate error, adding the memory usage
    /// to [`BackendError::MemLimitError`] so it can be reported.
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
    /// Sets the compression preset (default `Level6`). Higher levels compress better and
    /// slower.
    #[must_use]
    pub fn with_level(mut self, level: Compression) -> Self {
        self.level = level;
        self
    }

    /// Sets the integrity check.
    ///
    /// `.xz` output defaults to `Crc64`. [`EncodeFormat::Lzma`] and [`EncodeFormat::Raw`]
    /// can't store a check, so building their encoder fails with any check but `None`.
    #[must_use]
    pub fn with_check(mut self, check: IntegrityCheck) -> Self {
        self.check = Some(check);
        self
    }

    /// Sets the number of threads (see [`Threading`]).
    #[must_use]
    pub fn with_threads(mut self, threads: Threading) -> Self {
        self.threads = threads;
        self
    }

    /// Sets whether to use the multi-threaded `.xz` encoder even with one thread (default
    /// `false`), like `xz --threads=+1`.
    ///
    /// The multi-threaded encoder splits the input into Blocks, so its output differs.
    /// [`Threading::Auto`] always uses it.
    #[must_use]
    pub fn with_force_mt(mut self, force_mt: bool) -> Self {
        self.force_mt = force_mt;
        self
    }

    /// Sets the uncompressed size of `.xz` Blocks, like `xz --block-size`.
    ///
    /// Both encoders start a new Block after this much input. If `None` (default), the
    /// multi-threaded encoder picks a size from the filter chain and the single-threaded one
    /// writes a single Block unless [`Self::with_block_list`] is used.
    #[must_use]
    pub fn with_block_size(mut self, block_size: Option<NonZeroU64>) -> Self {
        self.block_size = block_size;
        self
    }

    /// Sets the sizes and filter chains of `.xz` Blocks, like `xz --block-list` (default
    /// none).
    ///
    /// Blocks follow the list in turn, and the last size repeats once it is used up.
    /// [`NonZeroU64::MAX`] puts the rest of the input into one Block. With the
    /// single-threaded encoder, Blocks larger than [`Self::with_block_size`] are split.
    ///
    /// Chain 0 is the default chain ([`Self::with_filters`]), others come from
    /// [`Self::with_block_filters`]; building the encoder fails if a listed chain isn't set.
    ///
    /// Without a Block size, the multi-threaded encoder uses the largest default Block size
    /// of the listed chains, capped at the largest listed size to save memory.
    #[must_use]
    pub fn with_block_list(mut self, block_list: Vec<BlockListEntry>) -> Self {
        self.block_list = block_list;
        self
    }

    /// Sets filter chain `chain` for use in [`Self::with_block_list`], like
    /// `xz --filters1` to `--filters9`. Chain 0 is the default chain and can't be set here.
    ///
    /// Only `.xz` output can change chains between Blocks.
    #[must_use]
    pub fn with_block_filters(mut self, chain: u32, filters: Vec<FilterConfig>) -> Self {
        if chain != 0 {
            self.block_filters.insert(chain, filters);
        }
        self
    }

    /// Sets whether a read failing with [`crate::pipeline::FlushTimeout`] flushes the
    /// encoder instead of failing compression (default `false`), for `xz --flush-timeout`.
    ///
    /// After a flush, everything read so far is written and can be decompressed, and
    /// reading continues. The multi-threaded encoder can't flush, so the single-threaded one
    /// is used, and every filter in the chain must support flushing (only LZMA2 and Delta
    /// do).
    #[must_use]
    pub fn with_flush_on_timeout(mut self, flush_on_timeout: bool) -> Self {
        self.flush_on_timeout = flush_on_timeout;
        self
    }

    /// Returns the Block size and the Block list.
    pub(crate) fn block_sizes(&self) -> (Option<NonZeroU64>, &[BlockListEntry]) {
        (self.block_size, &self.block_list)
    }

    /// Returns `true` if a timed out read flushes the encoder.
    pub(crate) fn flushes_on_timeout(&self) -> bool {
        self.flush_on_timeout
    }

    /// Sets how long a step of the multi-threaded encoder may wait for its threads before
    /// returning (default `None`, no limit).
    ///
    /// It doesn't limit the total compression time; it bounds how long the caller can go
    /// without control, e.g. to run the abort check.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets a callback, run before each encoder step, that stops compression with
    /// [`Error::Aborted`] once it returns `true`.
    ///
    /// Without [`Self::with_timeout`], a multi-threaded step can wait for a whole Block, so
    /// the callback may not run for a long time.
    #[must_use]
    pub fn with_abort_check(mut self, check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.abort_check = Some(AbortCheck(Arc::new(check)));
        self
    }

    /// Sets a custom filter chain for `.xz` and raw output.
    ///
    /// By default the chain is LZMA2 with the options of the preset, or for
    /// [`EncodeFormat::Raw`] LZMA1 if [`Self::with_lzma1_options`] is set.
    /// [`EncodeFormat::Lzma`] supports only LZMA1 and rejects a custom chain.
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

    /// Sets LZMA1 options for [`EncodeFormat::Lzma`], and for [`EncodeFormat::Raw`] without
    /// a custom filter chain. By default they come from the preset.
    #[must_use]
    pub fn with_lzma1_options(mut self, options: Option<lzma1::Lzma1Options>) -> Self {
        self.lzma1 = options;
        self
    }

    /// Sets the memory usage limit for compression.
    ///
    /// To meet it, the thread count is reduced first, then the single-threaded encoder is
    /// used, then the LZMA1/LZMA2 dictionary is shrunk, as `xz` does. The last two change the
    /// output and can be disabled with [`Self::with_auto_adjust`]. Raw output is never
    /// adjusted.
    ///
    /// With `None` (default) there is no limit, except that [`Threading::Auto`] keeps the
    /// multi-threaded encoder within a quarter of physical memory if possible.
    /// [`Self::memlimit_adjustments`] tells what was adjusted.
    #[must_use]
    pub fn with_memlimit(mut self, limit: Option<NonZeroU64>) -> Self {
        self.memlimit = limit;
        self
    }

    /// Sets whether settings that change the output may be adjusted to meet the memory
    /// limit (default `true`). The thread count is reduced either way.
    #[must_use]
    pub fn with_auto_adjust(mut self, auto_adjust: bool) -> Self {
        self.auto_adjust = auto_adjust;
        self
    }

    /// Sets the input buffer size (default 64 KiB).
    #[must_use]
    pub fn with_input_buffer_size(mut self, size: NonZeroUsize) -> Self {
        self.input_buffer_size = size;
        self
    }

    /// Sets the output buffer size (default 64 KiB).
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

    /// Returns the filter chains used by the Block list by number, or just the default chain
    /// without a list.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidOption`] if a listed chain isn't set, or the error of an
    /// unsupported preset.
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

    /// Returns `true` if a check other than `None` is set.
    fn stores_check(&self) -> bool {
        self.check
            .is_some_and(|check| check != IntegrityCheck::None)
    }

    /// Returns the multi-threaded encoder options for `threads` threads and the initial
    /// chain `filters`.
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

    /// Returns the Block size of the multi-threaded encoder, or `None` for the chain's
    /// default.
    ///
    /// With a Block list and no explicit size, it is the largest default of the chains
    /// capped at the largest listed size, since larger Blocks would only waste memory.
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

    /// Returns the raw encoder's chain: the custom one, LZMA1 with the set options, or
    /// LZMA2 with the preset.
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

/// Decompression options. The defaults limit memory usage to 256 MiB.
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
    /// Sets the number of threads (see [`Threading`]). Only `.xz` input can use more than
    /// one.
    #[must_use]
    pub fn with_threads(mut self, threads: Threading) -> Self {
        self.threads = threads;
        self
    }

    /// Sets the soft memory limit (default 256 MiB).
    ///
    /// Above it, the multi-threaded `.xz` decoder uses fewer threads or falls back to
    /// single-threaded decoding. It fails decompression only by also being the hard limit
    /// when [`Self::with_memlimit_stop`] is `None`. Single-threaded decoders use only the
    /// hard limit.
    #[must_use]
    pub fn with_memlimit(mut self, limit: NonZeroU64) -> Self {
        self.memlimit = limit;
        self
    }

    /// Sets the hard memory limit, above which decompression fails with
    /// [`Error::MemlimitExceeded`].
    ///
    /// In [`DecodeMode::Raw`] the usage is known up front, so building the decoder fails
    /// with [`Error::MemlimitTooLow`] instead. `None` (default) means the soft limit. It must
    /// not be below the soft limit; [`NonZeroU64::MAX`] disables it.
    #[must_use]
    pub fn with_memlimit_stop(mut self, limit: Option<NonZeroU64>) -> Self {
        self.memlimit_stop = limit;
        self
    }

    /// Sets the decoder flags, replacing the default `CONCATENATED`.
    ///
    /// With `CONCATENATED`, all concatenated `.xz` streams and `.lz` members are decoded, and
    /// input after a `.lzma` or raw stream fails with [`BackendError::DataError`]. Without
    /// it, decoding stops after the first stream or member, like `xz --single-stream`.
    /// `IGNORE_CHECK` skips integrity verification.
    #[must_use]
    pub fn with_flags(mut self, flags: DecoderFlags) -> Self {
        self.flags = flags;
        self
    }

    /// Selects the input format (see [`DecodeMode`]).
    #[must_use]
    pub fn with_mode(mut self, mode: DecodeMode) -> Self {
        self.mode = mode;
        self
    }

    /// Sets how input not in the format of the mode is handled.
    #[must_use]
    pub fn with_unknown_input_policy(mut self, policy: UnknownInputPolicy) -> Self {
        self.unknown_input_policy = policy;
        self
    }

    /// Sets the raw filter chain to LZMA1 with `options`, or clears it if `None`.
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

    /// Sets the filter chain of raw input, required by [`DecodeMode::Raw`].
    #[must_use]
    pub fn with_raw_filters(mut self, filters: Vec<FilterConfig>) -> Self {
        self.raw_filters = filters;
        self
    }

    /// Sets how long a step of the multi-threaded decoder may wait for its threads before
    /// returning (default `None`, no limit). It doesn't limit the total time.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets a callback, run before each decoder step, that stops decompression with
    /// [`Error::Aborted`] once it returns `true`.
    ///
    /// Without [`Self::with_timeout`], a multi-threaded step can wait for a large part of a
    /// Block, so the callback may not run for a long time.
    #[must_use]
    pub fn with_abort_check(mut self, check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.abort_check = Some(AbortCheck(Arc::new(check)));
        self
    }

    /// Sets a callback called with the Check ID of each `.xz` Stream whose integrity check
    /// liblzma doesn't support and so can't verify.
    ///
    /// Requires [`DecoderFlags::UNSUPPORTED_CHECK`]. The callback runs right after the
    /// Stream Header is read, so it also sees Streams before a later failure, and gets the
    /// input consumed and output produced up to that point. Async decompression calls it on
    /// the decoder thread.
    #[must_use]
    pub fn with_unsupported_check_handler(
        mut self,
        handler: impl Fn(u32, StreamSummary) + Send + Sync + 'static,
    ) -> Self {
        self.unsupported_check_handler = Some(UnsupportedCheckHandler(Arc::new(handler)));
        self
    }

    /// Sets the input buffer size (default 64 KiB).
    #[must_use]
    pub fn with_input_buffer_size(mut self, size: NonZeroUsize) -> Self {
        self.input_buffer_size = size;
        self
    }

    /// Sets the output buffer size (default 64 KiB).
    #[must_use]
    pub fn with_output_buffer_size(mut self, size: NonZeroUsize) -> Self {
        self.output_buffer_size = size;
        self
    }

    /// Checks the options by building a decoder, without decoding anything.
    ///
    /// # Errors
    ///
    /// Returns the error decompression would fail with before reading input, e.g.
    /// [`Error::InvalidOption`] for invalid limits or [`Error::MemlimitTooLow`] if the raw
    /// filter chain needs more memory than the hard limit.
    pub fn validate(&self) -> Result<()> {
        self.build_decoder().map(drop)
    }

    /// Builds the decoder of the mode before the input format is known; in
    /// [`DecodeMode::Auto`] that is the `.xz` decoder, which checks every option.
    pub(crate) fn build_decoder(&self) -> Result<BuiltDecoder> {
        self.build_decoder_for(InputFormat::of_input(self.mode, &[]))
    }

    /// Builds the decoder for input in `format`: multi-threaded for `.xz`, single-threaded
    /// otherwise (the thread count is ignored for those in [`DecodeMode::Auto`]).
    ///
    /// The lzip decoder handles one member; the session builds a new one per member.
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
                let options = DecoderMtOptions {
                    threads: self.threads.count(),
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
                        // Report the requirement so the caller can show it, as `xz` does.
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

/// Returns the error message for a Block list chain that isn't set.
fn missing_chain_message(chain: u32) -> String {
    format!("filter chain {chain} is used by the Block list but not set")
}

/// Converts `duration` to liblzma's timeout in milliseconds, saturating at `u32::MAX`.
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

    /// Test that a request for zero threads means an automatic number of threads in
    /// compression.
    #[test]
    fn compression_zero_threads_means_automatic() {
        let options = CompressionOptions::default().with_threads(Threading::Exact(0));
        options
            .build_encoder()
            .expect("automatic thread count should construct encoder");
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
        assert_eq!(options.memlimit.get(), 256 * 1024 * 1024);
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

        let result = options.build_decoder();
        assert!(result.is_ok() || matches!(result, Err(Error::ThreadingUnsupported { .. })));
    }

    /// Test that the multi-threaded Block size is capped at the largest listed size unless a
    /// Block size is set.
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

    /// Test that Auto mode accepts explicit multi-threading, which only `.xz` input uses;
    /// the decoders of the other formats ignore it.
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
        // The largest duration that fits in `u32` milliseconds.
        let max_safe = Duration::from_millis(u64::from(u32::MAX));
        assert_eq!(duration_to_timeout(max_safe), u32::MAX);

        // Far beyond `u32` milliseconds.
        let huge = Duration::from_secs(u64::MAX);
        assert_eq!(duration_to_timeout(huge), u32::MAX);
    }

    /// Test that Default trait works for both option types.
    #[test]
    fn options_default_trait_works() {
        let compression_default = CompressionOptions::default();
        let compression_new = CompressionOptions::default();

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
