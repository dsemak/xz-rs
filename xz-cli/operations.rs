//! Compression and decompression operations for XZ CLI.

use std::io;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use xz_core::{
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
    BackendError, Error as CoreError, UnknownInputPolicy, XZ_STREAM_HEADER_SIZE,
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

/// Resolve the output container format for compression.
///
/// `--format=lzip` never gets here, because parsing the arguments refuses it for compression
/// like upstream does.
fn resolve_encode_format(config: &CliConfig) -> EncodeFormat {
    match config.format {
        xz_core::config::DecodeMode::Lzma => EncodeFormat::Lzma,
        xz_core::config::DecodeMode::Raw => EncodeFormat::Raw,
        xz_core::config::DecodeMode::Auto
        | xz_core::config::DecodeMode::Xz
        | xz_core::config::DecodeMode::Lzip => EncodeFormat::Xz,
    }
}

/// Returns a human-readable error message corresponding to a `CoreError`.
fn xz_message_from_core_error(err: &CoreError) -> String {
    match err {
        CoreError::Backend(backend) => backend.xz_message().to_string(),
        CoreError::InvalidOption(message) => message.clone(),
        _ => err.to_string(),
    }
}

/// Converts an error of the compression or decompression pipeline into a diagnostic, wrapping
/// its message with `to_error`.
///
/// Like upstream, failing to read the input is a read error about the input. Failing to write
/// the output is a write error about standard output, which a broken pipe is kept as too, so
/// that it can be handled like upstream `xz` and `xzdec` do, unless seeking over a hole of
/// sparse output has failed (see [`SeekError`]). When the output is written to a file,
/// [`crate::io::OutputFile::abort`] reports an error about that file instead.
///
/// Errors about the memory usage limit keep the required memory and the limit, which
/// upstream reports on a second line (see [`Error::detail`]). Failing to change the filter
/// chain keeps the number of the chain, which upstream reports in a fatal error (see
/// [`Error::is_fatal`]).
fn diagnostic_from_core_error(err: CoreError, to_error: fn(String) -> Error) -> DiagnosticCause {
    match err {
        CoreError::Read(source) => DiagnosticCause::from(Error::ReadInput {
            source: IoErrorNoCode::new(source),
        }),
        CoreError::Write(source) => match source.downcast::<SeekError>() {
            Ok(seek) => DiagnosticCause::from(Error::SeekSparseOutput {
                path: None,
                source: IoErrorNoCode::new(seek.into_inner()),
            }),
            Err(source) => DiagnosticCause::from(Error::WriteCodedOutput {
                source: IoErrorNoCode::new(source),
            }),
        },
        CoreError::MemlimitTooLow {
            required, limit, ..
        } => DiagnosticCause::from(Error::MemlimitTooLow { required, limit }),
        CoreError::MemlimitExceeded { required, limit } => {
            DiagnosticCause::from(Error::MemlimitExceeded { required, limit })
        }
        CoreError::FilterChainChange { chain, source } => {
            DiagnosticCause::from(Error::FilterChainChange {
                chain,
                message: source.xz_message().to_string(),
            })
        }
        err => DiagnosticCause::from(to_error(xz_message_from_core_error(&err))),
    }
}

/// Compute the effective compression level, applying `--extreme` when requested.
fn resolve_compression_level(config: &CliConfig) -> Result<Compression> {
    // Extreme is a modifier that applies to the selected preset level, not a separate level.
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
            // Invariant: `Compression::to_preset()` returns a valid xz preset level (`0..=9`).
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

/// Returns the filter chain of the preset `level` for raw data: LZMA2 with the options of the
/// preset, like upstream `xz` uses with `--format=raw`.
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

/// Returns `true` if the default filter chain is used for compression: always unless
/// `--block-list` is used, and then only if a Block uses it.
fn uses_default_chain(config: &CliConfig) -> bool {
    config.block_list.is_empty() || config.block_list.iter().any(|entry| entry.chain == 0)
}

/// Returns the filter chains that the Blocks use for compression by number in ascending
/// order, like upstream: the default chain unless `--block-list` is used, and otherwise
/// those of the list. The default chain is `None` if it is the preset, and chains that
/// aren't set are left out.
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

/// Returns `true` if the number of threads selects the multi-threaded `.xz` encoder, which
/// an automatic number does even with one processor like in upstream.
fn uses_multiple_threads(config: &CliConfig) -> bool {
    match config.threads {
        Some(1) => config.force_mt,
        _ => true,
    }
}

/// Checks that the default filter chain can be used with the output format like upstream
/// `xz` does: `.lzma` supports only LZMA1, and `.xz` doesn't support LZMA1. The presets use
/// the filter that the format supports.
///
/// # Errors
///
/// Returns [`Error::LzmaFormatRequiresLzma1`] or [`Error::Lzma1InXzFormat`] if the format
/// doesn't support the chain.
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

/// Applies the filter chains of `config` to the compression options of `encode_format`,
/// whose support of the default chain must have been checked (see
/// [`check_filters_for_format`]).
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

/// Apply `--threads` to compression options when supported by the container format.
fn apply_threads_for_compression(
    options: CompressionOptions,
    config: &CliConfig,
    encode_format: EncodeFormat,
) -> CompressionOptions {
    let Some(threads) = config.threads else {
        return options;
    };

    if matches!(encode_format, EncodeFormat::Lzma | EncodeFormat::Raw) {
        // `.lzma` is always single-threaded. Keep CLI compatibility by accepting `--threads`
        // but ignoring it for these single-threaded formats.
        return options;
    }

    options
        .with_threads(xz_core::Threading::Exact(threads))
        .with_force_mt(config.force_mt)
}

/// Returns the memory usage limit for compression, or `None` if it is not limited.
///
/// Like upstream, a limit of zero means the default, which is no limit.
fn compression_memory_limit(config: &CliConfig) -> Option<std::num::NonZeroU64> {
    config
        .compression_memory_limit
        .and_then(std::num::NonZeroU64::new)
}

/// Timeout of the multi-threaded encoder and decoder, after which they return even if they
/// have made no progress, so that a caught signal is noticed. Upstream `xz` uses the same.
const MT_TIMEOUT: Duration = Duration::from_millis(300);

/// Size of the input and output buffers of the encoder and the decoder, like upstream
/// `IO_BUFFER_SIZE`.
///
/// Like upstream, the encoder writes its output in chunks of this size and the decoder writes
/// the output of each of its steps, so the output that the progress indicator counts when
/// writing it fails runs ahead of the output that has been written by at most this.
const IO_BUFFER_SIZE: NonZeroUsize = NonZeroUsize::new(8192).unwrap();

/// Build the compression options from the CLI configuration.
///
/// Like upstream, compression stops soon after a signal has been caught (see
/// [`crate::install_signal_handlers`]), also while the multi-threaded encoder waits for its
/// worker threads.
fn build_compression_options(config: &CliConfig) -> Result<CompressionOptions> {
    let encode_format = resolve_encode_format(config);

    let compression_level = resolve_compression_level(config)?;

    // Only `.xz` has a multi-threaded encoder and Blocks, and the other formats reject a
    // timeout. Like upstream, `--block-size` is ignored with them.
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

/// Checks the compression settings like upstream `xz` does before processing any file.
///
/// The default filter chain must be supported by the output format. With `--flush-timeout`,
/// the filter chains must support flushing, and like upstream, a warning is printed to
/// stderr unless `--quiet` is used if the multi-threaded encoder would otherwise be used, as
/// the single-threaded one is used instead (see
/// [`CompressionOptions::with_flush_on_timeout`]).
///
/// The compression settings are then checked against the memory usage limit.
///
/// If the settings have to be adjusted to meet the limit (see
/// [`CompressionOptions::with_memlimit`]), a warning about each change is printed to stderr
/// unless `--quiet` is used. Like upstream, the warnings don't affect the exit status.
///
/// With `--format=raw`, the filter chain is also used to decompress or test raw data, so
/// like upstream, a warning is printed unless `--quiet` is used if it is a preset, whose
/// options may change between versions. When decompressing or testing, the memory usage of
/// the raw decoder is checked against the limit for decompression instead, as upstream does
/// too. Nothing is checked in other modes. Invalid options are not reported here but when
/// processing each file.
///
/// With `-vv` ([`CliConfig::very_verbose`]), like upstream, the default filter chain, the
/// number of threads of the multi-threaded encoder, the memory that the encoder and the
/// decoder need, and the changes to the number of threads made to meet the limit are printed
/// to stderr too.
///
/// # Parameters
///
/// * `config` - CLI configuration specifying the compression settings and the limit
/// * `program` - Program name to prefix the warnings with
///
/// # Errors
///
/// Returns [`Error::LzmaFormatRequiresLzma1`] or [`Error::Lzma1InXzFormat`] if the output
/// format doesn't support the filter chain, [`Error::FlushTimeoutIncompatibleFilters`] if a
/// filter chain can't be used with `--flush-timeout`, [`Error::UnsupportedChainOptions`] if
/// the multi-threaded encoder doesn't support a filter chain,
/// [`Error::UnsupportedCompressionSettings`] if the encoder or decoder doesn't support the
/// settings, such as a filter chain without LZMA1 or LZMA2 at its end or a too large
/// `--block-size`, and [`Error::MemlimitTooLow`] if the settings cannot be adjusted to meet
/// the limit.
pub fn check_compression_settings(config: &CliConfig, program: &str) -> Result<()> {
    let raw = config.format == xz_core::config::DecodeMode::Raw;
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
        Err(CoreError::MemlimitTooLow {
            required,
            limit,
            adjustments,
        }) => {
            let err = DiagnosticCause::from(Error::MemlimitTooLow { required, limit });
            (adjustments, Err(err))
        }
        // Like upstream, settings whose memory usage can't be calculated, such as an invalid
        // filter chain or a Block size too large for the multi-threaded encoder, are
        // reported before any file.
        Err(CoreError::Backend(BackendError::OptionsError)) => {
            return Err(DiagnosticCause::from(Error::UnsupportedCompressionSettings));
        }
        Err(_) => return Ok(()),
    };

    let limit = compression_memory_limit(config).map_or(u64::MAX, std::num::NonZeroU64::get);
    for adjustment in adjustments {
        // Like upstream, changing the number of threads, which doesn't change the output, is
        // reported only for debugging.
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

/// Prints the filter chain `filters` to stderr like upstream `xz -vv` does, with all the
/// options of the filters.
///
/// Nothing is printed if the chain can't be described, as invalid settings are reported
/// afterwards.
fn show_filter_chain(filters: &[FilterConfig], program: &str) {
    if let Ok(chain) = encoder_filters_string(filters) {
        print_message(&format!("{program}: Filter chain: {chain}"));
    }
}

/// Prints the memory usage of the encoder with `options`, before it is fitted to the memory
/// usage limit, to stderr like upstream `xz -vv` does: the number of threads of the
/// multi-threaded encoder, the memory it needs with the limit of `config`, and the memory
/// that decompressing will need.
///
/// Nothing is printed if the memory usage can't be calculated, which is reported afterwards.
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

/// Checks the settings of compression with `--flush-timeout`, see
/// [`check_compression_settings`].
fn check_flush_timeout(config: &CliConfig, program: &str) -> Result<()> {
    // Like upstream, the default filter chain is LZMA1 with `.lzma` and LZMA2 otherwise if it
    // is the preset.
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

/// Checks like upstream that the multi-threaded `.xz` encoder, if it is used without
/// `--block-size`, can determine its default Block size with each filter chain that the
/// Blocks use, see [`check_compression_settings`].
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

/// Checks the memory usage of the raw decoder against the memory usage limit for
/// decompression, see [`check_compression_settings`].
///
/// Like upstream `xz -vv`, the filter chain of the decoder and its memory usage are printed
/// to stderr first if `config` is verbose enough.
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
        Err(CoreError::MemlimitTooLow {
            required, limit, ..
        }) => Err(DiagnosticCause::from(Error::MemlimitTooLow {
            required,
            limit,
        })),
        Err(CoreError::Backend(BackendError::OptionsError)) => {
            Err(DiagnosticCause::from(Error::UnsupportedCompressionSettings))
        }
        _ => Ok(()),
    }
}

/// Returns the message upstream `xz` prints about `adjustment` made to meet the memory usage
/// limit, which is `limit` unless the adjustment holds the limit itself.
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
            // Like upstream, the chains of `--filters1` to `--filters9` are named.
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

/// Compresses data from an input reader to an output writer.
///
/// Uses the XZ compression format with settings specified in [`CliConfig`].
/// Supports configurable compression levels (0-9) and multi-threading.
///
/// # Parameters
///
/// * `input` - Reader providing uncompressed data
/// * `output` - Writer receiving compressed XZ data
/// * `config` - CLI configuration specifying compression level, threads, and verbosity
///
/// # Returns
///
/// Returns `Ok(())` on successful compression.
///
/// # Errors
///
/// Returns an error in these cases:
///
/// - Invalid compression level (must be 0-9)
/// - Invalid thread count (too large for [`u32`])
/// - Memory usage limit too low for the compression settings
/// - Compression operation failure from the underlying XZ library
/// - I/O errors during read or write operations
///
/// # Panics
///
/// This function does not panic during compression conversion.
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

/// Starts compressing `input` without reading or writing anything, like upstream `xz`
/// creates the encoder before it opens the output file.
///
/// So invalid options are reported before the output file is named and created, and an
/// existing output file is left alone even with `--force`.
///
/// # Errors
///
/// Returns the errors of [`compress_file`] that occur before compressing any data.
pub(crate) fn start_compression<R: io::Read>(
    input: R,
    config: &CliConfig,
) -> Result<PreparedCompression<R>> {
    let options = build_compression_options(config)?;
    prepare_compress(input, &options)
        .map_err(|e| diagnostic_from_core_error(e, |message| Error::Compression { message }))
}

/// Finishes the compression started by [`start_compression`], writing the compressed data
/// to `output` and keeping `progress` up to date with the amount of data the encoder has
/// processed and produced (see [`PreparedCompression::run_tracked`]).
///
/// # Errors
///
/// Returns the errors of [`compress_file`] that occur while compressing.
pub(crate) fn finish_compression<R: io::Read>(
    compression: PreparedCompression<R>,
    output: impl io::Write,
    progress: &mut impl ProgressSink,
) -> Result<()> {
    compression
        .run_tracked(output, progress)
        .map_err(|e| diagnostic_from_core_error(e, |message| Error::Compression { message }))?;
    Ok(())
}

/// Returns the soft and hard memory usage limits of decompression like upstream `xz` uses
/// them.
///
/// `--memlimit-decompress` is the hard limit that makes decompression fail in every format,
/// and there is none if it is unset or zero. The multi-threaded `.xz` decoder uses fewer
/// threads to stay within the soft limit: `--memlimit-mt-decompress`, or its default (see
/// [`default_mt_memlimit`]) if it is unset or zero, capped to the hard limit. With one
/// thread, the soft limit is the lowest one so that, like in upstream, the decoder decodes
/// in the calling thread without buffering whole Blocks in a worker thread.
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

/// Returns `true` if upstream `xz` decodes `.xz` input with one thread: with `-T1` or
/// `-T+1`, or with an automatic number of threads on a single processor.
fn decompresses_with_one_thread(config: &CliConfig) -> bool {
    match config.threads {
        Some(1) => true,
        Some(0) | None => xz_core::cpu_threads() == 1,
        Some(_) => false,
    }
}

/// Apply the memory usage limits of [`decompression_memlimits`] to decompression options.
fn apply_memlimit(options: DecompressionOptions, config: &CliConfig) -> DecompressionOptions {
    let (soft_limit, hard_limit) = decompression_memlimits(config);
    options
        .with_memlimit(soft_limit)
        .with_memlimit_stop(Some(hard_limit))
}

/// Apply `--threads` to decompression options.
///
/// Like upstream, the number of threads applies to `.xz` input, also when the format is
/// detected automatically, and is ignored for the other formats.
fn apply_threads_for_decompression(
    options: DecompressionOptions,
    config: &CliConfig,
) -> DecompressionOptions {
    let Some(threads) = config.threads else {
        return options;
    };

    if matches!(
        config.format,
        xz_core::config::DecodeMode::Lzma | xz_core::config::DecodeMode::Lzip
    ) {
        return options;
    }

    options.with_threads(xz_core::Threading::Exact(threads))
}

/// Build decoder flags from CLI configuration.
fn build_decoder_flags(config: &CliConfig) -> Flags {
    let mut flags = if config.single_stream {
        Flags::empty()
    } else {
        Flags::CONCATENATED
    };

    // Like upstream, unsupported integrity checks aren't reported when they wouldn't be
    // verified anyway.
    if config.ignore_check {
        flags |= Flags::IGNORE_CHECK;
    } else {
        flags |= Flags::UNSUPPORTED_CHECK;
    }

    flags
}

/// Returns the filter chain that a raw stream (no container framing) is decoded with: the
/// default filter chain, or LZMA2 with the options of the preset like upstream.
fn raw_decompression_filters(config: &CliConfig) -> Result<Vec<FilterConfig>> {
    if config.filters.is_empty() {
        raw_preset_filters(resolve_compression_level(config)?)
    } else {
        Ok(config.filters.clone())
    }
}

/// Build the decompression options of a raw stream, which is decoded with the filter chain
/// of [`raw_decompression_filters`].
fn build_raw_decompression_options(config: &CliConfig) -> Result<DecompressionOptions> {
    let filters = raw_decompression_filters(config)?;

    // Like upstream, input after the raw stream is corrupt data unless `--single-stream` is
    // used, in which case it is ignored.
    let options = DecompressionOptions::default()
        .with_mode(config.format)
        .with_flags(build_decoder_flags(config))
        .with_raw_filters(filters)
        .with_input_buffer_size(IO_BUFFER_SIZE)
        .with_output_buffer_size(IO_BUFFER_SIZE)
        .with_abort_check(signals::coding_aborted);

    Ok(apply_memlimit(options, config))
}

/// The positions at which the decoder has read the Stream Headers of the Streams whose
/// integrity check isn't supported, since the warnings about them were last passed on.
type UnsupportedChecks = Mutex<Vec<StreamSummary>>;

/// Takes the positions recorded in `unsupported_checks`.
fn take_unsupported_checks(unsupported_checks: &UnsupportedChecks) -> Vec<StreamSummary> {
    // The positions are only ever pushed and taken, so they are consistent after a panic.
    let mut positions = unsupported_checks
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    std::mem::take(&mut *positions)
}

/// Passes the warnings about the Streams whose integrity check isn't supported recorded in
/// `unsupported_checks` to `warnings` as warnings produced while the data is processed
/// (see [`WarningSink::warn_while_processing`]), one per Stream like upstream.
fn report_unsupported_checks(
    unsupported_checks: &UnsupportedChecks,
    warnings: &mut impl WarningSink,
) {
    for position in take_unsupported_checks(unsupported_checks) {
        warnings.warn_while_processing(Warning::UnsupportedCheck, position);
    }
}

/// Receives the progress of decompression for `report`, first passing the warnings about
/// the Streams whose integrity check isn't supported that the decoder has reached to it (see
/// [`report_unsupported_checks`]).
///
/// The progress is recorded after each step of the decoder, before its output is written.
/// So like upstream, which warns as soon as it reaches the Stream Header, the warning
/// precedes the data that is written after it, and the data written before it has already
/// reached the output.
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

/// The warnings of decompression whose progress isn't tracked.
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

/// Decompresses XZ or LZMA data from an input reader to an output writer.
///
/// Automatically detects the compression format (XZ or LZMA) and decompresses
/// accordingly.
///
/// Like upstream `xz`, input that isn't in the selected format is copied to the output
/// unchanged when decompressing to standard output with `--force` (`xz -dcf`, `xzcat -f`).
///
/// # Parameters
///
/// * `input` - Reader providing compressed XZ or LZMA data
/// * `output` - Writer receiving decompressed data
/// * `config` - CLI configuration specifying threads, memory limits, and verbosity
///
/// # Returns
///
/// Returns the non-fatal warnings on successful decompression: one per `.xz` Stream whose
/// integrity check isn't supported and so isn't verified, unless `--ignore-check` is used.
/// Like upstream, `--no-warn` doesn't hide them. If decompression fails, the warnings
/// collected before the error are dropped; the command-line path ([`crate::run_cli`])
/// reports them.
///
/// # Errors
///
/// Returns an error in these cases:
///
/// - Invalid thread count (too large for [`u32`])
/// - Corrupted or invalid input data
/// - Memory limit exceeded during decompression
/// - Decompression operation failure from the underlying XZ library
/// - I/O errors during read or write operations
pub fn decompress_file(
    input: impl io::Read,
    output: impl io::Write,
    config: &CliConfig,
) -> Result<Vec<Warning>> {
    let mut warnings = Vec::new();
    decompress_file_with_warnings(input, output, config, &mut warnings)?;
    Ok(warnings)
}

/// Performs [`decompress_file`], passing the warnings to `warnings` as they are produced.
///
/// Like upstream, which warns about each Stream whose integrity check isn't supported as
/// soon as it reaches it, these warnings precede the data decompressed after the Stream
/// Header is reached, and they are passed even if decompression fails afterwards, e.g.
/// because a later Stream is corrupt.
///
/// # Errors
///
/// Returns the errors of [`decompress_file`].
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
    /// The Streams whose integrity check isn't supported that the decoder has reported since
    /// the warnings about them were last passed on.
    unsupported_checks: Arc<UnsupportedChecks>,
}

/// Starts decompressing `input` without producing any output, like upstream `xz` detects
/// the format and decodes the headers before it opens the output file.
///
/// So input that can't be decompressed (e.g. because it isn't in the selected format, its
/// headers are corrupt, or it needs more memory than allowed) is reported as such before
/// the output file is named and created, and an existing output file is left alone even
/// with `--force`. The warnings about the Streams whose integrity check isn't supported that
/// have been reached are passed to `warnings`, also if this fails.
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
    // Like upstream, these warnings come before the data is processed, so the progress
    // indicator shows nothing before them.
    for _ in take_unsupported_checks(&unsupported_checks) {
        warnings.warn(Warning::UnsupportedCheck);
    }
    let decompression = result
        .map_err(|e| diagnostic_from_core_error(e, |message| Error::Decompression { message }))?;

    Ok(StartedDecompression {
        decompression,
        unsupported_checks,
    })
}

impl<R: io::Read> StartedDecompression<R> {
    /// Finishes the decompression, writing the decompressed data to `output` and keeping the
    /// progress of `report` up to date with the amount of data the decoder has processed and
    /// produced (see [`PreparedDecompression::run_tracked`]).
    ///
    /// The warnings about the Streams whose integrity check isn't supported are passed to
    /// `report` before the data that is decompressed after their Stream Header has been
    /// reached is written, and also if decompression fails.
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
            diagnostic_from_core_error(e, |message| Error::Decompression { message })
        })?;
        Ok(())
    }
}

