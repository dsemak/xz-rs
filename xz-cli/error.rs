//! Error types for XZ CLI operations.

use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::utils::bytes::round_up_to_mib;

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
    /// All per-file and invocation-level diagnostics encountered.
    pub diagnostics: Vec<Diagnostic>,
}

impl Report {
    /// Records a diagnostic and updates aggregated status.
    pub fn record(&mut self, cause: DiagnosticCause, program: &str, file: Option<&Path>) {
        self.status.observe_cli_error(&cause);
        self.diagnostics.push(Diagnostic::new(cause, program, file));
    }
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
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let error = self.cause.as_error();
        if error.is_some_and(Error::is_file_independent) {
            write!(f, "{}: {}", self.program, self.cause)?;
        } else {
            match self.file.as_deref() {
                Some(file) => write!(f, "{}: {}: {}", self.program, file.display(), self.cause)?,
                None => write!(f, "{}: (stdin): {}", self.program, self.cause)?,
            }
        }
        match error.and_then(Error::detail) {
            Some(detail) => write!(f, "\n{}: {detail}", self.program),
            None => Ok(()),
        }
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
/// otherwise returns a formatted message suitable for stderr, which has a second line if
/// upstream prints one (see [`Error::detail`]).
pub fn format_diagnostic_for_stderr(quiet: u8, diagnostic: &Diagnostic) -> Option<String> {
    if quiet >= 2 || quiet >= 1 && diagnostic.cause.severity() == Severity::Warning {
        return None;
    }

    Some(diagnostic.to_string())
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
/// prefixed with the program name and followed by the additional line of [`Error::detail`],
/// if any.
///
/// # Parameters
///
/// - `program`: Program name to prefix the lines with.
/// - `err`: Error found in the command line arguments.
pub fn format_option_error(program: &str, err: &(dyn std::error::Error + 'static)) -> String {
    match err.downcast_ref::<Error>().and_then(Error::detail) {
        Some(detail) => format!("{program}: {err}\n{program}: {detail}"),
        None => format!("{program}: {err}"),
    }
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
        /// The suffix that already exists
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
        /// The rejected suffix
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

    /// Buffered data could not be written to the output file
    #[error("Write error: {source}")]
    WriteOutputFile {
        /// Path to the output file
        path: PathBuf,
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
        /// The value without leading blanks (and the `%` of a percentage)
        value: String,
    },

    /// The value of a numeric option has a suffix other than those of KiB, MiB and GiB
    #[error("{suffix}: Invalid multiplier suffix")]
    InvalidMultiplierSuffix {
        /// The suffix following the digits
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
        /// The value of the option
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
    #[error("Filter chain 0 is incompatible with --flush-timeout")]
    FlushTimeoutIncompatibleFilters,

    /// The encoder doesn't support the compression settings, such as a Block size too large
    /// for the multi-threaded encoder
    #[error("Unsupported filter chain or filter options")]
    UnsupportedCompressionSettings,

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

    /// `--format=raw` is used to compress or decompress files without `--suffix`, while
    /// the output is not written to stdout.
    #[error("With --format=raw, --suffix=.SUF is required unless writing to stdout")]
    RawFormatRequiresSuffix,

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
    /// from it (`--files` or `--files0` without a file name or with `-`).
    #[error("Cannot read data from standard input when reading filenames from standard input")]
    StdinUsedForFileList,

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

    /// Failed to read the list of input file names given with `--files` or `--files0`
    #[error("Error reading filenames: {source}")]
    ReadFileList {
        /// Underlying I/O error
        #[source]
        source: IoErrorNoCode,
    },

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
    /// Like upstream, [`Error::WriteCodedOutput`] is about `(stdout)`.
    pub fn output_path(&self) -> Option<&Path> {
        match self {
            Error::CreateOutput { path, .. }
            | Error::RemoveOutput { path, .. }
            | Error::OutputExists { path }
            | Error::OpenOutputDirectory { path, .. }
            | Error::WriteOutputFile { path, .. }
            | Error::SyncOutput { path, .. }
            | Error::SyncOutputDirectory { path, .. }
            | Error::CloseOutput { path, .. } => Some(path),
            Error::WriteCodedOutput { .. } => Some(Path::new("(stdout)")),
            _ => None,
        }
    }

    /// Returns `true` if this error is not about a particular input file, in which case it is
    /// reported without a filename like upstream `xz` does.
    pub fn is_file_independent(&self) -> bool {
        matches!(
            self,
            Error::ListModeStdinUnsupported
                | Error::ListFormatUnsupported { .. }
                | Error::StdinUsedForFileList
                | Error::RawFormatRequiresSuffix
                | Error::NotNonNegativeInteger { .. }
                | Error::InvalidMultiplierSuffix { .. }
                | Error::OptionValueOutOfRange { .. }
                | Error::InvalidBlockList { .. }
                | Error::BlockListSizeMissing { .. }
                | Error::BlockListZeroNotLast
                | Error::BlockListChainNotSpecified { .. }
                | Error::FlushTimeoutIncompatibleFilters
                | Error::UnsupportedCompressionSettings
                | Error::MemlimitTooLow { .. }
                | Error::CompressedOutputToTerminal
                | Error::CompressedInputFromTerminal
                | Error::WriteOutput { .. }
                | Error::XzdecWriteOutput { .. }
        )
    }

    /// Returns the additional line upstream `xz` prints after the message of this error, if
    /// any.
    pub fn detail(&self) -> Option<String> {
        match self {
            Error::MemlimitTooLow { required, limit }
            | Error::MemlimitExceeded { required, limit } => {
                // Like upstream, the limit is shown in bytes if it is less than one MiB, so
                // that a forgotten suffix is easy to notice.
                let limit = if *limit < 1024 * 1024 {
                    format!("{limit} B")
                } else {
                    format!("{} MiB", round_up_to_mib(*limit))
                };
                Some(format!(
                    "{} MiB of memory is required. The limit is {limit}.",
                    round_up_to_mib(*required)
                ))
            }
            Error::ListFormatUnsupported { lzma: true } => {
                Some("Try 'lzmainfo' with .lzma files.".to_string())
            }
            Error::InvalidMultiplierSuffix { .. } => {
                Some("Valid suffixes are 'KiB' (2^10), 'MiB' (2^20), and 'GiB' (2^30).".to_string())
            }
            _ => None,
        }
    }
}

/// Specialized `Result` type for XZ CLI operations.
pub type Result<T> = std::result::Result<T, DiagnosticCause>;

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
