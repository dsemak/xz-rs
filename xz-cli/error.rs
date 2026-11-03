//! Error types for XZ CLI operations.

use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;
use xz_core::config::StreamSummary;

use crate::io::{print_message, write_stderr};
use crate::utils::bytes::round_up_to_mib;
use crate::utils::nonprint::mask_nonprint;
use crate::utils::numeric::format_int;

/// Formats `std::io::Error` similar to `strerror(3)` output, without the trailing
/// `"(os error N)"` suffix that Rust includes by default.
#[derive(Debug)]
pub struct IoErrorNoCode {
    inner: io::Error,
}

impl IoErrorNoCode {
    /// Creates a new wrapper around an I/O error.
    pub fn new(inner: io::Error) -> Self {
        Self { inner }
    }

    /// Returns the underlying I/O error kind.
    pub fn kind(&self) -> io::ErrorKind {
        self.inner.kind()
    }
}

impl std::fmt::Display for IoErrorNoCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut msg = self.inner.to_string();

        // Rust formats OS errors as "X (os error N)" which doesn't match upstream xz tools.
        // Strip that suffix when present.
        if msg.ends_with(')') {
            if let Some(idx) = msg.rfind(" (os error ") {
                msg.truncate(idx);
            }
        }

        write!(f, "{msg}")
    }
}

impl std::error::Error for IoErrorNoCode {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.inner)
    }
}

/// Severity of a CLI diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Non-fatal condition (upstream usually prints as a warning/notice).
    Warning,
    /// Fatal condition.
    Error,
}

/// Aggregated exit status for processing multiple input files.
///
/// This follows upstream `xz` semantics:
/// - `0`: success (no warnings/errors)
/// - `1`: at least one real error occurred
/// - `2`: only warnings occurred (no real errors)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExitStatus {
    /// No warnings or errors.
    #[default]
    Ok,
    /// One or more warnings, but no real errors.
    Warning,
    /// One or more real errors (takes precedence over warnings).
    Error,
}

impl ExitStatus {
    /// Returns the numeric exit code corresponding to this status.
    pub const fn code(self) -> i32 {
        match self {
            ExitStatus::Ok => 0,
            ExitStatus::Error => 1,
            ExitStatus::Warning => 2,
        }
    }

    /// Updates this status with a new per-file result.
    pub fn observe_cli_error(&mut self, cause: &DiagnosticCause) {
        match cause {
            DiagnosticCause::Warning(_) => {
                if *self == ExitStatus::Ok {
                    *self = ExitStatus::Warning;
                }
            }
            DiagnosticCause::Error(_) => {
                *self = ExitStatus::Error;
            }
        }
    }
}

/// Result of running the CLI over potentially multiple input files.
#[derive(Debug, Default)]
pub struct Report {
    /// Aggregated exit status.
    pub status: ExitStatus,
    /// All per-file and invocation-level diagnostics encountered, unless the report prints
    /// them as they are recorded (see [`Self::printing_to_stderr`]).
    pub diagnostics: Vec<Diagnostic>,
    /// The messages of the progress indicator of `--verbose`, in order, unless the report
    /// prints them as they are recorded.
    pub progress: Vec<ProgressMessage>,
    /// Quiet level with which the diagnostics and the messages of the progress indicator
    /// are printed to stderr as soon as they are recorded, if they are.
    print_quiet: Option<u8>,
}

impl Report {
    /// Creates an empty report that prints each diagnostic and each message of the progress
    /// indicator to stderr as soon as it is recorded, like upstream `xz` reports them while
    /// it processes the files, leaving out the diagnostics that the quiet level `quiet`
    /// suppresses (see [`format_diagnostic_for_stderr`]).
    ///
    /// Like upstream, which keeps nothing of a message once it has printed it, the report
    /// keeps neither the diagnostics nor the messages of the progress indicator, so that the
    /// memory it uses stays bounded however many files are processed; only
    /// [`Self::status`] is updated.
    pub(crate) fn printing_to_stderr(quiet: u8) -> Self {
        Self {
            print_quiet: Some(quiet),
            ..Self::default()
        }
    }

    /// Records a diagnostic and updates aggregated status.
    pub fn record(&mut self, cause: DiagnosticCause, program: &str, file: Option<&Path>) {
        self.record_with_progress(cause, program, file, || None);
    }

    /// Records a diagnostic like [`Self::record`], preceding each of its lines with the
    /// message of the progress indicator that `progress` returns then, if any.
    ///
    /// Like upstream `xz`, which shows the statistics of its progress indicator so far before
    /// each message while it processes a file, `progress` is called before each line, as
    /// upstream prints each additional line (see [`Error::detail`]) with a message of its
    /// own. It isn't called if the report prints the diagnostics as they are recorded and
    /// `-q/-qq` suppresses this one. If the report keeps the diagnostics, the messages it
    /// returns are kept even if [`Self::stderr_messages`] leaves out the diagnostic.
    pub(crate) fn record_with_progress(
        &mut self,
        cause: DiagnosticCause,
        program: &str,
        file: Option<&Path>,
        mut progress: impl FnMut() -> Option<String>,
    ) {
        self.status.observe_cli_error(&cause);
        let diagnostic = Diagnostic::new(cause, program, file);
        if self
            .print_quiet
            .is_none_or(|quiet| is_shown(quiet, &diagnostic))
        {
            for (lines, line) in diagnostic.lines().iter().enumerate() {
                if let Some(message) = progress() {
                    self.push_progress(lines, message);
                }
                if self.print_quiet.is_some() {
                    print_message(line);
                }
            }
        }
        if self.print_quiet.is_none() {
            self.diagnostics.push(diagnostic);
        }
    }

