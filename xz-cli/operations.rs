//! Compression and decompression operations for XZ CLI.

use std::io;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use xz_pipeline::{
    config::{EncodeFormat, StreamSummary},
    file_info,
    options::lzma1::Lzma1Options,
    options::{
        default_mt_memlimit, encoder_filters_string, mt_block_size, raw_decoder_memusage,
        Compression, CompressionOptions, DecompressionOptions, FilterConfig, FilterOptions,
        FilterType, Flags, LzmaOptions, MemlimitAdjustment,
    },
    pipeline::{
        prepare_compress, prepare_decompress, FailedCoder, PreparedCompression,
        PreparedDecompression, ProgressSink,
    },
    BackendError, Error as PipelineError, UnknownInputPolicy, XZ_STREAM_HEADER_SIZE,
};

use crate::config::CliConfig;
use crate::error::{
    memory_needed_message, DiagnosticCause, Error, IoErrorNoCode, Result, Warning, WarningSink,
};
use crate::format::list::{list_output, Lister};
use crate::io::{print_message, SeekError};
use crate::signals;
use crate::utils::bytes::round_up_to_mib;
use crate::utils::numeric::format_int;

/// Returns the container format to compress to.
///
/// `--format=lzip` is rejected for compression during argument parsing, so it never gets here.
fn resolve_encode_format(config: &CliConfig) -> EncodeFormat {
    match config.format {
        xz_pipeline::config::DecodeMode::Lzma => EncodeFormat::Lzma,
        xz_pipeline::config::DecodeMode::Raw => EncodeFormat::Raw,
        xz_pipeline::config::DecodeMode::Auto
        | xz_pipeline::config::DecodeMode::Xz
        | xz_pipeline::config::DecodeMode::Lzip => EncodeFormat::Xz,
    }
}

/// Returns a human-readable error message corresponding to a `PipelineError`.
fn xz_message_from_pipeline_error(err: &PipelineError) -> String {
    match err {
        PipelineError::Backend(backend) => backend.xz_message().to_string(),
        PipelineError::InvalidOption(message) => message.clone(),
        _ => err.to_string(),
    }
}

/// Converts a pipeline error into a diagnostic, wrapping other messages with `to_error`.
///
/// Write errors are attributed to stdout (a broken pipe stays recognizable for the caller),
/// except a failed seek over a sparse hole (see [`SeekError`]); for file output,
/// [`crate::io::OutputFile::abort`] rewrites them. Memory limit errors keep both numbers for the
/// second line (see [`Error::detail`]), and filter chain changes keep the chain number for the
/// fatal error (see [`Error::is_fatal`]).
fn diagnostic_from_pipeline_error(
    err: PipelineError,
    to_error: fn(String) -> Error,
) -> DiagnosticCause {
    match err {
        PipelineError::Read(source) => DiagnosticCause::from(Error::ReadInput {
            source: IoErrorNoCode::new(source),
        }),
        PipelineError::Write(source) => match source.downcast::<SeekError>() {
            Ok(seek) => DiagnosticCause::from(Error::SeekSparseOutput {
                path: None,
                source: IoErrorNoCode::new(seek.into_inner()),
            }),
            Err(source) => DiagnosticCause::from(Error::WriteCodedOutput {
                source: IoErrorNoCode::new(source),
            }),
        },
        PipelineError::MemlimitTooLow {
            required, limit, ..
        } => DiagnosticCause::from(Error::MemlimitTooLow { required, limit }),
        PipelineError::MemlimitExceeded { required, limit } => {
            DiagnosticCause::from(Error::MemlimitExceeded { required, limit })
        }
        PipelineError::FilterChainChange { chain, source } => {
            DiagnosticCause::from(Error::FilterChainChange {
                chain,
                message: source.xz_message().to_string(),
            })
        }
        err => DiagnosticCause::from(to_error(xz_message_from_pipeline_error(&err))),
    }
}

/// Returns the compression level, with `--extreme` applied to the selected preset.
fn resolve_compression_level(config: &CliConfig) -> Result<Compression> {
    match (config.level, config.extreme) {
        (Some(level), true) => {
            let level_u8 = u8::try_from(level)
                .map_err(|_| DiagnosticCause::from(Error::InvalidCompressionLevel { level }))?;
            Ok(Compression::Extreme(level_u8))
        }
        (Some(level), false) => Compression::try_from(level)
            .map_err(|_| DiagnosticCause::from(Error::InvalidCompressionLevel { level })),
        (None, true) => {
            let preset = Compression::default().to_preset();
            // `to_preset()` returns 0..=9, so this can't fail.
            let preset_u8 = u8::try_from(preset).map_err(|_| {
                DiagnosticCause::from(Error::InvalidOption {
                    message: format!(
                        "internal error: default compression preset must fit into u8 (got {preset})"
                    ),
                })
            })?;
            Ok(Compression::Extreme(preset_u8))
        }
        (None, false) => Ok(Compression::default()),
    }
}

