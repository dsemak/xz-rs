//! High-level file processing and CLI orchestration.

use std::io;
use std::path::{Path, PathBuf};

use crate::config::{CliConfig, OperationMode, DEFAULT_BUFFER_SIZE};
use crate::error::{DiagnosticCause, Error, ExitStatus, IoErrorNoCode, Report, Result, Warning};
use crate::format::list::{print_list_totals, ListOutputContext, ListSummary};
use crate::io::{
    copy_attributes, generate_output_filename, open_input, open_input_file, open_output,
    open_output_file, SparseFileWriter,
};
use crate::operations::{compress_file, decompress_file, list_file, list_file_with_context};

/// Returns `true` if the input path is stdin.
fn is_stdin_path(input_path: &Path) -> bool {
    input_path.as_os_str().is_empty() || input_path == Path::new("-")
}

/// Removes the input file after successful processing.
///
/// Automatically determines whether to remove the input file based on the
/// operation mode and configuration flags.
///
/// # Parameters
///
/// * `input_path` - Path to the input file to potentially remove (empty string for stdin)
/// * `config` - CLI configuration controlling file retention behavior
///
/// # Returns
///
/// Returns `Ok(())` if the file was removed or if removal was not necessary.
///
/// # Errors
///
/// Returns an error if file removal fails.
pub fn cleanup_input_file(input_path: &Path, config: &CliConfig) -> Result<()> {
    // Never delete input file in Test mode
    if config.mode == OperationMode::Test || config.mode == OperationMode::List {
        return Ok(());
    }

    let is_stdin = is_stdin_path(input_path);

    if !config.keep && !is_stdin && !config.stdout {
        std::fs::remove_file(input_path).map_err(|source| {
            DiagnosticCause::from(Error::RemoveFile {
                source: IoErrorNoCode::new(source),
            })
        })?;

        if config.verbose {
            eprintln!("Removed input file: {}", input_path.display());
        }
    }
    Ok(())
}

/// Processes a single file according to the CLI configuration.
///
/// This is the main entry point for file processing operations. It orchestrates
/// the complete workflow:
///
/// 1. Opens the input file (or stdin if path is empty)
/// 2. Generates the output filename (if needed)
/// 3. Opens the output destination (file or stdout)
/// 4. Performs the requested operation (compress/decompress/cat/test)
/// 5. Copies the owner, permissions and timestamps of the input to the output file
/// 6. Cleans up the input file if configured to do so
///
/// # Parameters
///
/// * `input_path` - Path to the input file, or empty string to read from stdin
/// * `config` - CLI configuration specifying operation mode, levels, and flags
///
/// # Operation Modes
///
/// - **Compress**: Reads uncompressed data and writes XZ-compressed output
/// - **Decompress**: Reads XZ/LZMA data and writes decompressed output
/// - **Cat**: Like decompress but always writes to stdout
/// - **Test**: Validates compressed data integrity without producing output
///
/// # Returns
///
/// Returns the non-fatal warnings (e.g. an unsupported integrity check or attributes that
/// could not be copied to the output file) if the operation completed successfully.
///
/// # Errors
///
/// Returns an error in these cases:
///
/// - Input file cannot be opened or read
/// - Output filename generation fails (e.g., decompressing file without valid extension)
/// - Output file creation fails (permissions, disk space, etc.)
/// - Output file exists and `force` flag is not set
/// - Compression/decompression operation fails
/// - Input file removal fails (when cleanup is enabled)
pub fn process_file(input_path: &Path, config: &CliConfig) -> Result<Vec<Warning>> {
    let is_stdin = is_stdin_path(input_path);

    if matches!(config.format, xz_core::config::DecodeMode::Raw)
        && matches!(
            config.mode,
            OperationMode::Compress | OperationMode::Decompress
        )
        && !is_stdin
        && !config.stdout
        && config.suffix.is_none()
    {
        return Err(DiagnosticCause::from(Error::InvalidOption {
            message: "--format=raw requires --suffix in file mode".into(),
        }));
    }

    let input_file = if is_stdin {
        None
    } else {
        Some(open_input_file(input_path, config)?)
    };

    // Determine output path
    let output_path = if is_stdin
        || config.stdout
        || config.mode == OperationMode::Cat
        || config.mode == OperationMode::Test
    {
        None
    } else {
        let default_extension = match (config.mode, config.format) {
            (OperationMode::Compress, xz_core::config::DecodeMode::Lzma) => {
                crate::config::LZMA_EXTENSION
            }
            _ => crate::config::XZ_EXTENSION,
        };
        Some(generate_output_filename(
            input_path,
            config.mode,
            config.suffix.as_deref(),
            default_extension,
        )?)
    };

    // Open output. When writing to a file, keep a handle to it together with the metadata
    // the input had before it was read, so that the attributes can be copied once the
    // output is complete.
    let mut attributes_target = None;
    let output: Box<dyn io::Write> = match (config.mode, output_path.as_deref(), &input_file) {
        (OperationMode::Compress | OperationMode::Decompress, Some(path), Some(input_file)) => {
            let input_metadata = input_file.metadata().map_err(|source| {
                DiagnosticCause::from(Error::OpenInput {
                    source: IoErrorNoCode::new(source),
                })
            })?;
            let file = open_output_file(path, config)?;
            let handle = file.try_clone().map_err(|source| {
                // Don't leave the empty output behind; it has just been created by us.
                let _ = std::fs::remove_file(path);
                DiagnosticCause::from(Error::CreateOutput {
                    path: path.to_path_buf(),
                    source: IoErrorNoCode::new(source),
                })
            })?;
            attributes_target = Some((input_metadata, handle, path));

            if config.mode == OperationMode::Decompress && config.sparse {
                // When decompressing to a file, attempt to create sparse output by seeking over
                // long zero runs
                Box::new(SparseFileWriter::new(file))
            } else {
                Box::new(io::BufWriter::with_capacity(DEFAULT_BUFFER_SIZE, file))
            }
        }
        // Only the output of compress and decompress goes to a file; everything else is
        // written to stdout.
        _ => open_output(None, config)?,
    };

    let input: Box<dyn io::Read> = match input_file {
        Some(file) => Box::new(io::BufReader::with_capacity(DEFAULT_BUFFER_SIZE, file)),
        None => open_input(input_path)?,
    };

    let mut warnings = Vec::new();

    // Process based on mode. The output writer is consumed and dropped by the operation, so
    // all data has been written before the attributes are copied.
    match config.mode {
        OperationMode::Compress => {
            compress_file(input, output, config)?;
        }
        OperationMode::Decompress | OperationMode::Cat => {
            match decompress_file(input, output, config, is_stdin) {
                Ok(()) => (),
                Err(DiagnosticCause::Warning(w @ Warning::UnsupportedCheck { .. })) => {
                    warnings.push(w);
                }
                Err(other) => return Err(other),
            }
        }
        OperationMode::Test => {
            // In test mode, decompress but discard output
            decompress_file(input, io::sink(), config, is_stdin)?;

            if config.verbose || config.robot {
                if config.robot {
                    let display = input_path.display();
                    eprintln!("OK {display}");
                } else {
                    let display = input_path.display();
                    eprintln!("Test successful: {display}");
                }
            }
        }
        OperationMode::List => {
            list_file(input_path, config)?;
        }
    }

    // Like upstream, copy the attributes after the output is complete but before the input
    // is removed. Failures are only warnings.
    if let Some((input_metadata, output_file, path)) = attributes_target {
        warnings.extend(copy_attributes(&input_metadata, &output_file, path));
    }

    // Remove input file if allowed
    cleanup_input_file(input_path, config)?;

    Ok(warnings)
}