    /// Records a message of the progress indicator, which follows the diagnostics recorded
    /// so far.
    pub fn record_progress(&mut self, message: String) {
        self.push_progress(0, message);
    }

    /// Records `text` of the progress indicator, which follows the diagnostics recorded so
    /// far and `lines` lines of the next one.
    fn push_progress(&mut self, lines: usize, text: String) {
        if self.print_quiet.is_some() {
            print_message(&text);
        } else {
            self.progress.push(ProgressMessage {
                diagnostics: self.diagnostics.len(),
                lines,
                text,
            });
        }
    }

    /// Prints `line` of the progress indicator on a terminal to stderr without ending the
    /// line, like upstream updates the progress indicator, if the report prints the messages
    /// as they are recorded.
    ///
    /// The line isn't recorded, as the next message of the progress indicator replaces it on
    /// the terminal.
    pub(crate) fn show_progress_update(&mut self, line: &str) {
        if self.print_quiet.is_some() {
            write_stderr(line.as_bytes());
        }
    }

    /// Returns the diagnostics and the messages of the progress indicator kept in the report
    /// in the order in which they are printed to stderr, formatting the diagnostics with
    /// [`format_diagnostic_for_stderr`] and leaving out those that `quiet` suppresses.
    ///
    /// A diagnostic is split where messages of the progress indicator are printed between its
    /// lines (see [`ProgressMessage::lines`]).
    pub fn stderr_messages(&self, quiet: u8) -> Vec<String> {
        let mut progress = self.progress.iter().peekable();
        let mut messages = Vec::with_capacity(self.diagnostics.len() + self.progress.len());
        for (index, diagnostic) in self.diagnostics.iter().enumerate() {
            if !is_shown(quiet, diagnostic) {
                continue;
            }
            let mut pending: Option<String> = None;
            for (lines, line) in diagnostic.lines().into_iter().enumerate() {
                while let Some(message) = progress.next_if(|message| {
                    message.diagnostics < index
                        || message.diagnostics == index && message.lines <= lines
                }) {
                    messages.extend(pending.take());
                    messages.push(message.text.clone());
                }
                match &mut pending {
                    Some(pending) => {
                        pending.push('\n');
                        pending.push_str(&line);
                    }
                    None => pending = Some(line),
                }
            }
            messages.extend(pending);
        }
        messages.extend(progress.map(|message| message.text.clone()));
        messages
    }
}

/// A message of the progress indicator of `--verbose` recorded in a [`Report`], with where
/// it is printed among the diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressMessage {
    /// Number of [`Report::diagnostics`] printed before the message.
    pub diagnostics: usize,
    /// Number of lines of the next diagnostic printed before the message, which is nonzero
    /// if the message is printed between the lines of a diagnostic (see [`Error::detail`]).
    pub lines: usize,
    /// The message.
    pub text: String,
}

/// A structured CLI diagnostic that preserves the underlying failure and context.
///
/// This is used to implement `-q/-qq` output suppression while keeping rich
/// error context (program name and input file).
#[derive(Debug)]
pub struct Diagnostic {
    /// Program name to prefix in error output (e.g. "xz", "unxz").
    pub program: String,
    /// Path of the file the diagnostic is about (usually the input file), or `None` for stdin.
    pub file: Option<PathBuf>,
    /// Underlying diagnostic cause produced by processing.
    pub cause: DiagnosticCause,
}

impl Diagnostic {
    /// Creates a new [`Diagnostic`] by wrapping a diagnostic cause with program and file context.
    ///
    /// # Parameters
    ///
    /// * `cause` - The underlying diagnostic cause to wrap
    /// * `program` - Program name to include in error messages (e.g., "xz", "unxz", "xzcat")
    /// * `file` - Optional file path associated with the error. Use `None` for stdin or
    ///   when no specific file is associated with the error. A diagnostic about the output
    ///   file (see [`DiagnosticCause::output_path`]) is always attributed to that file
    ///   instead, like upstream `xz` does.
    ///
    /// # Returns
    ///
    /// Returns a new [`Diagnostic`] instance with the provided context.
    pub fn new(cause: DiagnosticCause, program: &str, file: Option<&Path>) -> Self {
        let file = cause.output_path().or(file).map(PathBuf::from);
        Self {
            program: program.to_string(),
            file,
            cause,
        }
    }

    /// Returns the lines of the message, which upstream `xz` prints each with a message of
    /// its own: the message about the error, then each line of [`Error::detail`].
    ///
    /// Like upstream, non-printable characters in the name of the file are masked, as they
    /// are in the locale selected by [`crate::init_locale`], or else in the C locale.
    pub fn lines(&self) -> Vec<String> {
        let error = self.cause.as_error();
        let headline = if error.is_some_and(Error::is_file_independent) {
            format!("{}: {}", self.program, self.cause)
        } else {
            match self.file.as_deref() {
                Some(file) => {
                    format!("{}: {}: {}", self.program, mask_nonprint(file), self.cause)
                }
                None => format!("{}: (stdin): {}", self.program, self.cause),
            }
        };
        let detail = error.map(Error::detail).unwrap_or_default();
        std::iter::once(headline)
            .chain(
                detail
                    .into_iter()
                    .map(|line| format!("{}: {line}", self.program)),
            )
            .collect()
    }
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.lines().join("\n"))
    }
}