/// Returns the raw-mode filter chain for preset `level`: LZMA2 with the preset's options.
fn raw_preset_filters(level: Compression) -> Result<Vec<FilterConfig>> {
    let lzma = Lzma1Options::from_preset(level).map_err(|err| {
        DiagnosticCause::from(Error::InvalidOption {
            message: err.to_string(),
        })
    })?;
    Ok(vec![FilterConfig {
        filter_type: FilterType::Lzma2,
        options: Some(FilterOptions::Lzma(LzmaOptions::from(&lzma))),
    }])
}

/// Returns `true` if any Block uses the default filter chain (always without `--block-list`).
fn uses_default_chain(config: &CliConfig) -> bool {
    config.block_list.is_empty() || config.block_list.iter().any(|entry| entry.chain == 0)
}

/// Returns the filter chains used by the Blocks, sorted by number.
///
/// The default chain is `None` when it is the preset; chains that aren't set are skipped.
fn used_chains(config: &CliConfig) -> Vec<(u32, Option<&[FilterConfig]>)> {
    let mut chains: Vec<u32> = config.block_list.iter().map(|entry| entry.chain).collect();
    if chains.is_empty() {
        chains.push(0);
    }
    chains.sort_unstable();
    chains.dedup();
    chains
        .into_iter()
        .filter_map(|chain| match chain {
            0 if config.filters.is_empty() => Some((0, None)),
            0 => Some((0, Some(config.filters.as_slice()))),
            _ => config
                .block_filters
                .get(&chain)
                .map(|filters| (chain, Some(filters.as_slice()))),
        })
        .collect()
}

/// Returns `true` if the multi-threaded `.xz` encoder is selected. An automatic thread count
/// selects it even on a single processor, as in XZ Utils.
fn uses_multiple_threads(config: &CliConfig) -> bool {
    match config.threads {
        Some(1) => config.force_mt,
        _ => true,
    }
}

/// Checks that the default filter chain fits the format: `.lzma` needs exactly LZMA1 and `.xz`
/// can't use LZMA1. Presets always fit.
///
/// # Errors
///
/// [`Error::LzmaFormatRequiresLzma1`] or [`Error::Lzma1InXzFormat`].
fn check_filters_for_format(config: &CliConfig) -> Result<()> {
    let filters = &config.filters;
    if filters.is_empty() {
        return Ok(());
    }
    match resolve_encode_format(config) {
        EncodeFormat::Lzma => match filters.as_slice() {
            [filter] if filter.filter_type == FilterType::Lzma1 => Ok(()),
            _ => Err(DiagnosticCause::from(Error::LzmaFormatRequiresLzma1)),
        },
        EncodeFormat::Xz
            if uses_default_chain(config)
                && filters
                    .iter()
                    .any(|filter| filter.filter_type == FilterType::Lzma1) =>
        {
            Err(DiagnosticCause::from(Error::Lzma1InXzFormat))
        }
        EncodeFormat::Xz | EncodeFormat::Raw => Ok(()),
    }
}

/// Applies the filter chains of `config` to `options`. The default chain must already have
/// passed [`check_filters_for_format`].
fn apply_filters(
    options: CompressionOptions,
    config: &CliConfig,
    encode_format: EncodeFormat,
) -> CompressionOptions {
    match encode_format {
        EncodeFormat::Xz => config
            .block_filters
            .iter()
            .fold(options, |options, (&chain, filters)| {
                options.with_block_filters(chain, filters.clone())
            })
            .with_filters(config.filters.clone()),
        // The `.lzma` encoder takes the options of its only filter, LZMA1.
        EncodeFormat::Lzma => match config.filters.as_slice() {
            [FilterConfig {
                options: Some(FilterOptions::Lzma(lzma)),
                ..
            }] => options.with_lzma1_options(Some(Lzma1Options::from(lzma))),
            _ => options,
        },
        EncodeFormat::Raw => options.with_filters(config.filters.clone()),
    }
}

/// Applies `--threads` to compression options; only `.xz` uses it.
fn apply_threads_for_compression(
    options: CompressionOptions,
    config: &CliConfig,
    encode_format: EncodeFormat,
) -> CompressionOptions {
    let Some(threads) = config.threads else {
        return options;
    };

    if matches!(encode_format, EncodeFormat::Lzma | EncodeFormat::Raw) {
        return options;
    }

    options
        .with_threads(xz_pipeline::Threading::Exact(threads))
        .with_force_mt(config.force_mt)
}

/// Returns the compression memory limit, or `None` for no limit (also for zero).
fn compression_memory_limit(config: &CliConfig) -> Option<std::num::NonZeroU64> {
    config
        .compression_memory_limit
        .and_then(std::num::NonZeroU64::new)
}

/// How long the multi-threaded coders may block without progress, so a signal is noticed.
const MT_TIMEOUT: Duration = Duration::from_millis(300);

/// Size of the coder input and output buffers, as in XZ Utils.
///
/// Output is written in chunks of at most this size, so after a write error the progress
/// indicator overcounts by no more than this.
const IO_BUFFER_SIZE: NonZeroUsize = NonZeroUsize::new(8192).unwrap();

