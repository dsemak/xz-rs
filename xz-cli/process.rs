//! High-level file processing and CLI orchestration.

use std::fs::Metadata;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use xz_pipeline::config::StreamSummary;
use xz_pipeline::pipeline::{FailedCoder, PreparedCompression, ProgressSink};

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
use crate::utils::argfiles::NameList;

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

    /// Returns an input named on the command line, where `-` stands for stdin. An empty name
    /// is not stdin; it fails later in [`open_source_file`].
    fn operand(path: &'a Path) -> Self {
        Self {
            path,
            is_stdin: is_stdin_path(path),
        }
    }

    /// Returns an input named in a `--files`/`--files0` list, where `-` is an ordinary name.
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

/// Calls `process` with each of `inputs` and then with each name in `list` until it breaks.
///
/// Names are read lazily, one at a time, as xz does.
///
/// # Returns
///
/// [`ControlFlow::Break`] if `process` broke; otherwise the error that cut the list short, to
/// be reported against the list.
fn for_each_input(
    inputs: &[Input<'_>],
    list: Option<&mut NameList>,
    mut process: impl FnMut(Input<'_>) -> ControlFlow<()>,
) -> ControlFlow<(), Option<Error>> {
    for &input in inputs {
        process(input)?;
    }
    for name in list.into_iter().flatten() {
        match name {
            Ok(name) => process(Input::listed(&name))?,
            Err(err) => return ControlFlow::Continue(Some(err)),
        }
    }
    ControlFlow::Continue(None)
}

/// Processes one input (`-` is stdin) in the mode given by `config`.
///
/// The operation is started first, then the output file is named and created. On success the
/// input's attributes are copied to the output, which is synced unless `--keep` or `--no-sync`,
/// and the input is removed unless `--keep` or output goes to stdout. Failing to remove the
/// input is only a warning.
///
/// # Returns
///
/// Non-fatal warnings, such as an unsupported check or attributes that could not be copied.
///
/// # Errors
///
/// Fails if stdin would read or write compressed data from/to a terminal, the input name is
/// empty or the input can't be read, the output can't be named, created or written, or the
/// operation itself fails. A created output file is removed on failure; warnings produced
/// before the error are dropped (use [`run_cli`] to get them).
pub fn process_file(input_path: &Path, config: &CliConfig) -> Result<Vec<Warning>> {
    let input = Input::operand(input_path);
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

/// Receives warnings and progress statistics about a file in the order they are produced.
trait FileReport: WarningSink {
    /// Returns the progress indicator of the file.
    fn progress(&mut self) -> &mut FileProgress;

    /// Receives the final statistics after successful processing, between the warnings from
    /// processing and those from completing the output file.
    fn statistics(&mut self, message: String);

    /// Receives a progress update (see [`FileProgress::update`]).
    fn progress_update(&mut self, update: ProgressUpdate);
}

/// Warnings collected by [`process_file`], which shows no progress.
struct CollectedWarnings {
    /// The warnings, in the order in which they are produced.
    warnings: Vec<Warning>,
    /// Always disabled.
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
    /// Receives diagnostics and progress messages.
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

/// Tracks the position of a file being coded and forwards progress to its report.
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

    /// Shows the progress after a coder step when it is due (see [`FileProgress::update`]).
    fn step(&mut self) {
        if let Some(update) = self.report.progress().update(self.position) {
            self.report.progress_update(update);
        }
    }

    fn failed(&mut self, coder: Box<dyn FailedCoder>) {
        self.report.progress().record_failed_coder(coder);
    }
}

/// Does the work of [`process_file`] once stdin has passed [`check_stdin_processing`].
///
/// Warnings and statistics go to `report` as they are produced; on failure its progress
/// indicator keeps where processing stopped. Stdout output goes to `stdout` if given.
///
/// # Errors
///
/// The failure, with the warnings that are reported after the error.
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

    // The `xz` binary rejects this before processing any file; this guards library callers
    // that don't, so raw data never gets a derived output name.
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

    let output_to_file = !is_stdin
        && !config.stdout
        && matches!(
            config.mode,
            OperationMode::Compress | OperationMode::Decompress
        );

    // Taken before reading: the size feeds the progress indicator and the attributes are
    // copied to the output file at the end.
    let input_metadata = match &input_file {
        Some(input_file) => Some(input_file.metadata().map_err(|source| {
            DiagnosticCause::from(Error::OpenInput {
                source: IoErrorNoCode::new(source),
            })
        })?),
        None => None,
    };
    let in_size = input_metadata.as_ref().map_or(0, Metadata::len);

    // Held until this file is done, so a blocked read can't hide a signal.
    let _stdin_mode = is_stdin.then(NonblockingMode::stdin);
    let input = input_reader(input_file, config)?;

    // Start before creating the output so that unusable input is reported as such and an
    // existing output file is left alone even with `--force`.
    let operation = start_operation(input, config, report)?;

    let mut output_file = match input_metadata.filter(|_| output_to_file) {
        Some(input_metadata) => {
            let path = generate_output_filename(
                input_path,
                config.mode,
                config.suffix.as_deref(),
                config.format,
            )?;
            // XZ Utils doesn't write sparse files on Windows.
            let sparse =
                cfg!(not(windows)) && config.mode == OperationMode::Decompress && config.sparse;
            // Syncing only matters when the input is about to be removed.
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
            // Coded data goes to stdout in non-blocking mode; `--test` doesn't write it and
            // `--list` writes it in blocking mode.
            stdout_mode = matches!(
                config.mode,
                OperationMode::Compress | OperationMode::Decompress | OperationMode::Cat
            )
            .then(NonblockingMode::stdout);
            // Sparse stdout applies only when it is a regular file.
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
            // The operation's error is what gets reported, so a failure to flush the pending
            // zeros is ignored. After a write error nothing is pending, and after a signal
            // writing is refused, so this is a no-op in those cases.
            let _ = writer.write_incomplete_block();
        }
    }

    // Completing the output and removing the input must not be interrupted; a signal caught
    // meanwhile is handled after this file.
    let _blocked = BlockedSignals::new();
    complete_file(result, output_file, input_path, config, report)
}

/// Finishes a file after the operation ended with `result`.
///
/// On success the output file is completed (attributes, sync, close) before the input is
/// removed, and the input is kept if that fails. On failure the partial output is removed,
/// except after a fatal error, where xz leaves it in place (see [`Error::is_fatal`]). The input
/// is removed only when output went to a file and its name still refers to the opened file.
///
/// # Parameters
///
/// * `output_file` - The output file and the input metadata taken at open time; `None` when
///   writing to stdout
///
/// # Errors
///
/// Returns the operation's error or the failure to complete the output file.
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

/// An operation started before its output is opened. Boxed because coder state is large.
enum Operation {
    Compress(Box<PreparedCompression<Box<dyn io::Read>>>),
    /// Decompression for `--decompress`, `--stdout` and `--test`.
    Decompress(Box<StartedDecompression<Box<dyn io::Read>>>),
    List,
}

/// Starts the operation of `config.mode` on `input` without writing any output.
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

/// Runs an operation from [`start_operation`], sending final statistics to `report`.
///
/// The progress indicator must already be started (see [`FileProgress::start`]).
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

/// Lists `inputs` and then the files named in `list`, accumulating totals.
///
/// Stdin is refused (see [`refuse_stdin`]). A failure to write to stdout doesn't stop the
/// listing: xz writes the list through stdio and checks for errors only at exit, so the first
/// such failure is reported once at the end, and only if nothing else was an error.
fn process_list_files(
    inputs: &[Input<'_>],
    mut list: Option<&mut NameList>,
    config: &CliConfig,
    program: &str,
    mut report: Report,
) -> Report {
    if let Err(err) = check_list_format(config) {
        report.record(err, program, None);
        return report;
    }

    let names_from_stdin = list.as_ref().is_some_and(|list| list.path().is_none());
    // Files from a list can't be counted in advance.
    let files_total = list.is_none().then_some(inputs.len());
    let mut lister = Lister::new(list_output(), config, files_total);
    let mut stdout_error = None;
    let mut record = |err: DiagnosticCause, file: Option<&Path>| {
        if is_stdout_write_error(&err) {
            stdout_error.get_or_insert(err);
        } else {
            report.record(err, program, file);
        }
    };

    let flow = for_each_input(inputs, list.as_deref_mut(), |input| {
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
            // Totals too large to show end the listing at once.
            let fatal = matches!(err, DiagnosticCause::Error(Error::ListTotalsTooLarge));
            record(err, input.file());
            if fatal {
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    });

    let end = match flow {
        ControlFlow::Break(()) => lister.abort(),
        ControlFlow::Continue(list_error) => {
            if let Some(err) = list_error {
                record(
                    DiagnosticCause::Error(err),
                    list.as_deref().and_then(NameList::path),
                );
            }
            lister.finish()
        }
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

/// Processes `inputs` and then the files named in `list` in a non-list mode.
///
/// Stops once a signal has been caught. If the list is read from stdin, stdin is refused as an
/// input (see [`refuse_stdin`]). `stdout` replaces standard output when given.
fn process_files(
    inputs: &[Input<'_>],
    mut list: Option<&mut NameList>,
    config: &CliConfig,
    program: &str,
    mut stdout: Option<&mut (dyn io::Write + '_)>,
    mut report: Report,
) -> Report {
    let names_from_stdin = list.as_ref().is_some_and(|list| list.path().is_none());
    let files_total = list.is_none().then_some(inputs.len());
    let mut indicator = ProgressIndicator::new(config, files_total);
    let flow = for_each_input(inputs, list.as_deref_mut(), |input| {
        if signals::user_abort() {
            return ControlFlow::Break(());
        }
        if input.is_stdin && names_from_stdin {
            let cause = refuse_stdin(config, Error::StdinUsedForFileList);
            report.record(cause, program, None);
            return ControlFlow::Continue(());
        }
        let stdout = stdout.as_deref_mut();
        process_and_record(input, config, program, stdout, &mut indicator, &mut report)
    });
    if let ControlFlow::Continue(Some(err)) = flow {
        let list_path = list.as_deref().and_then(NameList::path);
        report.record(DiagnosticCause::Error(err), program, list_path);
    }
    report
}

/// Returns the error for refusing stdin as an input: the terminal check takes precedence over
/// `error`.
fn refuse_stdin(config: &CliConfig, error: Error) -> DiagnosticCause {
    check_stdin_processing(config)
        .err()
        .unwrap_or_else(|| DiagnosticCause::from(error))
}

/// Processes one input and records its diagnostics and progress messages in xz's order.
///
/// # Returns
///
/// [`ControlFlow::Break`] when no further files may be processed: after a signal, a fatal
/// error (see [`Error::is_fatal`]) or a broken pipe that ends processing (see
/// [`broken_pipe_ends_processing`]). I/O errors caused by a signal and unreported broken pipes
/// are not recorded. Warnings about removing the output are still recorded after a signal; no
/// statistics follow a fatal error.
fn process_and_record(
    input: Input<'_>,
    config: &CliConfig,
    program: &str,
    stdout: Option<&mut (dyn io::Write + '_)>,
    indicator: &mut ProgressIndicator,
    report: &mut Report,
) -> ControlFlow<()> {
    let file = input.file();
    // A refused stdin isn't counted by the progress indicator.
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

    // Statistics of failed processing are printed both before and after the error.
    if let Err(FileFailure { error, warnings }) = result {
        let broken_pipe = is_broken_pipe(&error);
        if broken_pipe && !broken_pipe_is_reported() {
            // Without `SIGPIPE` the exit status must still indicate the error.
            if cfg!(not(unix)) {
                report.status = ExitStatus::Error;
            }
        } else if !signals::io_aborted() {
            // I/O aborted by a signal isn't reported, but other errors are.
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

/// Processes `files` in order and collects the diagnostics.
///
/// Per-file errors don't stop processing; the exit status is aggregated as xz does.
///
/// # Parameters
///
/// * `files` - Input paths, where `-` is stdin; empty means stdin
/// * `program` - Program name used in messages (e.g. `xz`, `unxz`)
///
/// # Returns
///
/// The aggregated exit status and all diagnostics.
pub fn run_cli(files: &[PathBuf], config: &CliConfig, program: &str) -> Report {
    run_cli_with_listed_files(files, None, config, program)
}

/// Like [`run_cli`], then processes the files named in `list`, read one name at a time.
///
/// Stdin is processed for each `-` on the command line, or when there are neither files nor a
/// list, and is refused if the list itself is read from stdin. In the list, `-` is a plain name.
pub fn run_cli_with_listed_files(
    files: &[PathBuf],
    list: Option<NameList>,
    config: &CliConfig,
    program: &str,
) -> Report {
    run_cli_into(files, list, config, program, None, Report::default())
}

/// Like [`run_cli`], but writes coded data to `stdout` instead of standard output, as `xzdec`
/// does through [`crate::BufferedStdout`].
///
/// Non-blocking mode and sparse output are left to `stdout`, and its write errors are reported
/// as stdout errors. `--list` still writes to standard output.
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

/// Like [`run_cli_with_listed_files`], but prints diagnostics and progress to stderr as they
/// are produced (see [`Report::printing_to_stderr`]).
pub(crate) fn run_cli_printing(
    files: &[PathBuf],
    list: Option<NameList>,
    config: &CliConfig,
    program: &str,
) -> Report {
    let report = Report::printing_to_stderr(config.quiet);
    run_cli_into(files, list, config, program, None, report)
}

/// Shared implementation of the `run_cli*` functions.
fn run_cli_into(
    files: &[PathBuf],
    mut list: Option<NameList>,
    config: &CliConfig,
    program: &str,
    stdout: Option<&mut (dyn io::Write + '_)>,
    report: Report,
) -> Report {
    let mut inputs: Vec<Input<'_>> = files.iter().map(|file| Input::operand(file)).collect();
    if list.is_none() && files.is_empty() {
        inputs.push(Input::stdin());
    }

    let list = list.as_mut();
    let mut report = if config.mode == OperationMode::List {
        process_list_files(&inputs, list, config, program, report)
    } else {
        process_files(&inputs, list, config, program, stdout, report)
    };

    // `--no-warn` affects only the exit status; warnings are still printed.
    if config.no_warn && report.status == ExitStatus::Warning {
        report.status = ExitStatus::Ok;
    }
    // Failing to print to stderr is an error even with `--no-warn`.
    if stderr_failed() {
        report.status = ExitStatus::Error;
    }

    report
}

/// Returns `true` if a broken pipe on stdout is reported as an error.
///
/// On Unix see [`signals::reports_broken_pipe`]; without `SIGPIPE` xz never reports it.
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

/// Returns `true` if a broken pipe on stdout stops processing of further files.
///
/// On Unix that happens only if `SIGPIPE` was caught (see [`signals::reports_broken_pipe`]);
/// elsewhere xz always gives up.
fn broken_pipe_ends_processing() -> bool {
    cfg!(not(unix)) || broken_pipe_is_reported()
}

/// Returns `true` if writing coded data to stdout failed with a broken pipe.
fn is_broken_pipe(err: &DiagnosticCause) -> bool {
    match err.as_error() {
        Some(Error::WriteCodedOutput { source }) => source.kind() == io::ErrorKind::BrokenPipe,
        _ => false,
    }
}

/// Returns `true` if writing the `--list` output to stdout failed.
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

    /// An input replaced after opening is not removed, and that is only a warning.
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

    /// Failing to remove the input is only a warning, and the output is kept.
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

    /// `--list` writes stdout in blocking mode, so it waits on a full pipe instead of failing.
    ///
    /// Runs in a child process because it replaces stdout, which other tests share.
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
