//! High-level file processing and CLI orchestration.

use std::fs::Metadata;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use xz_core::config::StreamSummary;
use xz_core::pipeline::{FailedCoder, PreparedCompression, ProgressSink};

use crate::config::{CliConfig, OperationMode};
use crate::error::{
    DiagnosticCause, Error, ExitStatus, FileFailure, IoErrorNoCode, Report, Result, Warning,
    WarningSink,
};
use crate::format::list::{list_output, Lister};
use crate::format::progress::{FileProgress, ProgressIndicator, ProgressUpdate};
use crate::io::{
    generate_output_filename, input_reader, open_output, open_source_file, open_sparse_stdout,
    stderr_failed, FileIdentity, NonblockingMode, OutputFile,
};
use crate::operations::{
    check_list_format, finish_compression, list_file, list_file_with, start_compression,
    start_decompression, StartedDecompression,
};
use crate::signals::{self, AbortOnSignal, BlockedSignals};
use crate::terminal::check_stdin_processing;

/// Returns `true` if the input path is stdin.
fn is_stdin_path(input_path: &Path) -> bool {
    input_path == Path::new("-")
}

/// An input to process.
#[derive(Debug, Clone, Copy)]
struct Input<'a> {
    /// Name of the input: the path of the file, or for stdin `-` if it is named on the command
    /// line and an empty path if it is processed because no input files are named
    path: &'a Path,
    /// Whether the input is stdin
    is_stdin: bool,
}

impl<'a> Input<'a> {
    /// Returns stdin, processed when no input files are named.
    fn stdin() -> Self {
        Self {
            path: Path::new(""),
            is_stdin: true,
        }
    }

    /// Returns the input named on the command line, where `-` stands for stdin. Like
    /// upstream, an empty file name is not stdin, but is skipped with an error when it is
    /// processed (see [`open_source_file`]).
    fn operand(path: &'a Path) -> Self {
        Self {
            path,
            is_stdin: is_stdin_path(path),
        }
    }

    /// Returns the input named in a list given with `--files` or `--files0`. Like upstream,
    /// the name is taken literally, so `-` is a file name like any other.
    fn listed(path: &'a Path) -> Self {
        Self {
            path,
            is_stdin: false,
        }
    }

    /// Returns the file to attribute diagnostics to, or `None` for stdin.
    fn file(self) -> Option<&'a Path> {
        (!self.is_stdin).then_some(self.path)
    }
}

/// Input file names read from a list given with `--files` or `--files0`.
#[derive(Debug)]
pub struct ListedFiles {
    /// The names in the list, in order. Unlike on the command line, `-` is a file name like
    /// any other.
    pub names: Vec<PathBuf>,
    /// The path of the list, or `None` if it is read from stdin, which then cannot be
    /// processed as an input.
    pub path: Option<PathBuf>,
    /// The error that ended the list before its end, if any, which is reported about the
    /// list. Like upstream, which reads one name at a time, it is reported after the names
    /// before it have been processed, unless processing ended early.
    pub error: Option<Error>,
}

/// Processes a single file according to the CLI configuration.
///
/// This is the main entry point for file processing operations. It orchestrates
/// the complete workflow:
///
/// 1. Opens the input file (or stdin if the path is `-`)
/// 2. Starts the requested operation (compress/decompress/cat/test): like upstream, this
///    creates the encoder, or detects the format of the input and decodes its headers
/// 3. Generates the output filename (if needed)
/// 4. Opens the output destination (file or stdout)
/// 5. Completes the operation
/// 6. Copies the owner, permissions and timestamps of the input to the output file and,
///    unless `--keep` or `--no-sync` is used, synchronizes it to permanent storage
/// 7. Removes the input file unless `--keep` is used or the output is written to stdout
///
/// # Parameters
///
/// * `input_path` - Path to the input file, or `-` to read from stdin. Like upstream `xz`,
///   an empty path is refused.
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
/// - Standard input is processed but compressed data would be read from or written to a
///   terminal
/// - Input file name is empty, or the file cannot be opened or read
/// - Output filename generation fails (e.g., decompressing file without valid extension)
/// - Output file creation fails (permissions, disk space, etc.)
/// - Output file exists and `force` flag is not set
/// - Compression/decompression operation fails
/// - Writing, synchronizing or closing the output file fails
///
/// Like upstream, failing to remove the input, or not removing it because its name no longer
/// refers to the file that was processed, is only a warning.
///
/// If an output file was created, it is removed when processing fails. Warnings that were
/// produced before the error, or about removing the output file, are not returned then;
/// [`run_cli`] reports them too.
pub fn process_file(input_path: &Path, config: &CliConfig) -> Result<Vec<Warning>> {
    let input = Input::operand(input_path);
    // Like upstream, this is checked before anything else when processing standard input.
    if input.is_stdin {
        check_stdin_processing(config)?;
    }

    let mut warnings = CollectedWarnings {
        warnings: Vec::new(),
        progress: FileProgress::disabled(),
    };
    match process_file_with_warnings(input, config, None, &mut warnings) {
        Ok(()) => Ok(warnings.warnings),
        Err(failure) => Err(failure.error),
    }
}