/// Builds the compression options from `config`.
///
/// The encoder stops soon after a signal is caught (see [`crate::install_signal_handlers`]),
/// even while waiting for worker threads.
fn build_compression_options(config: &CliConfig) -> Result<CompressionOptions> {
    let encode_format = resolve_encode_format(config);

    let compression_level = resolve_compression_level(config)?;

    // Only `.xz` has Blocks and a multi-threaded encoder; the other formats reject a timeout
    // and ignore `--block-size`.
    let xz = encode_format == EncodeFormat::Xz;
    let timeout = xz.then_some(MT_TIMEOUT);
    let options = CompressionOptions::default()
        .with_format(encode_format)
        .with_check(config.check)
        .with_level(compression_level)
        .with_memlimit(compression_memory_limit(config))
        .with_auto_adjust(!config.no_adjust)
        .with_timeout(timeout)
        .with_block_size(config.block_size.filter(|_| xz))
        .with_block_list(config.block_list.clone())
        .with_flush_on_timeout(config.flush_timeout.is_some())
        .with_input_buffer_size(IO_BUFFER_SIZE)
        .with_output_buffer_size(IO_BUFFER_SIZE)
        .with_abort_check(signals::coding_aborted);
    check_filters_for_format(config)?;
    let options = apply_filters(options, config, encode_format);
    Ok(apply_threads_for_compression(
        options,
        config,
        encode_format,
    ))
}

/// Validates the coder settings once, before any file is processed.
///
/// For compression: the default chain must fit the format, chains must support flushing with
/// `--flush-timeout` (which also forces single-threaded mode, with a warning), and the settings
/// are fitted to the memory limit, printing each adjustment (see
/// [`CompressionOptions::with_memlimit`]). These warnings don't affect the exit status.
///
/// With `--format=raw`, using a preset draws a warning because its options may change between
/// versions, and when decompressing or testing only the raw decoder's memory usage is checked.
/// Other modes check nothing. Invalid options are left for per-file processing to report.
///
/// With `-vv` the filter chain, thread count and memory needs are printed as well. Messages go
/// to stderr prefixed with `program` and, except `-vv` output, are suppressed by `--quiet`.
///
/// # Errors
///
/// [`Error::LzmaFormatRequiresLzma1`], [`Error::Lzma1InXzFormat`],
/// [`Error::FlushTimeoutIncompatibleFilters`], [`Error::UnsupportedChainOptions`],
/// [`Error::UnsupportedCompressionSettings`] (e.g. no LZMA filter at the end of a chain or a
/// too large `--block-size`) or [`Error::MemlimitTooLow`].
pub fn check_compression_settings(config: &CliConfig, program: &str) -> Result<()> {
    let raw = config.format == xz_pipeline::config::DecodeMode::Raw;
    match config.mode {
        crate::config::OperationMode::Compress => {}
        crate::config::OperationMode::List => return Ok(()),
        _ if raw => {}
        _ => return Ok(()),
    }
    if raw && config.filters.is_empty() && config.quiet == 0 {
        print_message(&format!(
            "{program}: Using a preset in raw mode is discouraged."
        ));
        print_message(&format!(
            "{program}: The exact options of the presets may vary between software versions."
        ));
    }
    if config.mode != crate::config::OperationMode::Compress {
        return check_raw_decompression_settings(config, program);
    }

    check_filters_for_format(config)?;
    let options = build_compression_options(config);
    if config.very_verbose && uses_default_chain(config) {
        let filters = options
            .as_ref()
            .ok()
            .and_then(|options| options.default_filters().ok());
        if let Some(filters) = filters {
            show_filter_chain(&filters, program);
        }
    }
    if config.flush_timeout.is_some() {
        check_flush_timeout(config, program)?;
    }
    check_mt_block_size(config)?;
    let Ok(options) = options else {
        return Ok(());
    };
    if config.very_verbose {
        show_memory_usage(&options, config, program);
    }

    let (adjustments, result) = match options.memlimit_adjustments() {
        Ok(adjustments) => (adjustments, Ok(())),
        Err(PipelineError::MemlimitTooLow {
            required,
            limit,
            adjustments,
        }) => {
            let err = DiagnosticCause::from(Error::MemlimitTooLow { required, limit });
            (adjustments, Err(err))
        }
        // Settings whose memory usage can't be computed (an invalid chain, a Block size too
        // large for the multi-threaded encoder) are rejected up front.
        Err(PipelineError::Backend(BackendError::OptionsError)) => {
            return Err(DiagnosticCause::from(Error::UnsupportedCompressionSettings));
        }
        Err(_) => return Ok(()),
    };

    let limit = compression_memory_limit(config).map_or(u64::MAX, std::num::NonZeroU64::get);
    for adjustment in adjustments {
        // Thread count changes don't affect the output, so they are shown only with `-vv`.
        let shown = match adjustment {
            MemlimitAdjustment::Threads { .. } | MemlimitAdjustment::SoftLimitExceeded { .. } => {
                config.very_verbose
            }
            MemlimitAdjustment::SingleThreaded | MemlimitAdjustment::DictSize { .. } => {
                config.quiet == 0
            }
        };
        if shown {
            print_message(&format!(
                "{program}: {}",
                memlimit_adjustment_message(adjustment, limit)
            ));
        }
    }
    result
}