/// Parses a memory limit string with an optional size suffix.
///
/// Accepts numeric values with optional suffixes: `K`/`KiB`, `M`/`MiB`, or `G`/`GiB`.
/// All suffixes are case-insensitive. Values without a suffix are interpreted as bytes.
///
/// # Parameters
///
/// * `s` - The memory limit string to parse (e.g., "1024", "1K", "1MiB", "2G")
///
/// # Returns
///
/// The memory limit in bytes as a [`u64`].
///
/// # Errors
///
/// Returns an error in the following cases:
///
/// - The input string is empty
/// - The numeric part cannot be parsed as a valid [`u64`]
/// - The suffix is not one of K, KiB, M, MiB, G, GiB, or a digit
/// - The result would overflow [`u64`] after applying the multiplier
pub fn parse_memory_limit(s: &str) -> Result<u64> {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    let s = s.trim();
    if s.is_empty() {
        return Err(DiagnosticCause::from(Error::InvalidMemoryLimit(
            "Empty memory limit".to_string(),
        )));
    }

    let normalized = s.to_ascii_uppercase();
    let (number_part, multiplier) = if let Some(number_part) = normalized.strip_suffix("KIB") {
        (number_part, KB)
    } else if let Some(number_part) = normalized.strip_suffix("MIB") {
        (number_part, MB)
    } else if let Some(number_part) = normalized.strip_suffix("GIB") {
        (number_part, GB)
    } else if let Some(number_part) = normalized.strip_suffix('K') {
        (number_part, KB)
    } else if let Some(number_part) = normalized.strip_suffix('M') {
        (number_part, MB)
    } else if let Some(number_part) = normalized.strip_suffix('G') {
        (number_part, GB)
    } else if normalized
        .chars()
        .last()
        .is_some_and(|ch| ch.is_ascii_digit())
    {
        (normalized.as_str(), 1)
    } else {
        let invalid_suffix = normalized.chars().last().unwrap_or('?');
        return Err(DiagnosticCause::from(Error::InvalidMemoryLimit(format!(
            "Invalid memory limit suffix: {invalid_suffix}"
        ))));
    };

    let number: u64 = number_part.parse().map_err(|_| {
        DiagnosticCause::from(Error::InvalidMemoryLimit(format!(
            "Invalid number: {number_part}"
        )))
    })?;

    number.checked_mul(multiplier).ok_or_else(|| {
        DiagnosticCause::from(Error::InvalidMemoryLimit(
            "Memory limit too large (overflow)".to_string(),
        ))
    })
}