impl std::error::Error for Diagnostic {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// Formats a diagnostic message for stderr, respecting `-q/-qq`.
///
/// # Parameters
///
/// - `quiet`: Quiet level (as counted by `-q` occurrences).
/// - `diagnostic`: Diagnostic returned by the CLI runner.
///
/// # Returns
///
/// Returns `None` when the message should be suppressed by `quiet`,
/// otherwise returns a formatted message suitable for stderr, which has more lines if
/// upstream prints them (see [`Error::detail`]).
pub fn format_diagnostic_for_stderr(quiet: u8, diagnostic: &Diagnostic) -> Option<String> {
    is_shown(quiet, diagnostic).then(|| diagnostic.to_string())
}

/// Returns whether `diagnostic` is printed to stderr with quiet level `quiet` (as counted by
/// `-q` occurrences).
fn is_shown(quiet: u8, diagnostic: &Diagnostic) -> bool {
    quiet < 2 && (quiet < 1 || diagnostic.cause.severity() != Severity::Warning)
}

/// Prints a diagnostic about the use of the command line to stderr, respecting `-q/-qq`.
///
/// Like upstream `xz`, the message is followed by a hint to try `--help`, which is already
/// suppressed by a single `-q`.
///
/// # Parameters
///
/// - `quiet`: Quiet level (as counted by `-q` occurrences).
/// - `diagnostic`: Diagnostic to print.
pub fn print_usage_error(quiet: u8, diagnostic: &Diagnostic) {
    if let Some(msg) = format_diagnostic_for_stderr(quiet, diagnostic) {
        eprintln!("{msg}");
    }
    if quiet == 0 {
        let program = &diagnostic.program;
        eprintln!("{program}: Try '{program} --help' for more information.");
    }
}

/// Formats an error in the command line arguments for stderr like upstream `xz` reports it:
/// prefixed with the program name and followed by the additional lines of [`Error::detail`],
/// if any, each prefixed with the program name too.
///
/// # Parameters
///
/// - `program`: Program name to prefix the lines with.
/// - `err`: Error found in the command line arguments.
pub fn format_option_error(program: &str, err: &(dyn std::error::Error + 'static)) -> String {
    let detail = err
        .downcast_ref::<Error>()
        .map(Error::detail)
        .unwrap_or_default();
    std::iter::once(err.to_string())
        .chain(detail)
        .map(|line| format!("{program}: {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Warning conditions for XZ CLI operations.
///
/// These are non-fatal conditions that upstream `xz` typically reports as a
/// warning/notice.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum Warning {
    /// Input file lacks recognized compression extension
    #[error("Filename has an unknown suffix, skipping")]
    InvalidExtension {
        /// Path to the input file
        path: PathBuf,
    },

    /// Input file already has the target suffix
    #[error("File already has '{suffix}' suffix, skipping")]
    AlreadyHasSuffix {
        /// Path to the input file
        path: PathBuf,
        /// The suffix that already exists, with non-printable characters masked
        suffix: String,
    },

    /// Input is a symbolic link and neither `--stdout`, `--force` nor `--keep` was given
    #[error("Is a symbolic link, skipping")]
    SymbolicLink,

    /// Input is a directory
    #[error("Is a directory, skipping")]
    Directory,

    /// Input is not a regular file and the output is written to a file
    #[error("Not a regular file, skipping")]
    NotRegularFile,

    /// Input has the setuid or setgid bit set
    #[error("File has setuid or setgid bit set, skipping")]
    SetuidOrSetgid,

    /// Input has the sticky bit set
    #[error("File has sticky bit set, skipping")]
    StickyBit,

    /// Input has more than one hard link
    #[error("Input file has more than one hard link, skipping")]
    MultipleHardLinks,

    /// A Stream of the input uses an integrity check type that isn't supported by the linked
    /// liblzma, so its integrity isn't verified.
    #[error("Unsupported type of integrity check; not verifying file integrity")]
    UnsupportedCheck,

    /// The owner of the input could not be copied to the output file (reported only when
    /// running as root)
    #[error("Cannot set the file owner: {reason}")]
    CannotSetOwner {
        /// Path to the output file
        path: PathBuf,
        /// Description of the underlying I/O error
        reason: String,
    },

    /// The group of the input could not be copied to the output file
    #[error("Cannot set the file group: {reason}")]
    CannotSetGroup {
        /// Path to the output file
        path: PathBuf,
        /// Description of the underlying I/O error
        reason: String,
    },

    /// The permissions of the input could not be copied to the output file
    #[error("Cannot set the file permissions: {reason}")]
    CannotSetPermissions {
        /// Path to the output file
        path: PathBuf,
        /// Description of the underlying I/O error
        reason: String,
    },

    /// The incomplete output file or the input file was not removed because its name no
    /// longer refers to the file that was created or opened
    #[error("File seems to have been moved, not removing")]
    FileMoved {
        /// Path to the file that was not removed
        path: PathBuf,
    },

    /// The incomplete output file or the input file could not be removed
    #[error("Cannot remove: {reason}")]
    CannotRemove {
        /// Path to the file that could not be removed
        path: PathBuf,
        /// Description of the underlying I/O error
        reason: String,
    },
}

impl Warning {
    /// Returns the file this warning names, if it is not necessarily the input: the output
    /// file, or the file that was not removed, which may be either the input or the output.
    pub fn output_path(&self) -> Option<&Path> {
        match self {
            Warning::CannotSetOwner { path, .. }
            | Warning::CannotSetGroup { path, .. }
            | Warning::CannotSetPermissions { path, .. }
            | Warning::FileMoved { path }
            | Warning::CannotRemove { path, .. } => Some(path),
            _ => None,
        }
    }
}

/// Main error type for XZ CLI operations.
#[derive(Debug, Error)]
pub enum Error {
    /// The name of an input file is empty, which upstream `xz` skips before trying to open it
    #[error("Empty filename, skipping")]
    EmptyFilename,

    /// Failed to open input file
    #[error("{source}")]
    OpenInput {
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// Failed to create output file
    #[error("{source}")]
    CreateOutput {
        /// Path to the output file
        path: PathBuf,
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// `--suffix` value is empty or contains a directory separator
    #[error("{suffix}: Invalid filename suffix")]
    InvalidSuffix {
        /// The rejected suffix, with non-printable characters masked
        suffix: String,
    },

    /// Existing output file could not be removed for `--force`
    #[error("Cannot remove: {source}")]
    RemoveOutput {
        /// Path to the output file
        path: PathBuf,
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// The directory of the output file could not be opened for synchronizing it
    #[error("Opening the directory failed: {source}")]
    OpenOutputDirectory {
        /// Path to the directory
        path: PathBuf,
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// Data could not be written to the output file
    #[error("Write error: {source}")]
    WriteOutputFile {
        /// Path to the output file
        path: PathBuf,
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// Seeking over a hole failed while writing sparse output to a file or, if `path` is
    /// `None`, to stdout, which is reported about `(stdout)` like upstream `xz` does
    #[error("Seeking failed when trying to create a sparse file: {source}")]
    SeekSparseOutput {
        /// Path to the output file, or `None` for stdout
        path: Option<PathBuf>,
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// The output file could not be synchronized to permanent storage
    #[error("Synchronizing the file failed: {source}")]
    SyncOutput {
        /// Path to the output file
        path: PathBuf,
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// The directory of the output file could not be synchronized to permanent storage
    #[error("Synchronizing the directory of the file failed: {source}")]
    SyncOutputDirectory {
        /// Path to the output file
        path: PathBuf,
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// Closing the output file failed, so its contents cannot be trusted
    #[error("Closing the file failed: {source}")]
    CloseOutput {
        /// Path to the output file
        path: PathBuf,
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// Output file already exists, reported like upstream reports failing to create it
    /// with `EEXIST`
    #[error("File exists")]
    OutputExists {
        /// Path to the existing file
        path: PathBuf,
    },

    /// The output file that was created is a device instead of a regular file, which upstream
    /// `xz` refuses on Windows, where creating a file exclusively still opens devices such as
    /// `nul` or `con`
    #[error("Destination is not a regular file")]
    DestinationNotRegularFile {
        /// Path to the output file
        path: PathBuf,
    },

    /// Cannot determine output filename
    #[error("Cannot determine output filename")]
    InvalidOutputFilename {
        /// Path to the input file
        path: PathBuf,
    },

    /// Compression operation failed
    #[error("{message}")]
    Compression {
        /// Error message from liblzma
        message: String,
    },

    /// Decompression operation failed
    #[error("{message}")]
    Decompression {
        /// Error message from liblzma
        message: String,
    },

    /// Invalid compression level
    #[error("Unsupported preset: {level}")]
    InvalidCompressionLevel {
        /// The invalid level value
        level: u32,
    },

    /// Invalid option combination or value.
    #[error("{message}")]
    InvalidOption {
        /// Error message describing why the option is invalid.
        message: String,
    },

    /// The value of a numeric option doesn't start with a decimal digit
    #[error("{value}: Value is not a non-negative decimal integer")]
    NotNonNegativeInteger {
        /// The value without leading blanks (and the `%` of a percentage), with
        /// non-printable characters masked
        value: String,
    },

    /// The value of a numeric option has a suffix other than those of KiB, MiB and GiB
    #[error("{suffix}: Invalid multiplier suffix")]
    InvalidMultiplierSuffix {
        /// The suffix following the digits, with non-printable characters masked
        suffix: String,
    },

    /// The value of a numeric option is out of its range, or too large for a 64-bit integer
    #[error("Value of the option '{name}' must be in the range [{min}, {max}]")]
    OptionValueOutOfRange {
        /// Name of the option, as upstream `xz` reports it
        name: &'static str,
        /// The smallest valid value
        min: u64,
        /// The largest valid value
        max: u64,
    },

    /// The value of `--block-list` is empty or begins with a comma
    #[error("{value}: Invalid argument to --block-list")]
    InvalidBlockList {
        /// The value of the option, with non-printable characters masked
        value: String,
    },

    /// An element of `--block-list` consists only of a filter chain number
    #[error("In --block-list, block size is missing after filter chain number '{chain}:'")]
    BlockListSizeMissing {
        /// The filter chain number
        chain: char,
    },

    /// An element of `--block-list` other than the last one is zero
    #[error("0 can only be used as the last element in --block-list")]
    BlockListZeroNotLast,

    /// `--block-list` uses a filter chain that hasn't been specified with `--filtersN`
    #[error("filter chain {chain} used by --block-list but not specified with --filters{chain}=")]
    BlockListChainNotSpecified {
        /// The lowest filter chain number used that hasn't been specified
        chain: u32,
    },

    /// `--flush-timeout` is used with a filter chain containing a filter that can't flush
    #[error("Filter chain {chain} is incompatible with --flush-timeout")]
    FlushTimeoutIncompatibleFilters {
        /// Number of the filter chain, where 0 is the default filter chain
        chain: u32,
    },

    /// The options of a filter option such as `--lzma2=OPTS` aren't comma-separated
    /// `name=value` pairs
    #[error("{options}: Options must be 'name=value' pairs separated with commas")]
    FilterOptionsNotPairs {
        /// The options, with non-printable characters masked
        options: String,
    },

    /// A filter option such as `--lzma2=OPTS` has an unknown option
    #[error("{name}: Invalid option name")]
    InvalidFilterOptionName {
        /// Name of the option, with non-printable characters masked
        name: String,
    },

    /// An option of a filter that accepts only certain words, such as `mode` of LZMA2, has
    /// another value
    #[error("{value}: Invalid option value")]
    InvalidFilterOptionValue {
        /// The value, with non-printable characters masked
        value: String,
    },

    /// The `preset` option of LZMA1 or LZMA2 isn't a supported preset
    #[error("Unsupported LZMA1/LZMA2 preset: {preset}")]
    UnsupportedLzmaPreset {
        /// The value, with non-printable characters masked
        preset: String,
    },

    /// The `lc` and `lp` options of LZMA1 or LZMA2 add up to more than 4
    #[error("The sum of lc and lp must not exceed 4")]
    LcLpSumTooLarge,

    /// A filter option would add a fifth filter to the filter chain
    #[error("Maximum number of filters is four")]
    TooManyFilters,

    /// The filter chain string of `--filters` or `--filtersN` is invalid, which upstream
    /// reports with the string and a caret under the error (see [`Error::detail`])
    #[error("Error in --filters{}=FILTERS option:", filters_option_suffix(*.chain))]
    InvalidFilterChain {
        /// Number of the filter chain, where 0 is that of `--filters`
        chain: u32,
        /// The filter chain string, with non-printable characters masked
        filters: String,
        /// Position of the error in the original string in bytes
        position: usize,
        /// liblzma's description of the error
        message: String,
    },

    /// The filter chain used with the `.lzma` format isn't just LZMA1
    #[error("The .lzma format supports only the LZMA1 filter")]
    LzmaFormatRequiresLzma1,

    /// The filter chain used with the `.xz` format contains LZMA1
    #[error("LZMA1 cannot be used with the .xz format")]
    Lzma1InXzFormat,

    /// The encoder doesn't support the compression settings, such as a Block size too large
    /// for the multi-threaded encoder
    #[error("Unsupported filter chain or filter options")]
    UnsupportedCompressionSettings,

    /// The encoder failed to change to the filter chain of the next Block of `--block-list`,
    /// which ends processing at once like upstream `xz` (see [`Error::is_fatal`])
    #[error("Error changing to filter chain {chain}: {message}")]
    FilterChainChange {
        /// Number of the filter chain, where 0 is the default filter chain
        chain: u32,
        /// Error message from liblzma
        message: String,
    },

    /// The multi-threaded encoder can't determine its default Block size with a filter
    /// chain, because liblzma doesn't support the chain
    #[error("Unsupported options in filter chain {chain}")]
    UnsupportedChainOptions {
        /// Number of the filter chain, where 0 is the default filter chain
        chain: u32,
    },

    /// The memory usage limit is too low for the compression settings, or for the filter
    /// chain of raw decompression
    #[error("Memory usage limit is too low for the given filter setup.")]
    MemlimitTooLow {
        /// Memory usage of the encoder in bytes with the settings closest to the limit, or of
        /// the raw decoder
        required: u64,
        /// Memory usage limit in bytes
        limit: u64,
    },

    /// The memory usage limit for decompression was reached while decompressing
    #[error("Memory usage limit reached")]
    MemlimitExceeded {
        /// Memory usage of the decoder in bytes when the limit was reached
        required: u64,
        /// Memory usage limit in bytes
        limit: u64,
    },

    /// Failed to extract the information about a file for `--list`
    #[error("{message}")]
    FileInfoExtraction {
        /// Error message, worded like upstream's liblzma error messages
        message: String,
    },

    /// The file to list with `--list` is empty
    #[error("File is empty")]
    ListFileEmpty,

    /// The file to list with `--list` is smaller than a Stream Header and a Stream Footer
    #[error("Too small to be a valid .xz file")]
    ListFileTooSmall,

    /// A total of the files listed with `--list` would not fit in 64 bits, which ends the
    /// listing before the totals are written.
    #[error("Error: The total compressed or uncompressed size of the files is too large")]
    ListTotalsTooLarge,

    /// `--robot` is used in a mode other than `--list`.
    #[error("Compression and decompression with --robot are not supported yet.")]
    RobotModeUnsupported,

    /// `--format=raw` is used to compress or decompress files without `--suffix`, while
    /// the output is not written to stdout.
    #[error("With --format=raw, --suffix=.SUF is required unless writing to stdout")]
    RawFormatRequiresSuffix,

    /// `--format=lzip` is used to compress.
    #[error("Compression of lzip files (.lz) is not supported")]
    LzipCompressionUnsupported,

    /// `--list` is used with a file format other than `.xz`.
    #[error("--list works only on .xz files (--format=xz or --format=auto)")]
    ListFormatUnsupported {
        /// Whether the format is `.lzma`, for which `lzmainfo` is suggested instead
        lzma: bool,
    },

    /// List mode does not support reading from stdin.
    #[error("--list does not support reading from standard input")]
    ListModeStdinUnsupported,

    /// Standard input was named as an input file while the names of the input files are read
    /// from it (`--files` or `--files0` without `=FILE`).
    #[error("Cannot read data from standard input when reading filenames from standard input")]
    StdinUsedForFileList,

    /// Both `--files` and `--files0` are given, or one of them more than once.
    #[error("Only one file can be specified with '--files' or '--files0'.")]
    MultipleFileLists,

    /// Compressed data would be written to standard output, which is a terminal.
    #[error("Compressed data cannot be written to a terminal")]
    CompressedOutputToTerminal,

    /// Compressed data would be read from standard input, which is a terminal.
    #[error("Compressed data cannot be read from a terminal")]
    CompressedInputFromTerminal,

    /// Failed to write to stdout.
    #[error("Writing to standard output failed: {source}")]
    WriteOutput {
        /// Underlying I/O error.
        #[source]
        source: IoErrorNoCode,
    },

    /// Failed to read the data to compress, decompress or list
    #[error("Read error: {source}")]
    ReadInput {
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// Failed to seek in the input file to list with `--list`
    #[error("Error seeking the file: {source}")]
    SeekInput {
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// Failed to open the list of input file names given with `--files` or `--files0`,
    /// which is reported with the name given on the command line, with non-printable
    /// characters masked, like upstream `xz` does
    #[error("{}: {source}", mask_nonprint(path))]
    OpenFileList {
        /// Path of the list as given on the command line
        path: PathBuf,
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// Failed to read the list of input file names given with `--files` or `--files0`
    #[error("Error reading filenames: {source}")]
    ReadFileList {
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// The last name in the list of input file names given with `--files` or `--files0`
    /// is not terminated
    #[error("Unexpected end of input when reading filenames")]
    FileListUnterminated,

    /// The list of input file names given with `--files` contains a NUL byte
    #[error(
        "Null character found when reading filenames; maybe you meant to use '--files0' \
         instead of '--files'?"
    )]
    FileListNulCharacter,

    /// Failed to write the compressed or decompressed data to stdout, which is reported
    /// about `(stdout)` like upstream `xz` does
    #[error("Write error: {source}")]
    WriteCodedOutput {
        /// Underlying I/O error.
        #[source]
        source: IoErrorNoCode,
    },

    /// Failed to read the input, worded like upstream `xzdec` does
    #[error("Error reading input file: {source}")]
    XzdecReadInput {
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

    /// Failed to write the decompressed data to stdout, worded like upstream `xzdec` does
    #[error("Cannot write to standard output: {source}")]
    XzdecWriteOutput {
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },
}

impl Error {
    /// Returns the output file (or, for [`Error::OpenOutputDirectory`], its directory) this
    /// error is about, if it concerns the output rather than the input.
    ///
    /// Like upstream, [`Error::WriteCodedOutput`] and [`Error::SeekSparseOutput`] without a
    /// path are about `(stdout)`.
    pub fn output_path(&self) -> Option<&Path> {
        match self {
            Error::CreateOutput { path, .. }
            | Error::RemoveOutput { path, .. }
            | Error::OutputExists { path }
            | Error::DestinationNotRegularFile { path }
            | Error::OpenOutputDirectory { path, .. }
            | Error::WriteOutputFile { path, .. }
            | Error::SyncOutput { path, .. }
            | Error::SyncOutputDirectory { path, .. }
            | Error::CloseOutput { path, .. } => Some(path),
            Error::WriteCodedOutput { .. } => Some(Path::new("(stdout)")),
            Error::SeekSparseOutput { path, .. } => {
                Some(path.as_deref().unwrap_or(Path::new("(stdout)")))
            }
            _ => None,
        }
    }

    /// Returns `true` if this error is not about a particular input file, in which case it is
    /// reported without a filename like upstream `xz` does.
    pub fn is_file_independent(&self) -> bool {
        matches!(
            self,
            Error::EmptyFilename
                | Error::ListModeStdinUnsupported
                | Error::ListFormatUnsupported { .. }
                | Error::ListTotalsTooLarge
                | Error::RobotModeUnsupported
                | Error::StdinUsedForFileList
                | Error::MultipleFileLists
                | Error::OpenFileList { .. }
                | Error::RawFormatRequiresSuffix
                | Error::LzipCompressionUnsupported
                | Error::NotNonNegativeInteger { .. }
                | Error::InvalidMultiplierSuffix { .. }
                | Error::OptionValueOutOfRange { .. }
                | Error::InvalidBlockList { .. }
                | Error::BlockListSizeMissing { .. }
                | Error::BlockListZeroNotLast
                | Error::BlockListChainNotSpecified { .. }
                | Error::FlushTimeoutIncompatibleFilters { .. }
                | Error::FilterOptionsNotPairs { .. }
                | Error::InvalidFilterOptionName { .. }
                | Error::InvalidFilterOptionValue { .. }
                | Error::UnsupportedLzmaPreset { .. }
                | Error::LcLpSumTooLarge
                | Error::TooManyFilters
                | Error::InvalidFilterChain { .. }
                | Error::LzmaFormatRequiresLzma1
                | Error::Lzma1InXzFormat
                | Error::UnsupportedCompressionSettings
                | Error::UnsupportedChainOptions { .. }
                | Error::FilterChainChange { .. }
                | Error::MemlimitTooLow { .. }
                | Error::CompressedOutputToTerminal
                | Error::CompressedInputFromTerminal
                | Error::WriteOutput { .. }
                | Error::XzdecWriteOutput { .. }
        )
    }

    /// Returns `true` if this error ends processing at once, like upstream `xz` reports it
    /// with `message_fatal()`: no further files are processed, the incomplete output file is
    /// left in place, and the statistics of the progress indicator that follow other errors
    /// aren't shown.
    pub fn is_fatal(&self) -> bool {
        matches!(self, Error::FilterChainChange { .. })
    }

    /// Returns the additional lines upstream `xz` prints after the message of this error, if
    /// any.
    ///
    /// Like upstream, each line is printed with a message of its own.
    pub fn detail(&self) -> Vec<String> {
        match self {
            Error::MemlimitTooLow { required, limit }
            | Error::MemlimitExceeded { required, limit } => {
                vec![memory_needed_message(*required, *limit)]
            }
            Error::ListFormatUnsupported { lzma: true } => {
                vec!["Try 'lzmainfo' with .lzma files.".to_string()]
            }
            Error::InvalidMultiplierSuffix { .. } => {
                vec!["Valid suffixes are 'KiB' (2^10), 'MiB' (2^20), and 'GiB' (2^30).".to_string()]
            }
            Error::InvalidFilterChain {
                filters,
                position,
                message,
                ..
            } => vec![
                filters.clone(),
                format!("{:position$}^", ""),
                message.clone(),
            ],
            _ => Vec::new(),
        }
    }
}

/// Returns the message with which upstream `xz` reports that `required` bytes of memory are
/// needed with the memory usage limit `limit`, where `u64::MAX` means no limit.
///
/// Like upstream, both are rounded up to MiB, except that the limit is shown in bytes if it
/// is less than one MiB, so that a forgotten suffix is easy to notice.
pub(crate) fn memory_needed_message(required: u64, limit: u64) -> String {
    let required = format_int(round_up_to_mib(required));
    if limit == u64::MAX {
        return format!("{required} MiB of memory is required. The limiter is disabled.");
    }
    let limit = if limit < 1024 * 1024 {
        format!("{} B", format_int(limit))
    } else {
        format!("{} MiB", format_int(round_up_to_mib(limit)))
    };
    format!("{required} MiB of memory is required. The limit is {limit}.")
}

/// Returns the number that follows `--filters` in the name of the option that sets the filter
/// chain `chain`: none for the default chain 0.
fn filters_option_suffix(chain: u32) -> String {
    if chain == 0 {
        String::new()
    } else {
        chain.to_string()
    }
}

/// Specialized `Result` type for XZ CLI operations.
pub type Result<T> = std::result::Result<T, DiagnosticCause>;

/// Receives warnings as they are produced, so that they can be reported right away.
pub(crate) trait WarningSink {
    /// Receives `warning`.
    fn warn(&mut self, warning: Warning);

    /// Receives `warning`, produced while the data is processed once `position` has been
    /// processed, before which upstream `xz` shows the statistics of its progress indicator
    /// so far.
    fn warn_while_processing(&mut self, warning: Warning, _position: StreamSummary) {
        self.warn(warning);
    }
}

impl WarningSink for Vec<Warning> {
    fn warn(&mut self, warning: Warning) {
        self.push(warning);
    }
}

/// A failure to process a file, together with the warnings that upstream xz reports after
/// the error, such as failing to remove the incomplete output file.
#[derive(Debug)]
pub(crate) struct FileFailure {
    /// The error that made processing the file fail
    pub(crate) error: DiagnosticCause,
    /// Warnings to report after the error
    pub(crate) warnings: Vec<Warning>,
}

impl From<DiagnosticCause> for FileFailure {
    fn from(error: DiagnosticCause) -> Self {
        Self {
            error,
            warnings: Vec::new(),
        }
    }
}

/// This represents both "real" failures and warning/notice conditions.
#[derive(Debug, Error)]
pub enum DiagnosticCause {
    /// Warning/notice condition.
    #[error(transparent)]
    Warning(#[from] Warning),

    /// Real failure condition.
    #[error(transparent)]
    Error(#[from] Error),
}

impl DiagnosticCause {
    /// Returns the severity for this diagnostic.
    pub const fn severity(&self) -> Severity {
        match self {
            DiagnosticCause::Warning(_) => Severity::Warning,
            DiagnosticCause::Error(_) => Severity::Error,
        }
    }

    /// Returns a reference to the warning if this error represents a warning/notice.
    pub fn as_warning(&self) -> Option<&Warning> {
        match self {
            DiagnosticCause::Warning(w) => Some(w),
            DiagnosticCause::Error(_) => None,
        }
    }

    /// Returns the output file (or its directory) this diagnostic is about, if it concerns
    /// the output rather than the input. See [`Warning::output_path`] and
    /// [`Error::output_path`].
    pub fn output_path(&self) -> Option<&Path> {
        match self {
            DiagnosticCause::Warning(w) => w.output_path(),
            DiagnosticCause::Error(e) => e.output_path(),
        }
    }

    /// Returns a reference to the underlying "real" error, if any.
    pub fn as_error(&self) -> Option<&Error> {
        match self {
            DiagnosticCause::Warning(_) => None,
            DiagnosticCause::Error(e) => Some(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{DiagnosticCause, Error, Report, Warning};

    /// Test that the messages of the progress indicator are printed between the diagnostics
    /// in the order in which they were recorded, also when `-q` suppresses the warnings.
    #[test]
    fn progress_is_printed_between_diagnostics() {
        let mut report = Report::default();
        report.record_progress("a (1/3)".into());
        report.record(
            DiagnosticCause::from(Warning::UnsupportedCheck),
            "xz",
            Some(Path::new("a")),
        );
        report.record_progress("a: 1 B / 1 B = 1.000".into());
        report.record_progress("b: 1 B / 1 B = 1.000".into());
        report.record(
            DiagnosticCause::from(Error::ListFileEmpty),
            "xz",
            Some(Path::new("b")),
        );
        report.record_progress("b: 1 B / 1 B = 1.000".into());

        assert_eq!(
            report.stderr_messages(0),
            [
                "a (1/3)",
                "xz: a: Unsupported type of integrity check; not verifying file integrity",
                "a: 1 B / 1 B = 1.000",
                "b: 1 B / 1 B = 1.000",
                "xz: b: File is empty",
                "b: 1 B / 1 B = 1.000",
            ]
        );
        assert_eq!(
            report.stderr_messages(1),
            [
                "a (1/3)",
                "a: 1 B / 1 B = 1.000",
                "b: 1 B / 1 B = 1.000",
                "xz: b: File is empty",
                "b: 1 B / 1 B = 1.000",
            ]
        );
    }

    /// Test that, like upstream, which prints each additional line of a diagnostic with a
    /// message of its own, the statistics that the progress indicator shows before each line
    /// are printed between the lines, in the order in which they were recorded.
    #[test]
    fn progress_is_printed_between_lines_of_diagnostic() {
        let mut report = Report::default();
        let mut statistics = ["m: 1 B / 2 B = 0.500", "m: 1 B / 3 B = 0.333"].into_iter();
        report.record_with_progress(
            DiagnosticCause::from(Error::MemlimitExceeded {
                required: 3 << 20,
                limit: 2 << 20,
            }),
            "xz",
            Some(Path::new("m")),
            || statistics.next().map(str::to_string),
        );
        report.record_progress("m: 1 B / 4 B = 0.250".into());
        report.record_with_progress(
            DiagnosticCause::from(Error::ListFileEmpty),
            "xz",
            Some(Path::new("n")),
            || None,
        );

        assert_eq!(
            report.stderr_messages(0),
            [
                "m: 1 B / 2 B = 0.500",
                "xz: m: Memory usage limit reached",
                "m: 1 B / 3 B = 0.333",
                "xz: 3 MiB of memory is required. The limit is 2 MiB.",
                "m: 1 B / 4 B = 0.250",
                "xz: n: File is empty",
            ]
        );
        assert_eq!(
            report.stderr_messages(2),
            [
                "m: 1 B / 2 B = 0.500",
                "m: 1 B / 3 B = 0.333",
                "m: 1 B / 4 B = 0.250",
            ]
        );
    }

    /// Test that the statistics are printed only between the lines of a diagnostic that
    /// upstream prints with messages of their own, not within a file name that contains a
    /// newline, which is masked like upstream does.
    #[test]
    fn progress_is_not_printed_within_file_name() {
        let mut report = Report::default();
        let mut statistics = ["a: 1 B", "a: 2 B"].into_iter();
        report.record_with_progress(
            DiagnosticCause::from(Error::ListFileEmpty),
            "xz",
            Some(Path::new("a\nb")),
            || statistics.next().map(str::to_string),
        );

        assert_eq!(statistics.next(), Some("a: 2 B"));
        assert_eq!(
            report.stderr_messages(0),
            ["a: 1 B", "xz: a?b: File is empty"]
        );
    }

    /// Test that, like upstream, which keeps nothing of a message it has printed, a report
    /// that prints the diagnostics as they are recorded keeps none of them, so that its memory
    /// stays bounded with an endless list of files that fail, while the exit status still
    /// reflects them.
    #[test]
    fn printing_report_keeps_no_diagnostics() {
        // With `-qq`, the diagnostics are recorded without being printed by the test, which
        // also means that the progress indicator isn't called for them.
        let mut report = Report::printing_to_stderr(2);
        for _ in 0..1000 {
            report.record(
                DiagnosticCause::from(Warning::UnsupportedCheck),
                "xz",
                Some(Path::new("a")),
            );
            report.record_with_progress(
                DiagnosticCause::from(Error::ListFileEmpty),
                "xz",
                Some(Path::new("b")),
                || Some("b: 1 B".into()),
            );
        }

        assert!(report.diagnostics.is_empty());
        assert_eq!(report.status.code(), 1);
    }

    /// Test that, like upstream, a report that prints the messages of the progress indicator
    /// as they are recorded keeps none of them, so that its memory stays bounded with `-v` and
    /// an endless list of files.
    #[test]
    fn printing_report_keeps_no_progress() {
        // The message is printed, as an empty line, to the stderr of the test, which the test
        // harness doesn't capture.
        let mut report = Report::printing_to_stderr(0);
        report.record_progress(String::new());

        assert!(report.progress.is_empty());
        assert_eq!(report.status.code(), 0);
    }

    /// Test that, like upstream on Windows, refusing to write to a device that the output
    /// file turned out to be is reported about the output file as an error.
    #[test]
    fn destination_not_regular_file_is_reported_about_output_file() {
        let mut report = Report::default();
        report.record(
            DiagnosticCause::from(Error::DestinationNotRegularFile { path: "nul".into() }),
            "xz",
            Some(Path::new("nul.xz")),
        );

        assert_eq!(
            report.stderr_messages(0),
            ["xz: nul: Destination is not a regular file"]
        );
        assert_eq!(report.status.code(), 1);
    }
}