/// Prints the full filter chain for `-vv`. Prints nothing if the chain is invalid; that is
/// reported later.
fn show_filter_chain(filters: &[FilterConfig], program: &str) {
    if let Ok(chain) = encoder_filters_string(filters) {
        print_message(&format!("{program}: Filter chain: {chain}"));
    }
}

/// Prints for `-vv` the thread count and the memory the encoder and decoder need, before the
/// settings are fitted to the limit. Prints nothing if usage can't be computed; that is
/// reported later.
fn show_memory_usage(options: &CompressionOptions, config: &CliConfig, program: &str) {
    let Ok(usage) = options.memory_usage() else {
        return;
    };
    if let Some(threads) = usage.threads {
        print_message(&format!("{program}: Using up to {threads} threads."));
    }
    let limit = compression_memory_limit(config).map_or(u64::MAX, std::num::NonZeroU64::get);
    print_message(&format!(
        "{program}: {}",
        memory_needed_message(usage.encoder, limit)
    ));
    if let Some(decoder) = usage.decoder {
        print_message(&format!(
            "{program}: Decompression will need {} MiB of memory.",
            format_int(round_up_to_mib(decoder))
        ));
    }
}

/// Checks the settings for `--flush-timeout` (see [`check_compression_settings`]).
fn check_flush_timeout(config: &CliConfig, program: &str) -> Result<()> {
    let preset = match resolve_encode_format(config) {
        EncodeFormat::Lzma => FilterType::Lzma1,
        EncodeFormat::Xz | EncodeFormat::Raw => FilterType::Lzma2,
    };
    for (chain, filters) in used_chains(config) {
        let filter_types: Vec<FilterType> = filters.map_or_else(
            || vec![preset],
            |filters| filters.iter().map(|filter| filter.filter_type).collect(),
        );
        // Only LZMA2 and Delta support flushing.
        let compatible = filter_types
            .iter()
            .all(|filter| matches!(filter, FilterType::Lzma2 | FilterType::Delta));
        if !compatible {
            return Err(DiagnosticCause::from(
                Error::FlushTimeoutIncompatibleFilters { chain },
            ));
        }
    }

    if uses_multiple_threads(config) && config.quiet == 0 {
        print_message(&format!(
            "{program}: Switching to single-threaded mode due to --flush-timeout"
        ));
    }
    Ok(())
}

/// Checks that the multi-threaded `.xz` encoder can derive a default Block size from every
/// used chain when `--block-size` is not given (see [`check_compression_settings`]).
fn check_mt_block_size(config: &CliConfig) -> Result<()> {
    // `--flush-timeout` selects the single-threaded encoder.
    let multithreaded = uses_multiple_threads(config) && config.flush_timeout.is_none();
    if resolve_encode_format(config) != EncodeFormat::Xz
        || !multithreaded
        || config.block_size.is_some()
    {
        return Ok(());
    }
    // The presets are always supported.
    for (chain, filters) in used_chains(config) {
        if filters.is_some_and(|filters| mt_block_size(filters).is_none()) {
            return Err(DiagnosticCause::from(Error::UnsupportedChainOptions {
                chain,
            }));
        }
    }
    Ok(())
}

/// Checks the raw decoder's memory usage against the decompression limit, printing the chain
/// and usage first with `-vv` (see [`check_compression_settings`]).
fn check_raw_decompression_settings(config: &CliConfig, program: &str) -> Result<()> {
    if config.very_verbose {
        if let Ok(filters) = raw_decompression_filters(config) {
            show_filter_chain(&filters, program);
            if let Some(required) = raw_decoder_memusage(&filters) {
                let limit = config
                    .memory_limit
                    .filter(|&limit| limit != 0)
                    .unwrap_or(u64::MAX);
                print_message(&format!(
                    "{program}: {}",
                    memory_needed_message(required, limit)
                ));
            }
        }
    }

    let Ok(options) = build_raw_decompression_options(config) else {
        return Ok(());
    };
    match options.validate() {
        Err(PipelineError::MemlimitTooLow {
            required, limit, ..
        }) => Err(DiagnosticCause::from(Error::MemlimitTooLow {
            required,
            limit,
        })),
        Err(PipelineError::Backend(BackendError::OptionsError)) => {
            Err(DiagnosticCause::from(Error::UnsupportedCompressionSettings))
        }
        _ => Ok(()),
    }
}

/// Returns xz's message for a memory limit `adjustment`; `limit` is used unless the
/// adjustment carries its own.
fn memlimit_adjustment_message(adjustment: MemlimitAdjustment, limit: u64) -> String {
    match adjustment {
        MemlimitAdjustment::Threads { from, to, limit } => format!(
            "Reduced the number of threads from {} to {} to not exceed the memory usage limit \
             of {} MiB",
            format_int(from.into()),
            format_int(to.into()),
            format_int(round_up_to_mib(limit))
        ),
        MemlimitAdjustment::SoftLimitExceeded {
            from,
            required,
            limit,
        } => format!(
            "Reduced the number of threads from {} to one. The automatic memory usage limit of \
             {} MiB is still being exceeded. {} MiB of memory is required. Continuing anyway.",
            format_int(from.into()),
            format_int(round_up_to_mib(limit)),
            format_int(round_up_to_mib(required))
        ),
        MemlimitAdjustment::SingleThreaded => format!(
            "Switching to single-threaded mode to not exceed the memory usage limit of \
             {} MiB",
            format_int(round_up_to_mib(limit))
        ),
        MemlimitAdjustment::DictSize {
            chain,
            filter,
            from,
            to,
        } => {
            let lzma = if filter == FilterType::Lzma1 { 1 } else { 2 };
            let chain = if chain == 0 {
                String::new()
            } else {
                format!(" for --filters{chain}")
            };
            format!(
                "Adjusted LZMA{lzma} dictionary size{chain} from {} MiB to {} MiB to not exceed \
                 the memory usage limit of {} MiB",
                format_int((from >> 20).into()),
                format_int((to >> 20).into()),
                format_int(round_up_to_mib(limit))
            )
        }
    }
}