/// Processes multiple files in list mode, accumulating totals and handling multi-file output.
///
/// # Parameters
///
/// * `files` - Slice of input file paths to list
/// * `config` - CLI configuration
/// * `program` - Program name for error messages
///
/// # Returns
///
/// Returns `Ok(())` on success, or an error if any file operation fails.
/// Gracefully handles `BrokenPipe` errors by returning `Ok(())`.
fn process_list_files(files: &[PathBuf], config: &CliConfig, program: &str) -> Report {
    let mut report = Report::default();
    let total = files.len();
    let mut header_printed = false;
    let mut totals = ListSummary::default();

    for (idx, file) in files.iter().enumerate() {
        let ctx = ListOutputContext {
            file_index: idx + 1,
            file_count: total,
            print_header: !config.robot && !config.verbose && !header_printed,
        };
        header_printed |= ctx.print_header;

        match list_file_with_context(file, config, ctx) {
            Ok(summary) => {
                totals.stream_count += summary.stream_count;
                totals.block_count += summary.block_count;
                totals.compressed += summary.compressed;
                totals.uncompressed += summary.uncompressed;
                totals.checks_mask |= summary.checks_mask;
            }
            Err(err) => {
                // Handle broken pipe gracefully (e.g., when piping to `head`).
                if is_broken_pipe(&err) {
                    return report;
                }
                report.record(err, program, Some(file));
            }
        }
    }

    // Print summary line for multiple files (non-verbose, non-robot mode)
    if total > 1 && !config.robot && !config.verbose {
        if let Err(err) = print_list_totals(totals, total) {
            if is_broken_pipe(&err) {
                return report;
            }
            report.record(err, program, None);
        }
    }

    report
}

/// Processes multiple files sequentially in non-list modes.
///
/// # Parameters
///
/// * `files` - Slice of input file paths to process
/// * `config` - CLI configuration
/// * `program` - Program name for error messages
///
/// # Returns
///
/// Returns `Ok(())` if all files were processed successfully.
fn process_files(files: &[PathBuf], config: &CliConfig, program: &str) -> Report {
    let mut report = Report::default();
    for file in files {
        match process_file(file, config) {
            Ok(warnings) => {
                for warning in warnings {
                    report.record(DiagnosticCause::from(warning), program, Some(file));
                }
            }
            Err(err) => {
                if is_broken_pipe(&err) {
                    return report;
                }
                report.record(err, program, Some(file));
            }
        }
    }
    report
}

/// Runs a CLI command over multiple input files with error context.
///
/// This is a convenience wrapper around [`process_file`] that processes multiple
/// files sequentially and provides enhanced error messages with program name and
/// file context.
///
/// # Parameters
///
/// * `files` - Slice of input file paths to process. Empty slice reads from stdin.
/// * `config` - CLI configuration specifying operation mode and options.
/// * `program` - Program name to include in error messages (e.g., "xz", "unxz").
///
/// # Returns
///
/// Returns a [`Report`] containing the aggregated exit status and all diagnostics.
///
/// # Errors
///
/// This function does not fail fast. It continues processing remaining files
/// after per-file errors and aggregates the exit code like upstream `xz`.
pub fn run_cli(files: &[PathBuf], config: &CliConfig, program: &str) -> Report {
    let mut report = Report::default();

    if config.mode == OperationMode::List && files.is_empty() {
        report.record(
            DiagnosticCause::from(Error::ListModeStdinUnsupported),
            program,
            None,
        );
        report.status = ExitStatus::Error;
        return report;
    }

    if files.is_empty() {
        match process_file(Path::new(""), config) {
            Ok(warnings) => {
                for warning in warnings {
                    report.record(DiagnosticCause::from(warning), program, None);
                }
            }
            Err(err) => {
                if !is_broken_pipe(&err) {
                    report.record(err, program, None);
                }
            }
        }
    } else if config.mode == OperationMode::List {
        report = process_list_files(files, config, program);
    } else {
        report = process_files(files, config, program);
    }

    report
}

/// Returns `true` if the diagnostic cause is a `BrokenPipe` write error.
fn is_broken_pipe(err: &DiagnosticCause) -> bool {
    match err.as_error() {
        Some(crate::error::Error::WriteOutput { source }) => {
            source.kind() == io::ErrorKind::BrokenPipe
        }
        _ => false,
    }
}