/// Receives what upstream `xz` reports about a file while it processes it, in that order and
/// as soon as it is produced: the warnings, and the statistics of the progress indicator of
/// the file.
trait FileReport: WarningSink {
    /// Returns the progress indicator of the file.
    fn progress(&mut self) -> &mut FileProgress;

    /// Receives the final statistics of the progress indicator once the data has been
    /// processed successfully, which follow the warnings produced while processing it and
    /// precede those about completing the output file.
    fn statistics(&mut self, message: String);

    /// Receives the progress shown while the data is processed (see
    /// [`FileProgress::update`]).
    fn progress_update(&mut self, update: ProgressUpdate);
}

/// The warnings of [`process_file`], which doesn't show the progress indicator.
struct CollectedWarnings {
    /// The warnings, in the order in which they are produced.
    warnings: Vec<Warning>,
    /// The progress indicator of the file, which is disabled.
    progress: FileProgress,
}

impl WarningSink for CollectedWarnings {
    fn warn(&mut self, warning: Warning) {
        self.warnings.push(warning);
    }
}

impl FileReport for CollectedWarnings {
    fn progress(&mut self) -> &mut FileProgress {
        &mut self.progress
    }

    fn statistics(&mut self, _message: String) {}

    fn progress_update(&mut self, _update: ProgressUpdate) {}
}

/// Records what is reported about a file in a [`Report`] as soon as it is produced.
struct FileRecorder<'a> {
    /// Report receiving the diagnostics and the messages of the progress indicator.
    report: &'a mut Report,
    /// Program name for the diagnostics.
    program: &'a str,
    /// Path of the file for the diagnostics, or `None` for stdin.
    file: Option<&'a Path>,
    /// The progress indicator of the file.
    progress: FileProgress,
}

impl WarningSink for FileRecorder<'_> {
    fn warn(&mut self, warning: Warning) {
        self.report
            .record(DiagnosticCause::from(warning), self.program, self.file);
    }

    fn warn_while_processing(&mut self, warning: Warning, position: StreamSummary) {
        if let Some(statistics) = self.progress.interim_statistics(position) {
            self.report.record_progress(statistics);
        }
        self.warn(warning);
    }
}

impl FileReport for FileRecorder<'_> {
    fn progress(&mut self) -> &mut FileProgress {
        &mut self.progress
    }

    fn statistics(&mut self, message: String) {
        self.report.record_progress(message);
    }

    fn progress_update(&mut self, update: ProgressUpdate) {
        if let Some(header) = update.header {
            self.report.record_progress(header);
        }
        if update.unterminated {
            self.report.show_progress_update(&update.line);
        } else {
            self.report.record_progress(update.line);
        }
    }
}

/// The report of a file whose data is processed, which keeps track of its position and
/// shows its progress while it is processed.
struct TrackedFile<'a, R> {
    /// Report receiving the warnings and the progress.
    report: &'a mut R,
    /// The input processed and the output produced so far.
    position: StreamSummary,
}

impl<R: FileReport> WarningSink for TrackedFile<'_, R> {
    fn warn(&mut self, warning: Warning) {
        self.report.warn(warning);
    }

    fn warn_while_processing(&mut self, warning: Warning, position: StreamSummary) {
        self.report.warn_while_processing(warning, position);
    }
}

impl<R: FileReport> ProgressSink for TrackedFile<'_, R> {
    fn record(&mut self, position: StreamSummary) {
        self.position = position;
    }

    /// Like upstream `message_progress_update()`, the progress is shown after a step of the
    /// coder when it is due (see [`FileProgress::update`]).
    fn step(&mut self) {
        if let Some(update) = self.report.progress().update(self.position) {
            self.report.progress_update(update);
        }
    }

    fn failed(&mut self, coder: Box<dyn FailedCoder>) {
        self.report.progress().record_failed_coder(coder);
    }
}