/// Compresses `input` into `output` with the settings of `config`.
///
/// # Errors
///
/// Fails on an invalid level or filter options, a memory limit too low for the settings, an
/// encoder error, or an I/O error.
pub fn compress_file(
    input: impl io::Read,
    output: impl io::Write,
    config: &CliConfig,
) -> Result<()> {
    finish_compression(
        start_compression(input, config)?,
        output,
        &mut StreamSummary::default(),
    )
}

/// Creates the encoder for `input` without reading or writing anything, so invalid options
/// are reported before an output file is created.
///
/// # Errors
///
/// The errors of [`compress_file`] that occur before any data is compressed.
pub(crate) fn start_compression<R: io::Read>(
    input: R,
    config: &CliConfig,
) -> Result<PreparedCompression<R>> {
    let options = build_compression_options(config)?;
    prepare_compress(input, &options)
        .map_err(|e| diagnostic_from_pipeline_error(e, |message| Error::Compression { message }))
}

/// Runs a compression from [`start_compression`] into `output`, reporting to `progress` (see
/// [`PreparedCompression::run_tracked`]).
///
/// # Errors
///
/// The errors of [`compress_file`] that occur while compressing.
pub(crate) fn finish_compression<R: io::Read>(
    compression: PreparedCompression<R>,
    output: impl io::Write,
    progress: &mut impl ProgressSink,
) -> Result<()> {
    compression
        .run_tracked(output, progress)
        .map_err(|e| diagnostic_from_pipeline_error(e, |message| Error::Compression { message }))?;
    Ok(())
}

/// Returns the soft and hard decompression memory limits.
///
/// The hard limit is `--memlimit-decompress` (none if unset or zero). The soft limit, which
/// makes the multi-threaded decoder use fewer threads, is `--memlimit-mt-decompress` or
/// [`default_mt_memlimit`], capped to the hard limit. With one thread the soft limit is the
/// minimum, so the decoder runs in the calling thread instead of buffering whole Blocks.
fn decompression_memlimits(config: &CliConfig) -> (NonZeroU64, NonZeroU64) {
    let hard_limit = config
        .memory_limit
        .and_then(NonZeroU64::new)
        .unwrap_or(NonZeroU64::MAX);
    if decompresses_with_one_thread(config) {
        return (NonZeroU64::MIN, hard_limit);
    }
    let mt_limit = config
        .mt_memory_limit
        .and_then(NonZeroU64::new)
        .or_else(|| NonZeroU64::new(default_mt_memlimit()))
        .map_or(hard_limit, |limit| limit.min(hard_limit));
    (mt_limit, hard_limit)
}

/// Returns `true` if `.xz` input is decoded with one thread: `-T1`, `-T+1`, or an automatic
/// count on a single processor.
fn decompresses_with_one_thread(config: &CliConfig) -> bool {
    match config.threads {
        Some(1) => true,
        Some(0) | None => xz_pipeline::cpu_threads() == 1,
        Some(_) => false,
    }
}

/// Applies [`decompression_memlimits`] to `options`.
fn apply_memlimit(options: DecompressionOptions, config: &CliConfig) -> DecompressionOptions {
    let (soft_limit, hard_limit) = decompression_memlimits(config);
    options
        .with_memlimit(soft_limit)
        .with_memlimit_stop(Some(hard_limit))
}

/// Applies `--threads` to decompression options. Only `.xz` input uses it, including
/// auto-detected `.xz`.
fn apply_threads_for_decompression(
    options: DecompressionOptions,
    config: &CliConfig,
) -> DecompressionOptions {
    let Some(threads) = config.threads else {
        return options;
    };

    if matches!(
        config.format,
        xz_pipeline::config::DecodeMode::Lzma | xz_pipeline::config::DecodeMode::Lzip
    ) {
        return options;
    }

    options.with_threads(xz_pipeline::Threading::Exact(threads))
}

/// Returns the decoder flags for `config`.
fn build_decoder_flags(config: &CliConfig) -> Flags {
    let mut flags = if config.single_stream {
        Flags::empty()
    } else {
        Flags::CONCATENATED
    };

    // An unsupported check isn't worth a warning when checks are ignored anyway.
    if config.ignore_check {
        flags |= Flags::IGNORE_CHECK;
    } else {
        flags |= Flags::UNSUPPORTED_CHECK;
    }

    flags
}