/// Builds the decompression options from the CLI configuration, counting the Streams whose
/// integrity check isn't supported in `unsupported_checks`.
///
/// Like upstream, decompression stops soon after a signal has been caught (see
/// [`crate::install_signal_handlers`]), also while the multi-threaded decoder waits for its
/// worker threads and while nothing is written, like with `--test`.
fn build_decompression_options(
    config: &CliConfig,
    unsupported_checks: &Arc<UnsupportedChecks>,
) -> Result<DecompressionOptions> {
    if config.format == xz_core::config::DecodeMode::Raw {
        return build_raw_decompression_options(config);
    }

    // Upstream `xz` copies unrecognized input verbatim only with `--decompress --stdout
    // --force`, which `xzcat` implies apart from `--force`. `--test` never passes input
    // through, so that it reports such input as an error.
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

/// Refuses `--list` with a file format other than `.xz`, like upstream `xz` does before
/// listing any file.
///
/// # Errors
///
/// Returns [`Error::ListFormatUnsupported`] if `config` selects another format than `.xz` or
/// automatic detection.
pub(crate) fn check_list_format(config: &CliConfig) -> Result<()> {
    match config.format {
        xz_core::config::DecodeMode::Auto | xz_core::config::DecodeMode::Xz => Ok(()),
        format => Err(DiagnosticCause::from(Error::ListFormatUnsupported {
            lzma: format == xz_core::config::DecodeMode::Lzma,
        })),
    }
}

/// Converts an error of reading the information about a file for `--list`.
fn list_error(err: CoreError) -> DiagnosticCause {
    match err {
        CoreError::Io(source) => DiagnosticCause::from(Error::SeekInput {
            source: IoErrorNoCode::new(source),
        }),
        err => diagnostic_from_core_error(err, |message| Error::FileInfoExtraction { message }),
    }
}

/// Lists information about the XZ file `input_path` like `xz --list` does, as the only
/// file listed.
///
/// # Errors
///
/// Returns an error if the format selected by `config` is not supported by `--list`, or if
/// listing the file or writing to stdout fails (see [`list_file_with`]).
pub fn list_file(input_path: &Path, config: &CliConfig) -> Result<()> {
    check_list_format(config)?;
    let mut lister = Lister::new(list_output(), config, Some(1));
    lister.start_file(Some(input_path))?;
    list_file_with(input_path, config, &mut lister)?;
    lister.finish()
}

/// Lists information about the XZ file `input_path` with `lister`, which has been told to
/// start listing it with [`Lister::start_file`].
///
/// # Errors
///
/// Returns an error if:
///
/// - The file cannot be opened or read
/// - The file is not a valid XZ file
/// - Memory limit is exceeded during analysis
/// - Writing the output fails (e.g., broken pipe)
pub(crate) fn list_file_with<W: io::Write>(
    input_path: &Path,
    config: &CliConfig,
    lister: &mut Lister<W>,
) -> Result<()> {
    let mut file = crate::io::open_input_file(input_path, config)?;

    // Like upstream, files too small to be valid are refused before anything is decoded.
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

    use xz_core::options::{default_mt_memlimit, FilterType, MemlimitAdjustment};
    use xz_core::Error as CoreError;

    use super::{decompression_memlimits, diagnostic_from_core_error, memlimit_adjustment_message};
    use crate::config::CliConfig;
    use crate::error::{Diagnostic, Error};
    use crate::io::SeekError;

    /// Like upstream, failing to write the output to stdout is a write error about `(stdout)`,
    /// unless seeking over a hole of sparse output has failed, which is reported as such.
    #[test]
    fn stdout_write_errors_are_like_upstream() {
        let source = || std::io::Error::other("Input/output error");
        let cases = [
            (source(), "Write error: Input/output error"),
            (
                SeekError::wrap(source()),
                "Seeking failed when trying to create a sparse file: Input/output error",
            ),
        ];
        for (err, message) in cases {
            let cause = diagnostic_from_core_error(CoreError::Write(err), |message| {
                Error::Decompression { message }
            });
            let diagnostic = Diagnostic::new(cause, "xz", Some(std::path::Path::new("input")));
            assert_eq!(diagnostic.to_string(), format!("xz: (stdout): {message}"));
        }
    }

    /// Like upstream, one thread (`-T1`, `-T+1`) makes the soft limit of decompression the
    /// lowest one so that `.xz` input is decoded in the calling thread, while more threads
    /// use `--memlimit-mt-decompress` capped to `--memlimit-decompress`. The hard limit is
    /// the same either way.
    #[test]
    fn decompression_memlimits_are_like_upstream() {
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

    /// The adjustments to the memory usage limit are reported with the messages of upstream,
    /// which round the sizes up to mebibytes.
    #[test]
    fn memlimit_adjustment_messages_are_like_upstream() {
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
