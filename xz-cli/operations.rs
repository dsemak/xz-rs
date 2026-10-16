//! Compression and decompression operations for XZ CLI.

use std::io;
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use xz_core::{
    config::EncodeFormat,
    file_info,
    options::lzma1::Lzma1Options,
    options::{
        default_mt_memlimit, BcjOptions, Compression, CompressionOptions, DecompressionOptions,
        DeltaOptions, FilterConfig, FilterOptions, FilterType, Flags, LzmaOptions,
        MemlimitAdjustment,
    },
    pipeline::{prepare_compress, prepare_decompress, PreparedCompression, PreparedDecompression},
    ratio, BackendError, Error as CoreError, UnknownInputPolicy, XZ_STREAM_HEADER_SIZE,
};

use crate::config::CliConfig;
use crate::error::{DiagnosticCause, Error, IoErrorNoCode, Result, Warning};
use crate::format::list::{list_output, Lister};
use crate::lzma1::parse_lzma1_options;
use crate::signals;
use crate::utils::bytes::round_up_to_mib;

/// Resolve the output container format for compression.
fn resolve_encode_format(config: &CliConfig) -> EncodeFormat {
    if config.format == xz_core::config::DecodeMode::Lzma {
        return EncodeFormat::Lzma;
    }
    if config.format == xz_core::config::DecodeMode::Raw {
        return EncodeFormat::Raw;
    }
    EncodeFormat::Xz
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
/// that it can be handled like upstream `xz` and `xzdec` do. When the output is written to a
/// file, [`crate::io::OutputFile::abort`] reports a write error about that file instead.
///
/// Errors about the memory usage limit keep the required memory and the limit, which
/// upstream reports on a second line (see [`Error::detail`]).
fn diagnostic_from_core_error(err: CoreError, to_error: fn(String) -> Error) -> DiagnosticCause {
    match err {
        CoreError::Read(source) => DiagnosticCause::from(Error::ReadInput {
            source: IoErrorNoCode::new(source),
        }),
        CoreError::Write(source) => DiagnosticCause::from(Error::WriteCodedOutput {
            source: IoErrorNoCode::new(source),
        }),
        CoreError::MemlimitTooLow {
            required, limit, ..
        } => DiagnosticCause::from(Error::MemlimitTooLow { required, limit }),
        CoreError::MemlimitExceeded { required, limit } => {
            DiagnosticCause::from(Error::MemlimitExceeded { required, limit })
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

fn build_lzma1_options(raw_lzma1: &str, compression_level: Compression) -> Result<Lzma1Options> {
    let parsed = parse_lzma1_options(raw_lzma1).map_err(DiagnosticCause::from)?;
    let base_preset = parsed.preset.unwrap_or(compression_level);
    let mut lzma1 = Lzma1Options::from_preset(base_preset).map_err(|e| {
        DiagnosticCause::from(Error::InvalidOption {
            message: format!("unable to apply --lzma1 preset: {e}"),
        })
    })?;

    if let Some(dict) = parsed.dict_size {
        lzma1 = lzma1.with_dict_size(dict);
    }
    if let Some(lc) = parsed.lc {
        lzma1 = lzma1.with_lc(lc);
    }
    if let Some(lp) = parsed.lp {
        lzma1 = lzma1.with_lp(lp);
    }
    if let Some(pb) = parsed.pb {
        lzma1 = lzma1.with_pb(pb);
    }
    if let Some(mode) = parsed.mode {
        lzma1 = lzma1.with_mode(mode);
    }
    if let Some(nice) = parsed.nice_len {
        lzma1 = lzma1.with_nice_len(nice);
    }
    if let Some(mf) = parsed.mf {
        lzma1 = lzma1.with_match_finder(mf);
    }
    if let Some(depth) = parsed.depth {
        lzma1 = lzma1.with_depth(depth);
    }

    Ok(lzma1)
}

fn parse_bcj_options(
    filter_name: &str,
    raw_options: Option<&str>,
) -> Result<Option<FilterOptions>> {
    let Some(raw_options) = raw_options else {
        return Ok(None);
    };
    if raw_options.is_empty() {
        return Ok(Some(FilterOptions::Bcj(BcjOptions::default())));
    }

    let mut start_offset = None;
    for part in raw_options.split(',') {
        let (key, value) = part.split_once('=').ok_or_else(|| {
            DiagnosticCause::from(Error::InvalidOption {
                message: format!("invalid {filter_name} filter option: {part}"),
            })
        })?;

        match key {
            "start" => {
                let parsed = value.parse::<u32>().map_err(|_| {
                    DiagnosticCause::from(Error::InvalidOption {
                        message: format!("invalid {filter_name} start offset: {value}"),
                    })
                })?;
                start_offset = Some(parsed);
            }
            _ => {
                return Err(DiagnosticCause::from(Error::InvalidOption {
                    message: format!("unsupported {filter_name} filter option: {key}"),
                }));
            }
        }
    }

    Ok(Some(FilterOptions::Bcj(BcjOptions {
        start_offset: start_offset.unwrap_or(0),
    })))
}

fn parse_delta_options(raw_options: Option<&str>) -> Result<Option<FilterOptions>> {
    let Some(raw_options) = raw_options else {
        return Ok(Some(FilterOptions::Delta(DeltaOptions::default())));
    };
    if raw_options.is_empty() {
        return Ok(Some(FilterOptions::Delta(DeltaOptions::default())));
    }

    let mut distance = None;
    for part in raw_options.split(',') {
        let (key, value) = part.split_once('=').ok_or_else(|| {
            DiagnosticCause::from(Error::InvalidOption {
                message: format!("invalid delta filter option: {part}"),
            })
        })?;

        match key {
            "dist" => {
                let parsed = value.parse::<u32>().map_err(|_| {
                    DiagnosticCause::from(Error::InvalidOption {
                        message: format!("invalid delta distance: {value}"),
                    })
                })?;
                if !(1..=256).contains(&parsed) {
                    return Err(DiagnosticCause::from(Error::InvalidOption {
                        message: format!("delta distance out of range: {parsed}"),
                    }));
                }
                distance = Some(parsed);
            }
            _ => {
                return Err(DiagnosticCause::from(Error::InvalidOption {
                    message: format!("unsupported delta filter option: {key}"),
                }));
            }
        }
    }

    Ok(Some(FilterOptions::Delta(DeltaOptions {
        distance: distance.unwrap_or(1),
    })))
}

fn parse_filters_chain(
    raw_filters: &str,
    compression_level: Compression,
) -> Result<Vec<FilterConfig>> {
    let mut filters = Vec::new();

    for raw_filter in raw_filters.split_whitespace() {
        let (name, raw_options) = match raw_filter.split_once(':') {
            Some((name, raw_options)) => (name, Some(raw_options)),
            None => (raw_filter, None),
        };

        let filter = match name {
            "lzma2" => {
                let lzma1 =
                    build_lzma1_options(raw_options.unwrap_or_default(), compression_level)?;
                FilterConfig {
                    filter_type: FilterType::Lzma2,
                    options: Some(FilterOptions::Lzma(LzmaOptions::from(&lzma1))),
                }
            }
            "x86" => FilterConfig {
                filter_type: FilterType::X86,
                options: parse_bcj_options("x86", raw_options)?,
            },
            "powerpc" => FilterConfig {
                filter_type: FilterType::PowerPc,
                options: parse_bcj_options("powerpc", raw_options)?,
            },
            "ia64" => FilterConfig {
                filter_type: FilterType::Ia64,
                options: parse_bcj_options("ia64", raw_options)?,
            },
            "arm" => FilterConfig {
                filter_type: FilterType::Arm,
                options: parse_bcj_options("arm", raw_options)?,
            },
            "armthumb" => FilterConfig {
                filter_type: FilterType::ArmThumb,
                options: parse_bcj_options("armthumb", raw_options)?,
            },
            "arm64" => FilterConfig {
                filter_type: FilterType::Arm64,
                options: parse_bcj_options("arm64", raw_options)?,
            },
            "sparc" => FilterConfig {
                filter_type: FilterType::Sparc,
                options: parse_bcj_options("sparc", raw_options)?,
            },
            "riscv" => FilterConfig {
                filter_type: FilterType::RiscV,
                options: parse_bcj_options("riscv", raw_options)?,
            },
            "delta" => FilterConfig {
                filter_type: FilterType::Delta,
                options: parse_delta_options(raw_options)?,
            },
            _ => {
                return Err(DiagnosticCause::from(Error::InvalidOption {
                    message: format!("unsupported filter in --filters: {name}"),
                }));
            }
        };

        filters.push(filter);
    }

    if filters.is_empty() {
        return Err(DiagnosticCause::from(Error::InvalidOption {
            message: "--filters requires at least one filter".into(),
        }));
    }

    Ok(filters)
}

/// Apply `--lzma1` overrides to compression options when encoding `.lzma` or raw streams.
fn apply_lzma1_overrides(
    mut options: CompressionOptions,
    config: &CliConfig,
    encode_format: EncodeFormat,
    compression_level: Compression,
) -> Result<CompressionOptions> {
    let Some(raw_lzma1) = config.lzma1.as_deref() else {
        return Ok(options);
    };

    if !matches!(encode_format, EncodeFormat::Lzma | EncodeFormat::Raw) {
        return Err(DiagnosticCause::from(Error::InvalidOption {
            message: "--lzma1 is only supported with --format=lzma or --format=raw".into(),
        }));
    }

    let lzma1 = build_lzma1_options(raw_lzma1, compression_level)?;
    options = options.with_lzma1_options(Some(lzma1));
    Ok(options)
}

/// Apply `--lzma2` overrides to `.xz` compression options.
fn apply_lzma2_overrides(
    mut options: CompressionOptions,
    config: &CliConfig,
    encode_format: EncodeFormat,
    compression_level: Compression,
) -> Result<CompressionOptions> {
    let Some(raw_lzma2) = config.lzma2.as_deref() else {
        return Ok(options);
    };

    if encode_format != EncodeFormat::Xz {
        return Err(DiagnosticCause::from(Error::InvalidOption {
            message: "--lzma2 is only supported with .xz output".into(),
        }));
    }

    let lzma1 = build_lzma1_options(raw_lzma2, compression_level)?;
    let lzma2 = LzmaOptions::from(&lzma1);
    let filters = vec![FilterConfig {
        filter_type: FilterType::Lzma2,
        options: Some(FilterOptions::Lzma(lzma2)),
    }];

    options = options.with_filters(filters);
    Ok(options)
}

/// Apply `--filters` explicit filter-chain overrides to `.xz` compression options.
fn apply_filters_override(
    mut options: CompressionOptions,
    config: &CliConfig,
    encode_format: EncodeFormat,
    compression_level: Compression,
) -> Result<CompressionOptions> {
    let Some(raw_filters) = config.filters.as_deref() else {
        return Ok(options);
    };

    if encode_format != EncodeFormat::Xz {
        return Err(DiagnosticCause::from(Error::InvalidOption {
            message: "--filters is only supported with .xz output".into(),
        }));
    }

    let filters = parse_filters_chain(raw_filters, compression_level)?;
    options = options.with_filters(filters);
    Ok(options)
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

/// Timeout of the multi-threaded encoder, after which it returns even if it has made no
/// progress, so that a caught signal is noticed. Upstream `xz` uses the same.
const MT_ENCODER_TIMEOUT: Duration = Duration::from_millis(300);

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
    let timeout = xz.then_some(MT_ENCODER_TIMEOUT);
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
        .with_abort_check(signals::compression_aborted);
    let options = apply_lzma1_overrides(options, config, encode_format, compression_level)?;
    let options = apply_lzma2_overrides(options, config, encode_format, compression_level)?;
    let options = apply_filters_override(options, config, encode_format, compression_level)?;
    Ok(apply_threads_for_compression(
        options,
        config,
        encode_format,
    ))
}

/// Checks the compression settings like upstream `xz` does before processing any file.
///
/// With `--flush-timeout`, the filter chain must support flushing, and like upstream, a
/// warning is printed to stderr unless `--quiet` is used if the multi-threaded encoder would
/// otherwise be used, as the single-threaded one is used instead (see
/// [`CompressionOptions::with_flush_on_timeout`]).
///
/// The compression settings are then checked against the memory usage limit.
///
/// If the settings have to be adjusted to meet the limit (see
/// [`CompressionOptions::with_memlimit`]), a warning about each change is printed to stderr
/// unless `--quiet` is used. Like upstream, the warnings don't affect the exit status.
///
/// When decompressing or testing `--format=raw` data, the memory usage of the raw decoder is
/// checked against the limit for decompression instead, as upstream does too. Nothing is
/// checked in other modes. Invalid options are not reported here but when processing each
/// file.
///
/// # Parameters
///
/// * `config` - CLI configuration specifying the compression settings and the limit
/// * `program` - Program name to prefix the warnings with
///
/// # Errors
///
/// Returns [`Error::FlushTimeoutIncompatibleFilters`] if the filter chain can't be used
/// with `--flush-timeout`, [`Error::UnsupportedCompressionSettings`] if the multi-threaded
/// encoder doesn't support the settings, such as a too large `--block-size`, and
/// [`Error::MemlimitTooLow`] if the settings cannot be adjusted to meet the limit.
pub fn check_compression_settings(config: &CliConfig, program: &str) -> Result<()> {
    match config.mode {
        crate::config::OperationMode::Compress => {}
        crate::config::OperationMode::List => return Ok(()),
        _ if config.format == xz_core::config::DecodeMode::Raw => {
            return check_raw_decompression_settings(config);
        }
        _ => return Ok(()),
    }
    if config.flush_timeout.is_some() {
        check_flush_timeout(config, program)?;
    }
    let Ok(options) = build_compression_options(config) else {
        return Ok(());
    };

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
        // Like upstream, settings whose memory usage can't be calculated, such as a Block
        // size too large for the multi-threaded encoder, are reported before any file.
        Err(CoreError::Backend(BackendError::OptionsError)) => {
            return Err(DiagnosticCause::from(Error::UnsupportedCompressionSettings));
        }
        Err(_) => return Ok(()),
    };

    if config.quiet == 0 {
        let limit = compression_memory_limit(config).map_or(u64::MAX, std::num::NonZeroU64::get);
        for adjustment in adjustments {
            eprintln!(
                "{program}: {}",
                memlimit_adjustment_message(adjustment, limit)
            );
        }
    }
    result
}

/// Checks the settings of compression with `--flush-timeout`, see
/// [`check_compression_settings`].
fn check_flush_timeout(config: &CliConfig, program: &str) -> Result<()> {
    // Like upstream, the filter chain is the one given with `--filters`, `--lzma1` or
    // `--lzma2`, or else the preset, which uses LZMA1 with `.lzma` and LZMA2 otherwise.
    let encode_format = resolve_encode_format(config);
    let filters: Vec<FilterType> = if let Some(raw_filters) = config.filters.as_deref() {
        let Ok(filters) = resolve_compression_level(config)
            .and_then(|level| parse_filters_chain(raw_filters, level))
        else {
            return Ok(());
        };
        filters.iter().map(|filter| filter.filter_type).collect()
    } else if config.lzma1.is_some() || config.lzma2.is_some() {
        let lzma1 = config.lzma1.as_ref().map(|_| FilterType::Lzma1);
        let lzma2 = config.lzma2.as_ref().map(|_| FilterType::Lzma2);
        lzma1.into_iter().chain(lzma2).collect()
    } else if encode_format == EncodeFormat::Lzma {
        vec![FilterType::Lzma1]
    } else {
        vec![FilterType::Lzma2]
    };

    // A filter chain that is invalid or can't be used with the format is reported when
    // processing each file, without the warning below, as upstream reports it before
    // checking for flushing.
    let usable = match encode_format {
        EncodeFormat::Xz => !filters.contains(&FilterType::Lzma1),
        EncodeFormat::Lzma => filters == [FilterType::Lzma1],
        EncodeFormat::Raw => true,
    };
    if !usable {
        return Ok(());
    }

    // Only LZMA2 and Delta support flushing.
    let compatible = filters
        .iter()
        .all(|filter| matches!(filter, FilterType::Lzma2 | FilterType::Delta));
    if !compatible {
        return Err(DiagnosticCause::from(
            Error::FlushTimeoutIncompatibleFilters,
        ));
    }

    // Like upstream, an automatic number of threads selects the multi-threaded encoder even
    // with one processor.
    let multithreaded = match config.threads {
        Some(1) => config.force_mt,
        _ => true,
    };
    if multithreaded && config.quiet == 0 {
        eprintln!("{program}: Switching to single-threaded mode due to --flush-timeout");
    }
    Ok(())
}

/// Checks the memory usage of the raw decoder against the memory usage limit for
/// decompression, see [`check_compression_settings`].
fn check_raw_decompression_settings(config: &CliConfig) -> Result<()> {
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
        _ => Ok(()),
    }
}

/// Returns the warning upstream `xz` prints about `adjustment` made to meet `limit`.
fn memlimit_adjustment_message(adjustment: MemlimitAdjustment, limit: u64) -> String {
    let limit = round_up_to_mib(limit);
    match adjustment {
        MemlimitAdjustment::SingleThreaded => format!(
            "Switching to single-threaded mode to not exceed the memory usage limit of \
             {limit} MiB"
        ),
        MemlimitAdjustment::DictSize { filter, from, to } => {
            let lzma = if filter == FilterType::Lzma1 { 1 } else { 2 };
            format!(
                "Adjusted LZMA{lzma} dictionary size from {} MiB to {} MiB to not exceed the \
                 memory usage limit of {limit} MiB",
                from >> 20,
                to >> 20
            )
        }
    }
}

/// Emit verbose/robot output for a completed compression operation.
fn emit_compress_summary(config: &CliConfig, bytes_read: u64, bytes_written: u64) {
    if !(config.verbose || config.robot) {
        return;
    }

    let ratio = ratio(bytes_written, bytes_read);
    if config.robot {
        eprintln!("{bytes_read} {bytes_written} {ratio:.1}");
    } else {
        eprintln!("Compressed {bytes_read} bytes to {bytes_written} bytes ({ratio:.1}% ratio)");
    }
}

/// Compresses data from an input reader to an output writer.
///
/// Uses the XZ compression format with settings specified in [`CliConfig`].
/// Supports configurable compression levels (0-9), multi-threading, and
/// verbose progress reporting.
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
    finish_compression(start_compression(input, config)?, output, config)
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
/// to `output`.
///
/// # Errors
///
/// Returns the errors of [`compress_file`] that occur while compressing.
pub(crate) fn finish_compression<R: io::Read>(
    compression: PreparedCompression<R>,
    output: impl io::Write,
    config: &CliConfig,
) -> Result<()> {
    let summary = compression
        .run(output)
        .map_err(|e| diagnostic_from_core_error(e, |message| Error::Compression { message }))?;

    emit_compress_summary(config, summary.bytes_read, summary.bytes_written);

    Ok(())
}

/// Emit verbose/robot output for a completed decompression operation.
fn emit_decompress_summary(config: &CliConfig, bytes_read: u64, bytes_written: u64) {
    if !(config.verbose || config.robot) {
        return;
    }

    let ratio = ratio(bytes_written, bytes_read);
    if config.robot {
        eprintln!("{bytes_read} {bytes_written} {ratio:.1}");
    } else {
        eprintln!(
            "Decompressed {bytes_read} bytes to {bytes_written} bytes ({ratio:.1}% expansion)"
        );
    }
}

/// Apply the memory usage limits of decompression like upstream `xz` does.
///
/// `--memlimit-decompress` is the hard limit that makes decompression fail in every format,
/// and there is none if it is unset or zero. The multi-threaded `.xz` decoder uses fewer
/// threads to stay within `--memlimit-mt-decompress`, or within its default (see
/// [`default_mt_memlimit`]) if it is unset or zero, capped to the hard limit.
fn apply_memlimit(options: DecompressionOptions, config: &CliConfig) -> DecompressionOptions {
    let hard_limit = config
        .memory_limit
        .and_then(NonZeroU64::new)
        .unwrap_or(NonZeroU64::MAX);
    let mt_limit = config
        .mt_memory_limit
        .and_then(NonZeroU64::new)
        .or_else(|| NonZeroU64::new(default_mt_memlimit()))
        .map_or(hard_limit, |limit| limit.min(hard_limit));
    options
        .with_memlimit(mt_limit)
        .with_memlimit_stop(Some(hard_limit))
}

/// Apply `--threads` to decompression options (skipped for LZMA streams).
fn apply_threads_for_decompression(
    options: DecompressionOptions,
    config: &CliConfig,
) -> DecompressionOptions {
    let Some(threads) = config.threads else {
        return options;
    };

    if config.format == xz_core::config::DecodeMode::Auto {
        // Auto-detect mode cannot use liblzma's multi-threaded decoder. Ignore the
        // CLI thread request here so common `xz -d -T4 file.xz` style invocations
        // keep working instead of failing up front.
        return options;
    }
    if config.format == xz_core::config::DecodeMode::Lzma {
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

/// Build the decompression options of a raw LZMA stream (no container framing).
fn build_raw_decompression_options(config: &CliConfig) -> Result<DecompressionOptions> {
    let Some(raw_lzma1) = config.lzma1.as_deref() else {
        return Err(DiagnosticCause::from(Error::InvalidOption {
            message: "--format=raw requires --lzma1 filter options".into(),
        }));
    };

    let lzma1 = build_lzma1_options(raw_lzma1, Compression::default())?;

    // Like upstream, input after the raw stream is corrupt data unless `--single-stream` is
    // used, in which case it is ignored.
    let options = DecompressionOptions::default()
        .with_mode(config.format)
        .with_flags(build_decoder_flags(config))
        .with_raw_lzma1_options(Some(lzma1));

    Ok(apply_memlimit(options, config))
}

/// Returns the warnings about the Streams whose integrity check isn't supported counted in
/// `unsupported_checks`, one per Stream like upstream, and resets the count.
fn unsupported_check_warnings(unsupported_checks: &AtomicUsize) -> Vec<Warning> {
    let count = unsupported_checks.swap(0, Ordering::Relaxed);
    vec![Warning::UnsupportedCheck; count]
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
/// integrity check isn't supported and so isn't verified, unless `--ignore-check` or
/// `--no-warn` is used. If decompression fails, the warnings collected before the error
/// are dropped; the command-line path ([`crate::run_cli`]) reports them.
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

/// Performs [`decompress_file`], adding the warnings to `warnings`.
///
/// Like upstream, which warns about each Stream whose integrity check isn't supported as
/// soon as it reaches it, these warnings are added even if decompression fails afterwards,
/// e.g. because a later Stream is corrupt.
///
/// # Errors
///
/// Returns the errors of [`decompress_file`].
pub(crate) fn decompress_file_with_warnings(
    input: impl io::Read,
    output: impl io::Write,
    config: &CliConfig,
    warnings: &mut Vec<Warning>,
) -> Result<()> {
    start_decompression(input, config, warnings)?.finish(output, config, warnings)
}

/// Decompression of an input started by [`start_decompression`].
pub(crate) struct StartedDecompression<R> {
    decompression: PreparedDecompression<R>,
    /// Number of Streams whose integrity check isn't supported that the decoder has reported
    /// since the warnings about them were last added.
    unsupported_checks: Arc<AtomicUsize>,
}

/// Starts decompressing `input` without producing any output, like upstream `xz` detects
/// the format and decodes the headers before it opens the output file.
///
/// So input that can't be decompressed (e.g. because it isn't in the selected format, its
/// headers are corrupt, or it needs more memory than allowed) is reported as such before
/// the output file is named and created, and an existing output file is left alone even
/// with `--force`. The warnings about the Streams whose integrity check isn't supported that
/// have been reached are added to `warnings`, also if this fails.
///
/// # Errors
///
/// Returns the errors of [`decompress_file`] that occur before any output is produced.
pub(crate) fn start_decompression<R: io::Read>(
    input: R,
    config: &CliConfig,
    warnings: &mut Vec<Warning>,
) -> Result<StartedDecompression<R>> {
    let unsupported_checks = Arc::new(AtomicUsize::new(0));
    let options = build_decompression_options(config, &unsupported_checks)?;

    let result = prepare_decompress(input, &options);
    warnings.extend(unsupported_check_warnings(&unsupported_checks));
    let decompression = result
        .map_err(|e| diagnostic_from_core_error(e, |message| Error::Decompression { message }))?;

    Ok(StartedDecompression {
        decompression,
        unsupported_checks,
    })
}

impl<R: io::Read> StartedDecompression<R> {
    /// Finishes the decompression, writing the decompressed data to `output`.
    ///
    /// The warnings about the Streams whose integrity check isn't supported are added to
    /// `warnings`, also if decompression fails.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`decompress_file`] that occur while decompressing.
    pub(crate) fn finish(
        self,
        output: impl io::Write,
        config: &CliConfig,
        warnings: &mut Vec<Warning>,
    ) -> Result<()> {
        let result = self.decompression.run(output);
        warnings.extend(unsupported_check_warnings(&self.unsupported_checks));
        let outcome = result.map_err(|e| {
            diagnostic_from_core_error(e, |message| Error::Decompression { message })
        })?;

        emit_decompress_summary(config, outcome.bytes_read, outcome.bytes_written);
        Ok(())
    }
}

/// Builds the decompression options from the CLI configuration, counting the Streams whose
/// integrity check isn't supported in `unsupported_checks`.
fn build_decompression_options(
    config: &CliConfig,
    unsupported_checks: &Arc<AtomicUsize>,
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
    } else if config.report_short_input_truncated {
        UnknownInputPolicy::ErrorUnlessTruncated
    } else {
        UnknownInputPolicy::Error
    };

    let options = DecompressionOptions::default()
        .with_mode(config.format)
        .with_flags(build_decoder_flags(config))
        .with_unknown_input_policy(unknown_input_policy);
    let options = apply_threads_for_decompression(options, config);
    let unsupported_checks = Arc::clone(unsupported_checks);
    Ok(
        apply_memlimit(options, config).with_unsupported_check_handler(move |_| {
            unsupported_checks.fetch_add(1, Ordering::Relaxed);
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