/// Returns the filter chain for decoding raw data: the default chain, or the preset's LZMA2.
fn raw_decompression_filters(config: &CliConfig) -> Result<Vec<FilterConfig>> {
    if config.filters.is_empty() {
        raw_preset_filters(resolve_compression_level(config)?)
    } else {
        Ok(config.filters.clone())
    }
}

/// Builds the decompression options for raw data (see [`raw_decompression_filters`]).
fn build_raw_decompression_options(config: &CliConfig) -> Result<DecompressionOptions> {
    let filters = raw_decompression_filters(config)?;

    // Trailing input after the raw stream is corrupt data unless `--single-stream` ignores it.
    let options = DecompressionOptions::default()
        .with_mode(config.format)
        .with_flags(build_decoder_flags(config))
        .with_raw_filters(filters)
        .with_input_buffer_size(IO_BUFFER_SIZE)
        .with_output_buffer_size(IO_BUFFER_SIZE)
        .with_abort_check(signals::coding_aborted);

    Ok(apply_memlimit(options, config))
}

/// Positions of Stream Headers with an unsupported check, not yet reported.
type UnsupportedChecks = Mutex<Vec<StreamSummary>>;

/// Takes the positions recorded in `unsupported_checks`.
fn take_unsupported_checks(unsupported_checks: &UnsupportedChecks) -> Vec<StreamSummary> {
    // Only push and take happen under the lock, so the data is consistent after a panic.
    let mut positions = unsupported_checks
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    std::mem::take(&mut *positions)
}

/// Emits one [`Warning::UnsupportedCheck`] per recorded Stream via
/// [`WarningSink::warn_while_processing`].
fn report_unsupported_checks(
    unsupported_checks: &UnsupportedChecks,
    warnings: &mut impl WarningSink,
) {
    for position in take_unsupported_checks(unsupported_checks) {
        warnings.warn_while_processing(Warning::UnsupportedCheck, position);
    }
}

/// Forwards decompression progress to `report`, flushing pending unsupported-check warnings
/// first.
///
/// Progress is recorded after each decoder step but before its output is written, so each
/// warning lands between the data before and after its Stream Header, as in XZ Utils.
struct UnsupportedCheckReporter<'a, R> {
    report: &'a mut R,
    unsupported_checks: &'a UnsupportedChecks,
}

impl<R: WarningSink + ProgressSink> ProgressSink for UnsupportedCheckReporter<'_, R> {
    fn record(&mut self, position: StreamSummary) {
        report_unsupported_checks(self.unsupported_checks, self.report);
        self.report.record(position);
    }

    fn step(&mut self) {
        self.report.step();
    }

    fn failed(&mut self, coder: Box<dyn FailedCoder>) {
        self.report.failed(coder);
    }
}

/// Warning sink for decompression whose progress isn't tracked.
struct Untracked<'a>(&'a mut dyn WarningSink);

impl WarningSink for Untracked<'_> {
    fn warn(&mut self, warning: Warning) {
        self.0.warn(warning);
    }

    fn warn_while_processing(&mut self, warning: Warning, position: StreamSummary) {
        self.0.warn_while_processing(warning, position);
    }
}

impl ProgressSink for Untracked<'_> {
    fn record(&mut self, _position: StreamSummary) {}
}

/// Decompresses `input` into `output` in the format selected by `config`.
///
/// With `--stdout --force` (`xz -dcf`, `xzcat -f`) input in an unknown format is copied
/// through unchanged.
///
/// # Returns
///
/// One warning per `.xz` Stream whose check is unsupported (none with `--ignore-check`;
/// `--no-warn` doesn't hide them). On failure these are dropped; [`crate::run_cli`] reports
/// them.
///
/// # Errors
///
/// Fails on corrupt or unsupported input, an exceeded memory limit, or an I/O error.
pub fn decompress_file(
    input: impl io::Read,
    output: impl io::Write,
    config: &CliConfig,
) -> Result<Vec<Warning>> {
    let mut warnings = Vec::new();
    decompress_file_with_warnings(input, output, config, &mut warnings)?;
    Ok(warnings)
}

/// Like [`decompress_file`], but passes warnings to `warnings` as soon as each Stream Header
/// is reached, even if decompression fails later.
///
/// # Errors
///
/// The errors of [`decompress_file`].
pub(crate) fn decompress_file_with_warnings(
    input: impl io::Read,
    output: impl io::Write,
    config: &CliConfig,
    warnings: &mut dyn WarningSink,
) -> Result<()> {
    start_decompression(input, config, warnings)?.finish(output, &mut Untracked(warnings))
}

/// Decompression of an input started by [`start_decompression`].
pub(crate) struct StartedDecompression<R> {
    decompression: PreparedDecompression<R>,
    /// Unsupported-check Streams not yet reported.
    unsupported_checks: Arc<UnsupportedChecks>,
}