/// Performs [`process_file`] after standard input has been checked by
/// [`check_stdin_processing`], passing the warnings and the final statistics of the progress
/// indicator to `report` as they are produced. The progress indicator of `report` keeps
/// where processing that has failed has stopped (see [`FileProgress::failure_statistics`]).
/// What is written to standard output goes to `stdout` instead if it is given (see
/// [`run_cli_with_stdout`]).
///
/// # Errors
///
/// Returns the error that made processing fail, together with warnings that upstream xz
/// reports after the error.
fn process_file_with_warnings(
    input: Input<'_>,
    config: &CliConfig,
    stdout: Option<&mut (dyn io::Write + '_)>,
    report: &mut impl FileReport,
) -> std::result::Result<(), FileFailure> {
    let Input {
        path: input_path,
        is_stdin,
    } = input;

    // `xz` refuses this configuration before processing any file, like upstream does. This
    // only keeps library callers that don't from deriving the output name of raw data, and
    // then reports the error for each file named.
    if !is_stdin && config.raw_format_requires_suffix() {
        return Err(FileFailure::from(DiagnosticCause::from(
            Error::RawFormatRequiresSuffix,
        )));
    }

    let input_file = if is_stdin {
        None
    } else {
        Some(open_source_file(input_path, config)?)
    };

    // Only the output of compressing or decompressing a file goes to a file; everything else
    // is written to stdout.
    let output_to_file = !is_stdin
        && !config.stdout
        && matches!(
            config.mode,
            OperationMode::Compress | OperationMode::Decompress
        );

    // Keep the metadata the input had before it was read: its size for the progress
    // indicator, which is unknown for stdin, and when writing to a file, the attributes to
    // copy once the output is complete.
    let input_metadata = match &input_file {
        Some(input_file) => Some(input_file.metadata().map_err(|source| {
            DiagnosticCause::from(Error::OpenInput {
                source: IoErrorNoCode::new(source),
            })
        })?),
        None => None,
    };
    let in_size = input_metadata.as_ref().map_or(0, Metadata::len);

    // Like upstream, standard input is read in non-blocking mode until the file has been
    // processed.
    let _stdin_mode = is_stdin.then(NonblockingMode::stdin);
    let input = input_reader(input_file, config)?;

    // Like upstream, the operation is started before the output file is named and created,
    // so that input that can't be processed is reported as such, and an existing output file
    // is left alone even with `--force`.
    let operation = start_operation(input, config, report)?;

    // Name and create the output file.
    let mut output_file = match input_metadata.filter(|_| output_to_file) {
        Some(input_metadata) => {
            let path = generate_output_filename(
                input_path,
                config.mode,
                config.suffix.as_deref(),
                config.format,
            )?;
            // When decompressing to a file, create sparse output like upstream by turning
            // blocks of zeros into holes, except on Windows, where upstream doesn't.
            let sparse =
                cfg!(not(windows)) && config.mode == OperationMode::Decompress && config.sparse;
            // Like upstream, the output is synchronized only if the input is going to be
            // removed.
            let synchronous = config.synchronous && !config.keep;
            let file = OutputFile::create(&path, config, sparse, synchronous)?;
            Some((file, input_metadata))
        }
        None => None,
    };
    let mut file_output;
    let mut stdout_output;
    let mut stdout_mode;
    let mut sparse_stdout = None;
    let output: &mut dyn io::Write = match (output_file.as_mut(), stdout) {
        (Some((file, _)), _) => {
            file_output = AbortOnSignal::new(file);
            &mut file_output
        }
        // The caller decides how standard output is written, which then isn't sparse.
        (None, Some(writer)) => writer,
        (None, None) => {
            // Like upstream, standard output is written in non-blocking mode until the file
            // has been processed when (de)compressed data is written to it. With `--test`, it
            // isn't written at all, and like upstream, `--list` writes it in blocking mode.
            stdout_mode = matches!(
                config.mode,
                OperationMode::Compress | OperationMode::Decompress | OperationMode::Cat
            )
            .then(NonblockingMode::stdout);
            // Like upstream, decompressed data is written sparsely to standard output too if
            // it is a regular file.
            if config.mode == OperationMode::Decompress && config.sparse {
                sparse_stdout = stdout_mode.as_mut().and_then(open_sparse_stdout);
            }
            match sparse_stdout.as_mut() {
                Some(writer) => writer,
                None => {
                    stdout_output = open_output(None, config)?;
                    &mut stdout_output
                }
            }
        }
    };

    report.progress().start(in_size);
    let result = run_operation(operation, output, input_path, is_stdin, config, report);
    if result.is_err() {
        if let Some(writer) = &mut sparse_stdout {
            // The operation has failed, which is reported instead of a failure to write the
            // rest of the data it has produced. Upstream writes out its last incomplete block
            // only when decoding fails, but this differs from it only in where the zeros at
            // the end of the output are placed, since the writer doesn't hold back other data.
            // After a failure to write, no zeros are pending, and after a signal, writing is
            // refused, so this does nothing then.
            let _ = writer.write_incomplete_block();
        }
    }

    // Like upstream, completing the output and removing the input is not interrupted by
    // signals. A signal caught meanwhile is handled after this file.
    let _blocked = BlockedSignals::new();
    complete_file(result, output_file, input_path, config, report)
}

/// Completes processing a file after the operation has finished with `result`.
///
/// Like upstream, the output file (if any) is completed (the attributes are copied and it is
/// synchronized and closed) before the input is removed, and the input is kept if this
/// fails. If the operation failed, the incomplete output is removed instead, unless it failed
/// with a fatal error, after which upstream leaves it in place (see [`Error::is_fatal`]). The
/// input is removed only if the output was written to a file, and only if its name still
/// refers to the file that was opened.
///
/// # Parameters
///
/// * `result` - Result of the operation
/// * `output_file` - The output file and the metadata of the input, taken when it was
///   opened, unless the output is written to stdout
/// * `input_path` - Path to the input file, or empty string for stdin
/// * `config` - CLI configuration
/// * `warnings` - Receives warnings about attributes that could not be copied and about
///   removing the input as they are produced
///
/// # Errors
///
/// Returns an error if the operation failed or if the output file cannot be completed.
fn complete_file(
    result: Result<()>,
    output_file: Option<(OutputFile, Metadata)>,
    input_path: &Path,
    config: &CliConfig,
    warnings: &mut dyn WarningSink,
) -> std::result::Result<(), FileFailure> {
    let Some((file, input_metadata)) = output_file else {
        return result.map_err(FileFailure::from);
    };
    match result {
        Ok(()) => file.finish(&input_metadata, warnings)?,
        Err(error) if error.as_error().is_some_and(Error::is_fatal) => {
            file.abandon();
            return Err(FileFailure::from(error));
        }
        Err(error) => return Err(file.abort(error)),
    }

    if !config.keep {
        for warning in FileIdentity::of_metadata(&input_metadata).remove(input_path, config.force) {
            warnings.warn(warning);
        }
    }

    Ok(())
}

/// The operation of `config.mode` on an input, started before its output is opened.
///
/// The started operations are boxed, as their buffers and coder state are large.
enum Operation {
    Compress(Box<PreparedCompression<Box<dyn io::Read>>>),
    /// Decompression for `--decompress`, `--stdout` and `--test`.
    Decompress(Box<StartedDecompression<Box<dyn io::Read>>>),
    List,
}

/// Starts the operation of `config.mode` on `input` for [`process_file`] without writing
/// any output, passing warnings to `warnings`.
///
/// # Errors
///
/// Returns an error if the operation cannot be started.
fn start_operation(
    input: Box<dyn io::Read>,
    config: &CliConfig,
    warnings: &mut dyn WarningSink,
) -> Result<Operation> {
    Ok(match config.mode {
        OperationMode::Compress => Operation::Compress(Box::new(start_compression(input, config)?)),
        OperationMode::Decompress | OperationMode::Cat | OperationMode::Test => {
            Operation::Decompress(Box::new(start_decompression(input, config, warnings)?))
        }
        OperationMode::List => Operation::List,
    })
}

/// Performs the `operation` started by [`start_operation`] for [`process_file`], passing
/// warnings and the final statistics of the progress indicator to `report`, or recording
/// where the operation has stopped in its progress indicator if it fails. The progress
/// indicator has been started (see [`FileProgress::start`]).
///
/// # Errors
///
/// Returns an error if the operation fails.
fn run_operation(
    operation: Operation,
    output: &mut dyn io::Write,
    input_path: &Path,
    is_stdin: bool,
    config: &CliConfig,
    report: &mut impl FileReport,
) -> Result<()> {
    let mut tracked = TrackedFile {
        report: &mut *report,
        position: StreamSummary::default(),
    };
    let result = match operation {
        Operation::Compress(compression) => finish_compression(*compression, output, &mut tracked),
        // In test mode, decompress but discard output
        Operation::Decompress(decompression) if config.mode == OperationMode::Test => {
            decompression.finish(io::sink(), &mut tracked)
        }
        Operation::Decompress(decompression) => decompression.finish(output, &mut tracked),
        Operation::List if is_stdin => {
            return Err(DiagnosticCause::from(Error::ListModeStdinUnsupported));
        }
        Operation::List => return list_file(input_path, config),
    };
    let position = tracked.position;
    if let Some(statistics) = report.progress().finish(position, result.is_ok()) {
        report.statistics(statistics);
    }
    result
}

/// Processes multiple files in list mode, accumulating totals and handling multi-file output.
///
/// # Parameters
///
/// * `inputs` - Inputs to list, where stdin is refused (see [`refuse_stdin`])
/// * `files_total` - Number of files to list, or `None` if some are named in a list given
///   with `--files` or `--files0`, in which case upstream doesn't count them in advance
/// * `names_from_stdin` - Whether the names of input files are read from stdin
/// * `list_error` - The error that ended the list of input file names early, if any, with
///   the path of the list or `None` for stdin, which is reported after the inputs are listed
/// * `config` - CLI configuration
/// * `program` - Program name for error messages
/// * `report` - Empty report receiving the diagnostics
///
/// # Returns
///
/// Returns the [`Report`] of listing the files. Like upstream `xz`, which writes the list
/// with stdio and checks for a write error only at exit (see `tuklib_exit()`), the remaining
/// files are still listed if writing to standard output fails, e.g. with a broken pipe if
/// `SIGPIPE` is ignored. The first such failure is reported once at the end, and only if no
/// other error has been reported.
fn process_list_files(
    inputs: &[Input<'_>],
    files_total: Option<usize>,
    names_from_stdin: bool,
    list_error: Option<(Error, Option<&Path>)>,
    config: &CliConfig,
    program: &str,
    mut report: Report,
) -> Report {
    if let Err(err) = check_list_format(config) {
        report.record(err, program, None);
        return report;
    }

    let mut lister = Lister::new(list_output(), config, files_total);
    let mut stdout_error = None;
    let mut record = |err: DiagnosticCause, file: Option<&Path>| {
        if is_stdout_write_error(&err) {
            stdout_error.get_or_insert(err);
        } else {
            report.record(err, program, file);
        }
    };

    let mut aborted = false;
    for input in inputs {
        if let Err(err) = lister.start_file(input.file()) {
            record(err, input.file());
        }

        let result = if input.is_stdin {
            let error = if names_from_stdin {
                Error::StdinUsedForFileList
            } else {
                Error::ListModeStdinUnsupported
            };
            Err(refuse_stdin(config, error))
        } else {
            list_file_with(input.path, config, &mut lister)
        };
        if let Err(err) = result {
            // Like upstream, totals too large to be shown are a fatal error that ends the
            // listing at once.
            aborted = matches!(err, DiagnosticCause::Error(Error::ListTotalsTooLarge));
            record(err, input.file());
            if aborted {
                break;
            }
        }
    }

    let end = if aborted {
        lister.abort()
    } else {
        if let Some((err, list_path)) = list_error {
            record(DiagnosticCause::Error(err), list_path);
        }
        lister.finish()
    };
    if let Err(err) = end {
        record(err, None);
    }

    if let Some(err) = stdout_error {
        if report.status != ExitStatus::Error {
            report.record(err, program, None);
        }
    }

    report
}

/// Processes multiple files sequentially in non-list modes.
///
/// Like upstream, no further files are processed once a signal has been caught.
///
/// # Parameters
///
/// * `inputs` - Inputs to process
/// * `files_total` - Number of files to process, or `None` if some are named in a list given
///   with `--files` or `--files0`, which the progress indicator of `--verbose` shows
/// * `names_from_stdin` - Whether the names of input files are read from stdin, which is then
///   refused as an input (see [`refuse_stdin`])
/// * `list_error` - The error that ended the list of input file names early, if any, with
///   the path of the list or `None` for stdin, which is reported after the inputs are
///   processed unless processing ends early
/// * `config` - CLI configuration
/// * `program` - Program name for error messages
/// * `stdout` - Writer of what is written to standard output, or `None` to write it there
/// * `report` - Empty report receiving the diagnostics
///
/// # Returns
///
/// Returns the [`Report`] of processing the files.
// The parameters are those of `process_list_files()` and the writer of standard output.
#[allow(clippy::too_many_arguments)]
fn process_files(
    inputs: &[Input<'_>],
    files_total: Option<usize>,
    names_from_stdin: bool,
    list_error: Option<(Error, Option<&Path>)>,
    config: &CliConfig,
    program: &str,
    mut stdout: Option<&mut (dyn io::Write + '_)>,
    mut report: Report,
) -> Report {
    let mut indicator = ProgressIndicator::new(config, files_total);
    for &input in inputs {
        if signals::user_abort() {
            return report;
        }
        if input.is_stdin && names_from_stdin {
            let cause = refuse_stdin(config, Error::StdinUsedForFileList);
            report.record(cause, program, None);
            continue;
        }
        let stdout = stdout.as_deref_mut();
        let flow = process_and_record(input, config, program, stdout, &mut indicator, &mut report);
        if flow.is_break() {
            return report;
        }
    }
    if let Some((err, list_path)) = list_error {
        report.record(DiagnosticCause::Error(err), program, list_path);
    }
    report
}

/// Returns the error with which stdin is refused as an input.
///
/// Like upstream, reading compressed data from a terminal or writing it to one is refused
/// before `error` is reported.
fn refuse_stdin(config: &CliConfig, error: Error) -> DiagnosticCause {
    check_stdin_processing(config)
        .err()
        .unwrap_or_else(|| DiagnosticCause::from(error))
}

/// Processes one file with [`process_file`] and records its diagnostics and the messages of
/// the progress indicator about it in `report` in the order upstream `xz` reports them.
///
/// # Parameters
///
/// * `input` - Input to process
/// * `config` - CLI configuration
/// * `program` - Program name for error messages
/// * `stdout` - Writer of what is written to standard output, or `None` to write it there
/// * `indicator` - Progress indicator of `--verbose`
/// * `report` - Report receiving the diagnostics
///
/// # Returns
///
/// [`ControlFlow::Break`] if a signal aborted the operation, if it failed with a fatal error
/// (see [`Error::is_fatal`]) or if writing to stdout failed with a broken pipe that ends
/// processing (see [`broken_pipe_ends_processing`]), in which case no further files must be
/// processed. The error is not recorded if it is the failure to read or write caused by the
/// signal, or a broken pipe that upstream doesn't report. Like upstream, warnings about
/// removing the output file are still recorded after a signal, while no statistics of the
/// progress indicator follow a fatal error.
fn process_and_record(
    input: Input<'_>,
    config: &CliConfig,
    program: &str,
    stdout: Option<&mut (dyn io::Write + '_)>,
    indicator: &mut ProgressIndicator,
    report: &mut Report,
) -> ControlFlow<()> {
    let file = input.file();
    // Like upstream, this is checked before anything else when processing standard input,
    // and a refused input isn't counted by the progress indicator.
    if input.is_stdin {
        if let Err(err) = check_stdin_processing(config) {
            report.record(err, program, file);
            return ControlFlow::Continue(());
        }
    }

    let (progress, header) = indicator.start_file(input.path, input.is_stdin);
    if let Some(header) = header {
        report.record_progress(header);
    }
    let mut recorder = FileRecorder {
        report: &mut *report,
        program,
        file,
        progress,
    };
    let result = process_file_with_warnings(input, config, stdout, &mut recorder);
    let mut progress = recorder.progress;
    indicator.end_file(&progress);

    // Like upstream, the statistics of processing that has failed come before each line of
    // the error and after it.
    if let Err(FileFailure { error, warnings }) = result {
        let broken_pipe = is_broken_pipe(&error);
        if broken_pipe && !broken_pipe_is_reported() {
            // Like upstream on Windows, where there is no `SIGPIPE`, the exit status still
            // indicates an error.
            if cfg!(not(unix)) {
                report.status = ExitStatus::Error;
            }
        } else if !signals::io_aborted() {
            // Like upstream, failing because a signal aborted reading or writing is not
            // reported, but another error that occurred meanwhile is.
            let fatal = error.as_error().is_some_and(Error::is_fatal);
            report.record_with_progress(error, program, file, || progress.failure_statistics());
            if fatal {
                return ControlFlow::Break(());
            }
        }
        if let Some(statistics) = progress.failure_statistics() {
            report.record_progress(statistics);
        }
        for warning in warnings {
            report.record(DiagnosticCause::from(warning), program, file);
        }
        if signals::user_abort() || (broken_pipe && broken_pipe_ends_processing()) {
            return ControlFlow::Break(());
        }
    }

    ControlFlow::Continue(())
}

/// Runs a CLI command over multiple input files with error context.
///
/// This is a convenience wrapper around [`process_file`] that processes multiple
/// files sequentially and provides enhanced error messages with program name and
/// file context.
///
/// # Parameters
///
/// * `files` - Slice of input file paths to process, where `-` stands for stdin. Empty slice
///   reads from stdin.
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
    run_cli_with_listed_files(files, None, config, program)
}

/// Runs a CLI command like [`run_cli`] over the input files named on the command line and
/// then over those named in `listed`, if any.
///
/// Like upstream `xz`, stdin is processed for each `-` named on the command line, or if no
/// input files are named on the command line and no list is given. It is refused as an input
/// if the list is read from it.
pub fn run_cli_with_listed_files(
    files: &[PathBuf],
    listed: Option<ListedFiles>,
    config: &CliConfig,
    program: &str,
) -> Report {
    run_cli_into(files, listed, config, program, None, Report::default())
}

/// Runs a CLI command like [`run_cli`], but writes what would be written to standard output
/// to `stdout` instead, like `xzdec` writes its output through a buffer (see
/// [`crate::BufferedStdout`]).
///
/// Standard output is then neither put into non-blocking mode nor written sparsely, which is
/// left to `stdout`. A failure to write to `stdout` is reported like a failure to write to
/// standard output. The output of `--list` is still written to standard output.
pub fn run_cli_with_stdout(
    files: &[PathBuf],
    config: &CliConfig,
    program: &str,
    stdout: &mut dyn io::Write,
) -> Report {
    run_cli_into(
        files,
        None,
        config,
        program,
        Some(stdout),
        Report::default(),
    )
}

/// Runs a CLI command like [`run_cli_with_listed_files`], printing each diagnostic and each
/// message of the progress indicator to stderr as soon as it is produced, like upstream `xz`
/// (see [`Report::printing_to_stderr`]).
pub(crate) fn run_cli_printing(
    files: &[PathBuf],
    listed: Option<ListedFiles>,
    config: &CliConfig,
    program: &str,
) -> Report {
    let report = Report::printing_to_stderr(config.quiet);
    run_cli_into(files, listed, config, program, None, report)
}

/// Performs [`run_cli_with_listed_files`], recording the diagnostics in `report` and writing
/// what is written to standard output to `stdout` if it is given (see
/// [`run_cli_with_stdout`]).
fn run_cli_into(
    files: &[PathBuf],
    listed: Option<ListedFiles>,
    config: &CliConfig,
    program: &str,
    stdout: Option<&mut (dyn io::Write + '_)>,
    report: Report,
) -> Report {
    let has_list = listed.is_some();
    let (names, list_path, list_error) = match listed {
        Some(ListedFiles { names, path, error }) => (names, path, error),
        None => (Vec::new(), None, None),
    };
    let names_from_stdin = has_list && list_path.is_none();
    let list_error = list_error.map(|err| (err, list_path.as_deref()));
    let mut inputs: Vec<Input<'_>> = files.iter().map(|file| Input::operand(file)).collect();
    inputs.extend(names.iter().map(|name| Input::listed(name)));
    if !has_list && files.is_empty() {
        inputs.push(Input::stdin());
    }

    // Like upstream, the files are not counted in advance if a list is given.
    let files_total = (!has_list).then_some(inputs.len());
    let mut report = if config.mode == OperationMode::List {
        process_list_files(
            &inputs,
            files_total,
            names_from_stdin,
            list_error,
            config,
            program,
            report,
        )
    } else {
        process_files(
            &inputs,
            files_total,
            names_from_stdin,
            list_error,
            config,
            program,
            stdout,
            report,
        )
    };

    // Like upstream, `--no-warn` keeps warnings from affecting the exit status, but they are
    // still reported.
    if config.no_warn && report.status == ExitStatus::Warning {
        report.status = ExitStatus::Ok;
    }
    // Like upstream, failing to print a message to stderr is an error, even with
    // `--no-warn`.
    if stderr_failed() {
        report.status = ExitStatus::Error;
    }

    report
}

/// Returns `true` if writing to stdout having failed with a broken pipe is reported as an
/// error.
///
/// On Unix, see [`signals::reports_broken_pipe`]. On Windows, where there is no `SIGPIPE`,
/// upstream xz and xzdec don't report it.
fn broken_pipe_is_reported() -> bool {
    #[cfg(unix)]
    {
        signals::reports_broken_pipe()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Returns `true` if writing to stdout having failed with a broken pipe ends processing by
/// itself, so that no further files are processed.
///
/// On Unix, a broken pipe that is not reported ends processing only if `SIGPIPE` has been
/// caught (see [`signals::reports_broken_pipe`]). On Windows, upstream gives up like after
/// `SIGPIPE`.
fn broken_pipe_ends_processing() -> bool {
    cfg!(not(unix)) || broken_pipe_is_reported()
}

/// Returns `true` if the diagnostic cause is writing the compressed or decompressed data to
/// stdout having failed with a broken pipe.
fn is_broken_pipe(err: &DiagnosticCause) -> bool {
    match err.as_error() {
        Some(Error::WriteCodedOutput { source }) => source.kind() == io::ErrorKind::BrokenPipe,
        _ => false,
    }
}

/// Returns `true` if the diagnostic cause is writing the output of `--list` to stdout having
/// failed.
fn is_stdout_write_error(err: &DiagnosticCause) -> bool {
    matches!(err.as_error(), Some(Error::WriteOutput { .. }))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use crate::config::{CliConfig, OperationMode};
    use crate::error::{DiagnosticCause, Error, Warning};
    use crate::io::OutputFile;

    use super::complete_file;

    /// Like upstream, the input is not removed if its name no longer refers to the file that
    /// was opened, which is only a warning.
    #[cfg(unix)]
    #[test]
    fn replaced_input_is_not_removed() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input");
        std::fs::write(&input, b"data").unwrap();
        let metadata = std::fs::metadata(&input).unwrap();
        let output = dir.path().join("input.xz");
        let config = CliConfig {
            mode: OperationMode::Compress,
            ..CliConfig::default()
        };

        let mut file = OutputFile::create(&output, &config, false, false).unwrap();
        file.write_all(b"compressed").unwrap();
        std::fs::rename(&input, dir.path().join("moved")).unwrap();
        std::fs::write(&input, b"new").unwrap();
        let mut warnings = Vec::new();
        complete_file(
            Ok(()),
            Some((file, metadata)),
            &input,
            &config,
            &mut warnings,
        )
        .unwrap();

        assert_eq!(
            warnings,
            [Warning::FileMoved {
                path: input.clone()
            }]
        );
        assert_eq!(std::fs::read(&input).unwrap(), b"new");
        assert_eq!(std::fs::read(&output).unwrap(), b"compressed");
    }

    /// Like upstream, failing to remove the input is only a warning, and the output is kept.
    #[cfg(unix)]
    #[test]
    fn failure_to_remove_input_is_a_warning() {
        use std::os::unix::fs::PermissionsExt;

        // Root can remove files from read-only directories.
        // SAFETY: geteuid() has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let input_dir = dir.path().join("read-only");
        std::fs::create_dir(&input_dir).unwrap();
        let input = input_dir.join("input");
        std::fs::write(&input, b"data").unwrap();
        let metadata = std::fs::metadata(&input).unwrap();
        let output = dir.path().join("input.xz");
        let config = CliConfig {
            mode: OperationMode::Compress,
            ..CliConfig::default()
        };

        let mut file = OutputFile::create(&output, &config, false, false).unwrap();
        file.write_all(b"compressed").unwrap();
        std::fs::set_permissions(&input_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let mut warnings = Vec::new();
        let result = complete_file(
            Ok(()),
            Some((file, metadata)),
            &input,
            &config,
            &mut warnings,
        );
        std::fs::set_permissions(&input_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(result.is_ok());
        assert!(
            matches!(&warnings[..], [Warning::CannotRemove { path, .. }] if *path == input),
            "{warnings:?}"
        );
        assert!(input.exists());
        assert_eq!(std::fs::read(&output).unwrap(), b"compressed");
    }

    /// The input is removed only after the output file has been completed successfully, and
    /// it is kept if the operation or completing the output fails.
    #[test]
    fn input_is_kept_if_output_cannot_be_completed() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input");
        std::fs::write(&input, b"data").unwrap();
        let metadata = std::fs::metadata(&input).unwrap();
        let output = dir.path().join("input.xz");
        let config = CliConfig {
            mode: OperationMode::Compress,
            ..CliConfig::default()
        };

        // Writing out the zeros that the sparse output keeps pending fails because the output
        // is open only for reading.
        std::fs::write(&output, b"").unwrap();
        let mut file = OutputFile::open_read_only_for_test(&output);
        file.write_all(&[0; 4]).unwrap();
        let mut warnings = Vec::new();
        let failure = match complete_file(
            Ok(()),
            Some((file, metadata.clone())),
            &input,
            &config,
            &mut warnings,
        ) {
            Ok(()) => panic!("completing the output succeeded"),
            Err(failure) => failure,
        };
        assert!(
            matches!(
                failure.error.as_error(),
                Some(Error::WriteOutputFile { .. })
            ),
            "unexpected error: {:?}",
            failure.error
        );
        assert!(input.exists());
        assert!(!output.exists());

        // If the operation fails, the incomplete output is removed too.
        let mut file = OutputFile::create(&output, &config, false, true).unwrap();
        file.write_all(b"partial").unwrap();
        let failure = match complete_file(
            Err(DiagnosticCause::from(Error::Compression {
                message: "Memory allocation failed".into(),
            })),
            Some((file, metadata.clone())),
            &input,
            &config,
            &mut warnings,
        ) {
            Ok(()) => panic!("completing a failed operation succeeded"),
            Err(failure) => failure,
        };
        assert!(
            matches!(failure.error.as_error(), Some(Error::Compression { .. })),
            "unexpected error: {:?}",
            failure.error
        );
        assert!(input.exists());
        assert!(!output.exists());

        // If the output is completed, the input is removed.
        let mut file = OutputFile::create(&output, &config, false, true).unwrap();
        file.write_all(b"compressed").unwrap();
        complete_file(
            Ok(()),
            Some((file, metadata)),
            &input,
            &config,
            &mut warnings,
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(!input.exists());
        assert_eq!(std::fs::read(&output).unwrap(), b"compressed");
    }

    /// Like upstream, `--list` writes standard output in blocking mode, so that the listing
    /// waits for a full pipe to be read instead of failing.
    ///
    /// Standard output is replaced with a full pipe, which the test does in a child process
    /// that runs only this test, since the other tests share standard output.
    #[cfg(unix)]
    #[test]
    fn list_mode_waits_for_full_stdout() {
        use std::io::Read;
        use std::os::fd::AsRawFd;

        /// Set in the child process, which lists the file instead of starting the child.
        const CHILD_VAR: &str = "XZ_RS_TEST_LIST_MODE_CHILD";

        /// Sets or clears `O_NONBLOCK` on the open file description of `fd`.
        fn set_nonblocking(fd: &impl AsRawFd, nonblocking: bool) {
            let fd = fd.as_raw_fd();
            // SAFETY: fcntl() with F_GETFL and F_SETFL has no memory safety requirements.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                assert_ne!(flags, -1);
                let flags = if nonblocking {
                    flags | libc::O_NONBLOCK
                } else {
                    flags & !libc::O_NONBLOCK
                };
                assert_ne!(libc::fcntl(fd, libc::F_SETFL, flags), -1);
            }
        }

        if std::env::var_os(CHILD_VAR).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "process::tests::list_mode_waits_for_full_stdout",
                    "--test-threads=1",
                ])
                .env(CHILD_VAR, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "child failed: {}\n{stdout}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        // Standard output is put into non-blocking mode only with the signal handlers.
        crate::signals::install_signal_handlers().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("data.xz");
        let mut compressed = Vec::new();
        crate::operations::compress_file(&b"data"[..], &mut compressed, &CliConfig::default())
            .unwrap();
        std::fs::write(&input, compressed).unwrap();

        // Fill the pipe, then make it standard output.
        let (mut reader, mut writer) = std::io::pipe().unwrap();
        set_nonblocking(&writer, true);
        let mut filled = 0;
        loop {
            match writer.write(&[0; 4096]) {
                Ok(written) => filled += written,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) => panic!("filling the pipe failed: {err}"),
            }
        }
        set_nonblocking(&writer, false);
        // SAFETY: dup() and dup2() have no memory safety requirements.
        let saved_stdout = unsafe { libc::dup(libc::STDOUT_FILENO) };
        assert_ne!(saved_stdout, -1);
        // SAFETY: as above.
        assert_ne!(
            unsafe { libc::dup2(writer.as_raw_fd(), libc::STDOUT_FILENO) },
            -1
        );

        // The pipe is read once the listing has returned, which happens right away if it fails
        // on the full pipe, or otherwise after it has had ample time to block on the pipe.
        let (returned, wait_returned) = std::sync::mpsc::channel();
        let drainer = std::thread::spawn(move || {
            let _ = wait_returned.recv_timeout(std::time::Duration::from_secs(1));
            let mut data = Vec::new();
            reader.read_to_end(&mut data).map(|_| data)
        });
        let config = CliConfig {
            mode: OperationMode::List,
            ..CliConfig::default()
        };
        let result = crate::process::process_file(&input, &config);
        let _ = returned.send(());

        // SAFETY: dup2() and close() have no memory safety requirements.
        unsafe {
            assert_ne!(libc::dup2(saved_stdout, libc::STDOUT_FILENO), -1);
            libc::close(saved_stdout);
        }
        drop(writer);
        let data = drainer.join().unwrap().unwrap();
        assert_eq!(result.unwrap(), []);
        let listing = String::from_utf8_lossy(&data[filled..]);
        assert!(listing.contains("data.xz"), "unexpected listing: {listing}");
    }
}