/// Detects the format and decodes the headers of `input` without producing output, so bad
/// input (wrong format, corrupt headers, too much memory) is reported before an output file
/// is created. Unsupported-check warnings reached so far go to `warnings`, even on failure.
///
/// # Errors
///
/// Returns the errors of [`decompress_file`] that occur before any output is produced.
pub(crate) fn start_decompression<R: io::Read>(
    input: R,
    config: &CliConfig,
    warnings: &mut dyn WarningSink,
) -> Result<StartedDecompression<R>> {
    let unsupported_checks = Arc::new(UnsupportedChecks::default());
    let options = build_decompression_options(config, &unsupported_checks)?;

    let result = prepare_decompress(input, &options);
    // No data has been processed yet, so there are no progress statistics to show first.
    for _ in take_unsupported_checks(&unsupported_checks) {
        warnings.warn(Warning::UnsupportedCheck);
    }
    let decompression = result.map_err(|e| {
        diagnostic_from_pipeline_error(e, |message| Error::Decompression { message })
    })?;

    Ok(StartedDecompression {
        decompression,
        unsupported_checks,
    })
}

impl<R: io::Read> StartedDecompression<R> {
    /// Decompresses into `output`, reporting progress to `report` (see
    /// [`PreparedDecompression::run_tracked`]).
    ///
    /// Unsupported-check warnings are reported before the data following their Stream Header,
    /// and also when decompression fails.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`decompress_file`] that occur while decompressing.
    pub(crate) fn finish(
        self,
        output: impl io::Write,
        report: &mut (impl WarningSink + ProgressSink),
    ) -> Result<()> {
        let mut progress = UnsupportedCheckReporter {
            report: &mut *report,
            unsupported_checks: &self.unsupported_checks,
        };
        let result = self.decompression.run_tracked(output, &mut progress);
        report_unsupported_checks(&self.unsupported_checks, report);
        result.map_err(|e| {
            diagnostic_from_pipeline_error(e, |message| Error::Decompression { message })
        })?;
        Ok(())
    }
}

/// Builds the decompression options, recording unsupported-check Streams in
/// `unsupported_checks`.
///
/// The decoder stops soon after a signal is caught (see [`crate::install_signal_handlers`]),
/// even while waiting for worker threads or when nothing is written, as with `--test`.
fn build_decompression_options(
    config: &CliConfig,
    unsupported_checks: &Arc<UnsupportedChecks>,
) -> Result<DecompressionOptions> {
    if config.format == xz_pipeline::config::DecodeMode::Raw {
        return build_raw_decompression_options(config);
    }

    // Unknown input is copied through only with `-dcf` (`xzcat -f`); `--test` must report it
    // as an error.
    let to_stdout = match config.mode {
        crate::config::OperationMode::Decompress => config.stdout,
        crate::config::OperationMode::Cat => true,
        _ => false,
    };
    let unknown_input_policy = if to_stdout && config.force {
        UnknownInputPolicy::Passthrough
    } else if config.leave_format_to_decoder {
        UnknownInputPolicy::Decode
    } else {
        UnknownInputPolicy::Error
    };

    // Only the multi-threaded `.xz` decoder uses the timeout.
    let options = DecompressionOptions::default()
        .with_mode(config.format)
        .with_flags(build_decoder_flags(config))
        .with_unknown_input_policy(unknown_input_policy)
        .with_timeout(Some(MT_TIMEOUT))
        .with_input_buffer_size(IO_BUFFER_SIZE)
        .with_output_buffer_size(IO_BUFFER_SIZE)
        .with_abort_check(signals::coding_aborted);
    let options = apply_threads_for_decompression(options, config);
    let unsupported_checks = Arc::clone(unsupported_checks);
    Ok(
        apply_memlimit(options, config).with_unsupported_check_handler(move |_, position| {
            unsupported_checks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(position);
        }),
    )
}

/// Checks that `--list` is used with `.xz` or auto-detection, before any file is listed.
///
/// # Errors
///
/// [`Error::ListFormatUnsupported`] for any other format.
pub(crate) fn check_list_format(config: &CliConfig) -> Result<()> {
    match config.format {
        xz_pipeline::config::DecodeMode::Auto | xz_pipeline::config::DecodeMode::Xz => Ok(()),
        format => Err(DiagnosticCause::from(Error::ListFormatUnsupported {
            lzma: format == xz_pipeline::config::DecodeMode::Lzma,
        })),
    }
}

/// Converts an error from reading `--list` information.
fn list_error(err: PipelineError) -> DiagnosticCause {
    match err {
        PipelineError::Io(source) => DiagnosticCause::from(Error::SeekInput {
            source: IoErrorNoCode::new(source),
        }),
        err => diagnostic_from_pipeline_error(err, |message| Error::FileInfoExtraction { message }),
    }
}

/// Lists `input_path` as `xz --list` would, as the only file.
///
/// # Errors
///
/// Fails if `--list` doesn't support the format or listing fails (see [`list_file_with`]).
pub fn list_file(input_path: &Path, config: &CliConfig) -> Result<()> {
    check_list_format(config)?;
    let mut lister = Lister::new(list_output(), config, Some(1));
    lister.start_file(Some(input_path))?;
    list_file_with(input_path, config, &mut lister)?;
    lister.finish()
}

/// Lists `input_path` with `lister`, after [`Lister::start_file`] has been called for it.
///
/// # Errors
///
/// Fails if the file can't be read or isn't valid `.xz`, the memory limit is exceeded, or
/// writing the output fails.
pub(crate) fn list_file_with<W: io::Write>(
    input_path: &Path,
    config: &CliConfig,
    lister: &mut Lister<W>,
) -> Result<()> {
    let mut file = crate::io::open_input_file(input_path, config)?;

    // Reject files too small to be valid before decoding anything.
    let file_size = file
        .metadata()
        .map_err(|source| {
            DiagnosticCause::from(Error::OpenInput {
                source: IoErrorNoCode::new(source),
            })
        })?
        .len();
    if file_size == 0 {
        return Err(DiagnosticCause::from(Error::ListFileEmpty));
    }
    if file_size < 2 * XZ_STREAM_HEADER_SIZE as u64 {
        return Err(DiagnosticCause::from(Error::ListFileTooSmall));
    }

    let memlimit = config.memory_limit.and_then(std::num::NonZeroU64::new);
    let info = file_info::extract_file_info(&mut file, memlimit).map_err(list_error)?;

    lister.list_file(input_path, &info, |block| {
        file_info::read_block_details(&mut file, block).map_err(list_error)
    })
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use xz_pipeline::options::{default_mt_memlimit, FilterType, MemlimitAdjustment};
    use xz_pipeline::Error as PipelineError;

    use super::{
        decompression_memlimits, diagnostic_from_pipeline_error, memlimit_adjustment_message,
    };
    use crate::config::CliConfig;
    use crate::error::{Diagnostic, Error};
    use crate::io::SeekError;

    /// Write errors are about `(stdout)`, and a failed sparse seek is reported as such.
    #[test]
    fn stdout_write_errors_are_about_stdout() {
        let source = || std::io::Error::other("Input/output error");
        let cases = [
            (source(), "Write error: Input/output error"),
            (
                SeekError::wrap(source()),
                "Seeking failed when trying to create a sparse file: Input/output error",
            ),
        ];
        for (err, message) in cases {
            let cause = diagnostic_from_pipeline_error(PipelineError::Write(err), |message| {
                Error::Decompression { message }
            });
            let diagnostic = Diagnostic::new(cause, "xz", Some(std::path::Path::new("input")));
            assert_eq!(diagnostic.to_string(), format!("xz: (stdout): {message}"));
        }
    }

    /// One thread gives the minimum soft limit; more threads use `--memlimit-mt-decompress`
    /// capped to `--memlimit-decompress`. The hard limit is the same either way.
    #[test]
    fn decompression_memlimits_depend_on_threads() {
        const MIB: u64 = 1 << 20;
        let limit = |value| NonZeroU64::new(value).unwrap();
        let cases = [
            (Some(1), false, Some(64 * MIB), None, (1, 64 * MIB)),
            (Some(1), true, Some(64 * MIB), Some(32 * MIB), (1, 64 * MIB)),
            (Some(1), false, None, None, (1, u64::MAX)),
            (
                Some(2),
                false,
                Some(64 * MIB),
                Some(32 * MIB),
                (32 * MIB, 64 * MIB),
            ),
            (
                Some(2),
                false,
                Some(64 * MIB),
                Some(128 * MIB),
                (64 * MIB, 64 * MIB),
            ),
            (
                Some(2),
                false,
                None,
                None,
                (default_mt_memlimit(), u64::MAX),
            ),
        ];
        for (threads, force_mt, memory_limit, mt_memory_limit, (soft, hard)) in cases {
            let config = CliConfig {
                threads,
                force_mt,
                memory_limit,
                mt_memory_limit,
                ..CliConfig::default()
            };
            assert_eq!(
                decompression_memlimits(&config),
                (limit(soft), limit(hard)),
                "{threads:?} {force_mt} {memory_limit:?} {mt_memory_limit:?}"
            );
        }
    }

    /// Memory limit adjustment messages match xz, with sizes rounded up to MiB.
    #[test]
    fn memlimit_adjustment_messages_round_up_to_mib() {
        const MIB: u64 = 1 << 20;
        let cases = [
            (
                MemlimitAdjustment::Threads {
                    from: 3,
                    to: 1,
                    limit: 1500 * MIB,
                },
                "Reduced the number of threads from 3 to 1 to not exceed the memory usage limit \
                 of 1500 MiB",
            ),
            (
                MemlimitAdjustment::SoftLimitExceeded {
                    from: 8,
                    required: 674 * MIB - 1,
                    limit: 400 * MIB + 1,
                },
                "Reduced the number of threads from 8 to one. The automatic memory usage limit \
                 of 401 MiB is still being exceeded. 674 MiB of memory is required. Continuing \
                 anyway.",
            ),
            (
                MemlimitAdjustment::SingleThreaded,
                "Switching to single-threaded mode to not exceed the memory usage limit of \
                 100 MiB",
            ),
            (
                MemlimitAdjustment::DictSize {
                    chain: 2,
                    filter: FilterType::Lzma1,
                    from: 64 << 20,
                    to: 8 << 20,
                },
                "Adjusted LZMA1 dictionary size for --filters2 from 64 MiB to 8 MiB to not \
                 exceed the memory usage limit of 100 MiB",
            ),
        ];
        for (adjustment, expected) in cases {
            assert_eq!(memlimit_adjustment_message(adjustment, 100 * MIB), expected);
        }
    }
}
