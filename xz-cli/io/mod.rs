//! File I/O operations and path manipulation for XZ CLI.

use std::ffi::OsStr;
use std::fs::{File, FileTimes, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use xz_core::config::DecodeMode;

use crate::config::{CliConfig, OperationMode, DEFAULT_BUFFER_SIZE};
use crate::error::{DiagnosticCause, Error, IoErrorNoCode, Result, Warning};
use crate::signals::{script_write_error_status, AbortOnSignal};
use crate::utils::nonprint::mask_nonprint;

mod buffered_stdout;
#[cfg(unix)]
mod flush_timeout;
mod output_file;
mod sparse_writer;

pub use buffered_stdout::BufferedStdout;
pub(crate) use output_file::{FileIdentity, OutputFile};
pub(crate) use sparse_writer::{SeekError, SparseFileWriter};

#[cfg(test)]
mod tests;

/// Suffixes of compressed files and the suffixes that replace them in the names of the
/// decompressed files, like in upstream xz.
const DECOMPRESSION_SUFFIXES: [(&str, &str); 5] = [
    (".xz", ""),
    (".txz", ".tar"),
    (".lzma", ""),
    (".tlz", ".tar"),
    (".lz", ""),
];

/// Returns the suffixes of files compressed into `format`, which are rejected when
/// compressing. The first one is appended to the names of compressed files unless a custom
/// suffix is given.
fn compression_suffixes(format: DecodeMode) -> &'static [&'static str] {
    match format {
        DecodeMode::Auto | DecodeMode::Xz => &[".xz", ".txz"],
        DecodeMode::Lzma => &[".lzma", ".tlz"],
        // Compression into lzip is refused before any file is processed.
        DecodeMode::Lzip => &[],
        // Raw data requires a custom suffix.
        DecodeMode::Raw => &[],
    }
}

/// Validates a `--suffix` value.
///
/// Like upstream xz, an empty suffix (output name equal to the input name) and a suffix
/// containing a directory separator (output in another directory) are rejected. Like
/// upstream, which uses the bytes of the suffix as they are, a suffix that isn't valid
/// UTF-8 is accepted.
///
/// # Errors
///
/// Returns [`Error::InvalidSuffix`] if the suffix is rejected, which is reported with
/// non-printable characters masked like upstream does.
pub fn validate_suffix(suffix: &OsStr) -> std::result::Result<(), Error> {
    // The bytes of ASCII characters stand only for those characters in the encoded bytes.
    let has_separator = suffix
        .as_encoded_bytes()
        .iter()
        .any(|&byte| std::path::is_separator(char::from(byte)) || (cfg!(windows) && byte == b':'));
    if suffix.is_empty() || has_separator {
        return Err(Error::InvalidSuffix {
            suffix: mask_nonprint(suffix),
        });
    }
    Ok(())
}

/// Generates an output filename based on input path and operation mode.
///
/// Mirrors `suffix_get_dest_name()` from upstream xz. When compressing, the suffix of
/// `format` or the custom `suffix` is appended to the name as it is (no dot is added).
/// When decompressing, the suffixes of all formats (except for raw data) and then the custom
/// `suffix` are recognized: `.txz` and `.tlz` are replaced with `.tar` and the other suffixes
/// are removed. A name consisting of the suffix only has no suffix. Suffixes are compared
/// case-sensitively, except on Windows.
///
/// # Parameters
///
/// * `input` - The input file path
/// * `mode` - The operation mode
/// * `suffix` - Optional custom suffix (e.g., ".myext")
/// * `format` - The file format selected with `--format`
///
/// # Returns
///
/// The generated output path.
///
/// # Errors
///
/// Returns an error in these cases:
///
/// - Decompression mode: Input file lacks a recognized compression suffix
/// - Compression mode: File already has a format-specific or custom suffix
/// - Compression mode: Raw data is compressed without a custom suffix
/// - Compression mode: The input path has no file name
pub fn generate_output_filename(
    input: &Path,
    mode: OperationMode,
    suffix: Option<&OsStr>,
    format: DecodeMode,
) -> Result<PathBuf> {
    match mode {
        OperationMode::Compress => compressed_name(input, suffix, format),
        OperationMode::Decompress | OperationMode::Cat => uncompressed_name(input, suffix, format)
            .ok_or_else(|| {
                DiagnosticCause::from(Warning::InvalidExtension {
                    path: input.to_path_buf(),
                })
            }),
        // No output file for test mode or list mode
        OperationMode::Test | OperationMode::List => Ok(PathBuf::new()),
    }
}

/// Returns the name of the file into which `input` is compressed.
///
/// Like upstream, files that already have a suffix of `format` or the custom `suffix` are
/// refused, even when the other one is appended.
fn compressed_name(input: &Path, suffix: Option<&OsStr>, format: DecodeMode) -> Result<PathBuf> {
    let file_name = input.file_name().ok_or_else(|| {
        DiagnosticCause::from(Error::InvalidOutputFilename {
            path: input.to_path_buf(),
        })
    })?;

    let format_suffixes = compression_suffixes(format);
    if let Some(existing) = format_suffixes
        .iter()
        .map(OsStr::new)
        .chain(suffix)
        .find(|known| strip_name_suffix(file_name, known).is_some())
    {
        return Err(DiagnosticCause::from(Warning::AlreadyHasSuffix {
            path: input.to_path_buf(),
            suffix: mask_nonprint(existing),
        }));
    }

    let new_suffix = suffix
        .or_else(|| format_suffixes.first().map(OsStr::new))
        .ok_or_else(|| DiagnosticCause::from(Error::RawFormatRequiresSuffix))?;
    let mut new_name = file_name.to_os_string();
    new_name.push(new_suffix);
    Ok(input.with_file_name(new_name))
}

/// Returns the name of the file into which `input` is decompressed, or `None` if its suffix
/// is unknown.
fn uncompressed_name(input: &Path, suffix: Option<&OsStr>, format: DecodeMode) -> Option<PathBuf> {
    let file_name = input.file_name()?;

    // Like upstream, the built-in suffixes aren't recognized for raw data.
    let builtin = if format == DecodeMode::Raw {
        None
    } else {
        DECOMPRESSION_SUFFIXES
            .iter()
            .find_map(|&(compressed, uncompressed)| {
                strip_name_suffix(file_name, OsStr::new(compressed))
                    .map(|stem| (stem, uncompressed))
            })
    };
    let (stem, new_suffix) = builtin.or_else(|| {
        suffix
            .and_then(|suffix| strip_name_suffix(file_name, suffix))
            .map(|stem| (stem, ""))
    })?;

    let mut new_name = stem.to_os_string();
    new_name.push(new_suffix);
    Some(input.with_file_name(new_name))
}

/// Returns `name` without `suffix` if it ends with `suffix` and is longer than it, like
/// `test_suffix()` in upstream xz, which compares the bytes of the names.
///
/// Like upstream, the comparison ignores the case of ASCII letters on Windows only.
fn strip_name_suffix<'a>(name: &'a OsStr, suffix: &OsStr) -> Option<&'a OsStr> {
    let bytes = name.as_encoded_bytes();
    let suffix = suffix.as_encoded_bytes();
    let stem_len = bytes
        .len()
        .checked_sub(suffix.len())
        .filter(|&len| len > 0)?;
    let (stem, tail) = bytes.split_at(stem_len);
    let matches = if cfg!(windows) {
        tail.eq_ignore_ascii_case(suffix)
    } else {
        tail == suffix
    };
    if !matches {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(OsStr::from_bytes(stem))
    }
    #[cfg(not(unix))]
    {
        // SAFETY: `tail` is valid UTF-8, so `bytes` is split immediately before a valid
        // non-empty UTF-8 substring or at its end, which `from_encoded_bytes_unchecked`
        // permits. A suffix with an unpaired surrogate, which isn't valid UTF-8, is never
        // recognized.
        std::str::from_utf8(tail)
            .is_ok()
            .then(|| unsafe { OsStr::from_encoded_bytes_unchecked(stem) })
    }
}

/// Returns a buffered reader of stdin, which may be in non-blocking mode (see
/// [`NonblockingMode`]).
///
/// Reading fails once a signal that aborts the operation has been caught (see
/// [`crate::install_signal_handlers`]).
pub(crate) fn open_stdin() -> Box<dyn io::Read> {
    Box::new(io::BufReader::with_capacity(
        DEFAULT_BUFFER_SIZE,
        AbortOnSignal::nonblocking(stdin()),
    ))
}

/// Returns an unbuffered reader of standard input.
///
/// On Unix, this reads the file descriptor directly like upstream, which unlike
/// [`io::Stdin`] fails if standard input was closed when the program was started (see
/// [`crate::utils::std_streams`]).
#[cfg(unix)]
pub(crate) fn stdin() -> RawStdio {
    RawStdio(libc::STDIN_FILENO)
}

/// Returns a reader of standard input.
#[cfg(not(unix))]
pub(crate) fn stdin() -> io::Stdin {
    io::stdin()
}

/// Puts standard input or output into non-blocking mode until it is dropped, like upstream xz
/// does while it reads or writes them for a file, so that a signal that aborts the operation
/// isn't missed while reading or writing would block (see [`AbortOnSignal::nonblocking`]).
///
/// Like upstream, if the mode can't be changed, the file descriptor is used as it is, and
/// nothing is done on non-Unix platforms.
///
/// Nothing is done either if the signal handlers haven't been installed. Like upstream
/// `xzdec`, which uses blocking I/O, this keeps a signal that terminates the process before
/// this is dropped from leaving the shared open file description in non-blocking mode.
pub(crate) struct NonblockingMode {
    /// The file descriptor and the status flags it had, if they could be read
    #[cfg(unix)]
    flags: Option<(libc::c_int, libc::c_int)>,
    /// Whether the status flags have been changed, which restores them when this is dropped
    #[cfg(unix)]
    changed: bool,
}

impl NonblockingMode {
    /// Puts standard input into non-blocking mode.
    pub(crate) fn stdin() -> Self {
        #[cfg(unix)]
        {
            Self::enable(libc::STDIN_FILENO)
        }
        #[cfg(not(unix))]
        Self {}
    }

    /// Puts standard output into non-blocking mode.
    pub(crate) fn stdout() -> Self {
        #[cfg(unix)]
        {
            Self::enable(libc::STDOUT_FILENO)
        }
        #[cfg(not(unix))]
        Self {}
    }

    /// Puts `fd` into non-blocking mode unless it is in it already or the signal handlers
    /// haven't been installed.
    ///
    /// Upstream reports an error and skips the file if the status flags can't be read, which
    /// happens only if `fd` isn't open. Here, it is then read or written as it is.
    #[cfg(unix)]
    fn enable(fd: libc::c_int) -> Self {
        let flags = crate::signals::handlers_installed()
            // SAFETY: fcntl() with F_GETFL has no memory safety requirements.
            .then(|| unsafe { libc::fcntl(fd, libc::F_GETFL) })
            .filter(|&flags| flags != -1);
        let Some(flags) = flags else {
            return Self {
                flags: None,
                changed: false,
            };
        };
        // SAFETY: fcntl() with F_SETFL has no memory safety requirements.
        let changed = flags & libc::O_NONBLOCK == 0
            && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } != -1;
        Self {
            flags: Some((fd, flags)),
            changed,
        }
    }

    /// Prepares the file descriptor for writing sparse output at its current position, like
    /// upstream `xz` does for standard output that is a regular file of size `size`.
    ///
    /// Seeking over a hole is impossible with `O_APPEND`, so like upstream, the flag is
    /// turned off until this is dropped, and the position is moved to the end of the file,
    /// where writing would have appended the output. Without `O_APPEND`, sparse output is
    /// written only if the position is at the end of the file, since seeking over data that
    /// follows it would leave that data in the output instead of zeros.
    ///
    /// Returns `false` if sparse output can't be written.
    #[cfg(unix)]
    fn prepare_sparse(&mut self, size: u64) -> bool {
        let Some((fd, flags)) = self.flags else {
            return false;
        };
        let mut file = RawStdio(fd);

        if flags & libc::O_APPEND == 0 {
            return io::Seek::stream_position(&mut file).is_ok_and(|position| position == size);
        }

        if io::Seek::seek(&mut file, io::SeekFrom::End(0)).is_err() {
            return false;
        }
        let mut new_flags = flags & !libc::O_APPEND;
        if self.changed {
            new_flags |= libc::O_NONBLOCK;
        }
        // SAFETY: fcntl() with F_SETFL has no memory safety requirements.
        if unsafe { libc::fcntl(fd, libc::F_SETFL, new_flags) } == -1 {
            return false;
        }
        self.changed = true;
        true
    }
}

impl Drop for NonblockingMode {
    fn drop(&mut self) {
        // Upstream reports a failure to restore the status flags, but restoring the flags that
        // have been read from a file descriptor that is still open can't fail.
        #[cfg(unix)]
        if let (Some((fd, flags)), true) = (self.flags, self.changed) {
            // SAFETY: fcntl() with F_SETFL has no memory safety requirements.
            unsafe { libc::fcntl(fd, libc::F_SETFL, flags) };
        }
    }
}

/// A writer of sparse output to standard output (see [`open_sparse_stdout`]).
#[cfg(unix)]
pub(crate) type SparseStdout = SparseFileWriter<AbortOnSignal<RawStdio>>;

/// A writer of sparse output to standard output, which is never created on non-Unix
/// platforms (see [`open_sparse_stdout`]).
#[cfg(not(unix))]
pub(crate) type SparseStdout = SparseFileWriter<File>;

/// Returns a writer of sparse output to standard output, which `mode` has put into
/// non-blocking mode, if standard output is a regular file that it can be written to (see
/// [`NonblockingMode::prepare_sparse`]), like upstream `xz` writes decompressed data.
///
/// Like with [`open_output`], writing fails once a signal that aborts the operation has been
/// caught.
#[cfg(unix)]
pub(crate) fn open_sparse_stdout(mode: &mut NonblockingMode) -> Option<SparseStdout> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `stat` is valid for writes of a `struct stat`, which `fstat()` initializes if
    // it succeeds.
    if unsafe { libc::fstat(libc::STDOUT_FILENO, stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `fstat()` has succeeded.
    let stat = unsafe { stat.assume_init() };
    let size = u64::try_from(stat.st_size).ok()?;
    let regular = stat.st_mode & libc::S_IFMT == libc::S_IFREG;
    (regular && mode.prepare_sparse(size))
        .then(|| SparseFileWriter::new(AbortOnSignal::nonblocking(stdout())))
}

/// Returns `None`, since like upstream, sparse output isn't written to standard output on
/// non-Unix platforms.
#[cfg(not(unix))]
pub(crate) fn open_sparse_stdout(_mode: &mut NonblockingMode) -> Option<SparseStdout> {
    None
}

/// Returns a buffered reader of the input `file` opened with [`open_source_file`], or of
/// stdin if `None`, for processing it with `config`. Either may be in non-blocking mode.
///
/// Reading fails once a signal that aborts the operation has been caught (see
/// [`crate::install_signal_handlers`]). When compressing with `--flush-timeout`, reading also
/// times out like in upstream `xz`, so that the compressed data is flushed (see
/// [`flush_timeout::FlushTimeoutReader`]). Like in upstream, this isn't supported on
/// Windows.
///
/// # Errors
///
/// Returns an error if stdin cannot be duplicated for reading it with a timeout.
pub(crate) fn input_reader(file: Option<File>, config: &CliConfig) -> Result<Box<dyn io::Read>> {
    #[cfg(unix)]
    if let Some(timeout) = config
        .flush_timeout
        .filter(|_| config.mode == OperationMode::Compress)
    {
        use std::os::fd::AsFd;

        // Standard input is read directly instead of through its buffer, so that waiting for
        // more input doesn't miss input that has been buffered.
        let file = match file {
            Some(file) => file,
            None => File::from(io::stdin().as_fd().try_clone_to_owned().map_err(|source| {
                DiagnosticCause::from(Error::ReadInput {
                    source: IoErrorNoCode::new(source),
                })
            })?),
        };
        return Ok(Box::new(io::BufReader::with_capacity(
            DEFAULT_BUFFER_SIZE,
            AbortOnSignal::nonblocking(flush_timeout::FlushTimeoutReader::new(file, timeout)),
        )));
    }
    // Like in upstream, reading never times out elsewhere.
    #[cfg(not(unix))]
    let _ = config;

    Ok(match file {
        Some(file) => Box::new(io::BufReader::with_capacity(
            DEFAULT_BUFFER_SIZE,
            AbortOnSignal::nonblocking(file),
        )),
        None => open_stdin(),
    })
}

/// Opens a named input file, rejecting inputs that upstream xz skips.
///
/// Mirrors `io_open_src()` and `io_open_src_real()` from upstream xz:
///
/// - An empty name is refused before anything else.
/// - Symlinks are followed only when writing to stdout or with `--force`/`--keep`, except on
///   platforms other than Unix, where like upstream on Windows, they are always followed.
/// - Directories are always skipped.
/// - When the output goes to a file (not stdout, `--test` or `cat`) and in `--list` mode, only
///   regular files are accepted. Without `--force`/`--keep` files with the setuid, setgid or
///   sticky bit or more than one hard link are skipped as well.
/// - `--list` behaves as if `--force` was given.
///
/// The file is first opened non-blocking so that a FIFO without a writer is rejected instead of
/// blocking forever, and the checks use the metadata of the opened file to avoid races. A
/// special file that is accepted (e.g. a FIFO with `--stdout`) is then reopened blocking, so
/// that reading waits for a writer like upstream does instead of seeing an immediate EOF.
///
/// # Errors
///
/// Returns [`Error::EmptyFilename`] if `path` is empty, a [`Warning`] for skipped inputs and
/// an error if the file cannot be opened.
pub fn open_input_file(path: &Path, config: &CliConfig) -> Result<File> {
    let (file, metadata) = open_checked_input_file(path, config)?;

    #[cfg(unix)]
    if !metadata.is_file() {
        use std::os::unix::fs::MetadataExt;

        let (_, _, follow_symlinks) = input_file_policy(config);
        let reopened = open_input_nofollow(path, follow_symlinks, false)?;
        let same_file = reopened
            .metadata()
            .is_ok_and(|m| m.dev() == metadata.dev() && m.ino() == metadata.ino());
        if !same_file {
            return Err(DiagnosticCause::from(Error::OpenInput {
                source: IoErrorNoCode::new(io::Error::other(
                    "File was replaced while it was being opened",
                )),
            }));
        }
        return Ok(reopened);
    }
    #[cfg(not(unix))]
    let _ = metadata;

    Ok(file)
}

/// Opens a named input file of xz like [`open_input_file`], but like upstream
/// `io_open_src()`, a special file that is accepted stays in non-blocking mode, and once it
/// has been opened, this waits until it can be read, so that reading a FIFO waits for a
/// writer instead of seeing an immediate EOF.
///
/// The file must be read with [`AbortOnSignal::nonblocking`]. Like it, waiting gives up
/// once a signal that aborts the operation has been caught, also right before the wait
/// starts.
///
/// # Errors
///
/// Returns the errors of [`open_input_file`].
pub(crate) fn open_source_file(path: &Path, config: &CliConfig) -> Result<File> {
    let (file, metadata) = open_checked_input_file(path, config)?;

    #[cfg(unix)]
    if !metadata.is_file() {
        use std::os::fd::AsRawFd;

        loop {
            match crate::signals::wait_until_ready(file.as_raw_fd(), libc::POLLIN, -1) {
                Ok(_) => break,
                Err(source) if source.kind() == io::ErrorKind::Interrupted => {}
                Err(source) => {
                    return Err(DiagnosticCause::from(Error::OpenInput {
                        source: IoErrorNoCode::new(source),
                    }));
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = metadata;

    Ok(file)
}

/// Returns how named input files are opened with `config`, as `(to_stdout, force,
/// follow_symlinks)`: whether the output is written to stdout, whether `--force` applies, and
/// whether symlinks to input files are followed, which they are in either case or with
/// `--keep`.
///
/// Upstream treats `--test` as writing to stdout. `--list` never does, but behaves as if
/// `--force` was given.
fn input_file_policy(config: &CliConfig) -> (bool, bool, bool) {
    let list = config.mode == OperationMode::List;
    let to_stdout =
        !list && (config.stdout || matches!(config.mode, OperationMode::Test | OperationMode::Cat));
    let force = list || config.force;
    (to_stdout, force, to_stdout || force || config.keep)
}

/// Opens a named input file non-blocking for [`open_input_file`] and [`open_source_file`],
/// rejecting inputs that upstream xz skips, and returns it with its metadata.
///
/// # Errors
///
/// Returns the errors of [`open_input_file`].
fn open_checked_input_file(path: &Path, config: &CliConfig) -> Result<(File, Metadata)> {
    if path.as_os_str().is_empty() {
        return Err(DiagnosticCause::from(Error::EmptyFilename));
    }

    let (to_stdout, force, follow_symlinks) = input_file_policy(config);
    let regular_files_only = !to_stdout;

    let file = open_input_nofollow(path, follow_symlinks, true)?;
    let metadata = file.metadata().map_err(|source| {
        DiagnosticCause::from(Error::OpenInput {
            source: IoErrorNoCode::new(source),
        })
    })?;

    if metadata.is_dir() {
        return Err(DiagnosticCause::from(Warning::Directory));
    }
    if regular_files_only && !metadata.is_file() {
        return Err(DiagnosticCause::from(Warning::NotRegularFile));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if regular_files_only && !force && !config.keep {
            let mode = metadata.mode();
            if mode & u32::from(libc::S_ISUID | libc::S_ISGID) != 0 {
                return Err(DiagnosticCause::from(Warning::SetuidOrSetgid));
            }
            if mode & u32::from(libc::S_ISVTX) != 0 {
                return Err(DiagnosticCause::from(Warning::StickyBit));
            }
            if metadata.nlink() > 1 {
                return Err(DiagnosticCause::from(Warning::MultipleHardLinks));
            }
        }
    }

    Ok((file, metadata))
}

/// Opens `path` for reading, refusing to follow a final symlink unless `follow_symlinks` is set.
#[cfg(unix)]
fn open_input_nofollow(path: &Path, follow_symlinks: bool, nonblocking: bool) -> Result<File> {
    let mut flags = libc::O_NOCTTY;
    if nonblocking {
        flags |= libc::O_NONBLOCK;
    }
    if !follow_symlinks {
        flags |= libc::O_NOFOLLOW;
    }

    match open_read_only(path, flags) {
        Ok(file) => Ok(file),
        Err(source) => {
            // Like upstream, an errno that only O_NOFOLLOW causes is trusted, but ELOOP may also
            // come from a loop in the directory part, so then it is confirmed with lstat().
            let (nofollow_errno, ambiguous) = NOFOLLOW_SYMLINK_ERRNO;
            let is_symlink = !follow_symlinks
                && source.raw_os_error() == Some(nofollow_errno)
                && (!ambiguous
                    || std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()));
            if is_symlink {
                Err(DiagnosticCause::from(Warning::SymbolicLink))
            } else {
                Err(DiagnosticCause::from(Error::OpenInput {
                    source: IoErrorNoCode::new(source),
                }))
            }
        }
    }
}

/// The errno with which `open()` fails because of `O_NOFOLLOW` when the final component of the
/// path is a symlink, and whether it may also have other causes, as upstream xz expects it:
/// EMLINK on FreeBSD and DragonFly, EFTYPE on NetBSD and ELOOP, which a loop in the directory
/// part also causes, elsewhere.
#[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
const NOFOLLOW_SYMLINK_ERRNO: (libc::c_int, bool) = (libc::EMLINK, false);
#[cfg(target_os = "netbsd")]
const NOFOLLOW_SYMLINK_ERRNO: (libc::c_int, bool) = (libc::EFTYPE, false);
#[cfg(all(
    unix,
    not(any(target_os = "freebsd", target_os = "dragonfly", target_os = "netbsd"))
))]
const NOFOLLOW_SYMLINK_ERRNO: (libc::c_int, bool) = (libc::ELOOP, true);

/// Opens `path` read-only with the additional `open()` flags `flags`.
///
/// Unlike [`OpenOptions::open`], which retries an `open()` that was interrupted by a signal,
/// this gives up once a signal that aborts the operation has been caught, so that waiting for
/// a writer to open a FIFO doesn't block such a signal forever.
#[cfg(unix)]
fn open_read_only(path: &Path, flags: libc::c_int) -> io::Result<File> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;

    let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "file name contained an unexpected NUL byte",
        )
    })?;

    loop {
        // SAFETY: `path` is a valid NUL-terminated string. No mode is needed without O_CREAT.
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC | flags) };
        if fd >= 0 {
            // SAFETY: `fd` is a newly opened file descriptor that nothing else owns.
            return Ok(unsafe { File::from_raw_fd(fd) });
        }

        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
        if crate::signals::user_abort() {
            return Err(crate::signals::aborted_io_error());
        }
    }
}

/// Opens `path` for reading.
///
/// Like upstream xz on Windows, which has no `O_NOFOLLOW`, a symlink is always followed.
#[cfg(not(unix))]
fn open_input_nofollow(path: &Path, _follow_symlinks: bool, _nonblocking: bool) -> Result<File> {
    File::open(path).map_err(|source| {
        DiagnosticCause::from(Error::OpenInput {
            source: IoErrorNoCode::new(source),
        })
    })
}

/// Opens an output writer for the given path or stdout.
///
/// # Parameters
///
/// * `path` - Optional path to the output file. If `None`, writes to stdout
/// * `config` - CLI configuration controlling stdout mode and force overwrite
///
/// # Returns
///
/// A trait object implementing [`io::Write`] that wraps either:
///
/// - A file writer for file output
/// - A stdout writer for stdout output
///
/// Like upstream, neither buffers the output, so that the progress indicator counts no
/// output that a write error would lose (except on platforms other than Unix, where
/// [`io::Stdout`] keeps the data after the last newline written). Stdout may be in
/// non-blocking mode (see [`NonblockingMode`]), and writing to it fails once a signal that
/// aborts the operation has been caught (see [`crate::install_signal_handlers`]).
///
/// # Errors
///
/// Returns an error in the following cases:
///
/// - The output file already exists and `config.force` is `false`
/// - The file cannot be created due to permissions, disk space, etc.
pub fn open_output(path: Option<&Path>, config: &CliConfig) -> Result<Box<dyn io::Write>> {
    // Determine if we should write to stdout
    let use_stdout = config.stdout || path.is_none_or(|p| p.as_os_str().is_empty());

    if use_stdout {
        Ok(Box::new(AbortOnSignal::nonblocking(stdout())))
    } else if let Some(path) = path {
        Ok(Box::new(open_output_file(path, config)?))
    } else {
        // Fallback to stdout if no path is provided
        Ok(Box::new(AbortOnSignal::nonblocking(stdout())))
    }
}

/// Writes `data` to standard output and flushes it, like upstream writes the text of an
/// option such as `--filters-help`.
///
/// Unlike [`io::stdout`], this reports an error if standard output was closed when the
/// program was started (`EBADF`, see [`crate::utils::std_streams`]).
///
/// # Errors
///
/// Returns the error of writing to standard output.
pub fn write_stdout(data: &[u8]) -> io::Result<()> {
    let mut stdout = stdout();
    io::Write::write_all(&mut stdout, data)?;
    io::Write::flush(&mut stdout)
}

/// Writes `data` to standard output with [`write_stdout`], like the upstream scripts print
/// their own output with `printf ... || exit 2`.
///
/// A failure is reported like the shell running the script at `script_path` (`$0`) does (see
/// [`script_write_failed`]).
///
/// Returns `0` on success and otherwise the exit status of that command (see
/// [`script_write_error_status`]).
pub fn script_write_stdout(script_path: &OsStr, data: &[u8]) -> i32 {
    match write_stdout(data) {
        Ok(()) => 0,
        Err(err) => script_write_failed(script_path, "printf", err),
    }
}

/// Handles the failure `err` of the shell builtin `command` (such as `printf` or `echo`) of
/// the upstream script at `script_path` (`$0`) to write to standard output: unless `SIGPIPE`
/// terminates the command, it is reported like the shell does (see
/// [`print_script_write_error`]).
///
/// Returns the exit status of the command (see [`script_write_error_status`]).
pub fn script_write_failed(script_path: &OsStr, command: &str, err: io::Error) -> i32 {
    let status = script_write_error_status(&err);
    if status == 2 {
        print_script_write_error(script_path, command, err);
    }
    status
}

/// Reports that the shell builtin `command` of the upstream script at `script_path` (`$0`)
/// failed to write to standard output with `err`, like the shell does: `$0: printf: write
/// error: Bad file descriptor`, without the line number that bash puts after `$0`.
pub fn print_script_write_error(script_path: &OsStr, command: &str, err: io::Error) {
    print_message(&format!(
        "{}: {command}: write error: {}",
        script_path.to_string_lossy(),
        IoErrorNoCode::new(err)
    ));
}

/// Returns an unbuffered writer for standard output.
///
/// On Unix, this writes to the file descriptor directly like upstream, which unlike
/// [`io::Stdout`] fails if standard output was closed when the program was started (see
/// [`crate::utils::std_streams`]). [`io::Stdout`] also keeps the end of the data after the
/// last newline in a buffer of its own and retries writing it when interrupted, so a signal
/// could not abort writing that to a full pipe.
#[cfg(unix)]
pub(crate) fn stdout() -> RawStdio {
    RawStdio(libc::STDOUT_FILENO)
}

/// Returns a writer for standard output.
#[cfg(not(unix))]
pub(crate) fn stdout() -> io::Stdout {
    io::stdout()
}

/// Whether writing to standard error with [`write_stderr`] has failed, like the error
/// indicator of `stderr` that upstream `tuklib_exit()` checks.
static STDERR_FAILED: AtomicBool = AtomicBool::new(false);

/// Writes `data` to standard error, remembering a failure (see [`stderr_failed`]) instead
/// of reporting it, like upstream prints its messages.
///
/// On Unix, this writes to the file descriptor directly, which unlike [`io::Stderr`] fails
/// if standard error was closed when the program was started (see
/// [`crate::utils::std_streams`]).
pub(crate) fn write_stderr(data: &[u8]) {
    #[cfg(unix)]
    let result = io::Write::write_all(&mut RawStdio(libc::STDERR_FILENO), data);
    #[cfg(not(unix))]
    let result = io::Write::write_all(&mut io::stderr().lock(), data);
    if result.is_err() {
        STDERR_FAILED.store(true, Ordering::Relaxed);
    }
}

/// Prints the line `message` to standard error with [`write_stderr`].
///
/// Like upstream, which prints the newline with a call of its own to unbuffered `stderr`,
/// the message and the newline are written separately.
pub(crate) fn print_message(message: &str) {
    write_stderr(message.as_bytes());
    write_stderr(b"\n");
}

/// Returns `true` if writing to standard error with [`write_stderr`] has failed, which like
/// upstream `xz` makes the exit status an error.
pub(crate) fn stderr_failed() -> bool {
    STDERR_FAILED.load(Ordering::Relaxed)
}

/// Reads or writes a standard stream's file descriptor without buffering or retrying.
#[cfg(unix)]
pub(crate) struct RawStdio(libc::c_int);

#[cfg(unix)]
impl std::os::fd::AsRawFd for RawStdio {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.0
    }
}

#[cfg(unix)]
impl io::Read for RawStdio {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Like std, don't pass more than `c_int::MAX` bytes, which some platforms reject.
        let len = buf.len().min(libc::c_int::MAX.unsigned_abs() as usize);
        // SAFETY: `buf` is valid for writing `len` bytes.
        let read = unsafe { libc::read(self.0, buf.as_mut_ptr().cast(), len) };
        usize::try_from(read).map_err(|_| io::Error::last_os_error())
    }
}

#[cfg(unix)]
impl io::Write for RawStdio {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Like std, don't pass more than `c_int::MAX` bytes, which some platforms reject.
        let len = buf.len().min(libc::c_int::MAX.unsigned_abs() as usize);
        // SAFETY: `buf` is valid for reading `len` bytes.
        let written = unsafe { libc::write(self.0, buf.as_ptr().cast(), len) };
        usize::try_from(written).map_err(|_| io::Error::last_os_error())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
impl io::Seek for RawStdio {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        let (offset, whence) = match pos {
            io::SeekFrom::Start(offset) => (
                libc::off_t::try_from(offset).map_err(io::Error::other)?,
                libc::SEEK_SET,
            ),
            io::SeekFrom::Current(offset) => (
                libc::off_t::try_from(offset).map_err(io::Error::other)?,
                libc::SEEK_CUR,
            ),
            io::SeekFrom::End(offset) => (
                libc::off_t::try_from(offset).map_err(io::Error::other)?,
                libc::SEEK_END,
            ),
        };
        // SAFETY: lseek() has no memory safety requirements.
        let position = unsafe { libc::lseek(self.0, offset, whence) };
        u64::try_from(position).map_err(|_| io::Error::last_os_error())
    }
}

/// Opens an output file for writing, applying `--force` overwrite semantics.
///
/// This is a lower-level helper used when the caller needs to keep the output as a [`File`]
/// (e.g. to implement sparse output with `Seek`).
///
/// Like upstream xz, `--force` first unlinks an existing destination and the file is then
/// always created exclusively (`O_CREAT | O_EXCL`). An existing destination is therefore never
/// opened: a symlink is not followed and a hard link to another file (possibly the input) is
/// not truncated.
///
/// On Unix the file is created with mode `0600` so that other users cannot access the output
/// before the permissions of the input have been copied with [`copy_attributes`].
///
/// On Windows, creating a file exclusively still opens a device such as `nul` or `con`, so
/// like upstream, such an output file is closed again and refused.
///
/// # Errors
///
/// Returns an error if the file exists and overwrite isn't forced, if an existing file cannot
/// be removed, if creation fails, or on Windows, if the output file is a device.
pub fn open_output_file(path: &Path, config: &CliConfig) -> Result<File> {
    if config.force {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(source) if source.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(DiagnosticCause::from(Error::RemoveOutput {
                    path: path.to_path_buf(),
                    source: IoErrorNoCode::new(source),
                }));
            }
        }
    }

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.mode(0o600);
    }

    match options.open(path) {
        #[cfg(windows)]
        Ok(file) if is_device(&file) => {
            Err(DiagnosticCause::from(Error::DestinationNotRegularFile {
                path: path.to_path_buf(),
            }))
        }
        Ok(file) => Ok(file),
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {
            Err(DiagnosticCause::from(Error::OutputExists {
                path: path.to_path_buf(),
            }))
        }
        Err(source) => Err(DiagnosticCause::from(Error::CreateOutput {
            path: path.to_path_buf(),
            source: IoErrorNoCode::new(source),
        })),
    }
}

/// Returns whether `file` is a character device (such as `nul` or `con`) or a pipe.
///
/// Like `fstat()` of the Windows C runtime, which upstream xz uses to check that its output
/// file is a regular file, this asks `GetFileType()`. An unknown type, which that also returns
/// when it fails, is not refused, as upstream doesn't refuse the file when `fstat()` fails;
/// a file opened by name always has a known type in practice.
#[cfg(windows)]
fn is_device(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::raw::HANDLE;

    const FILE_TYPE_CHAR: u32 = 0x0002;
    const FILE_TYPE_PIPE: u32 = 0x0003;
    const FILE_TYPE_REMOTE: u32 = 0x8000;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileType(file: HANDLE) -> u32;
    }

    // SAFETY: The handle is owned by `file`, which stays open during the call.
    let file_type = unsafe { GetFileType(file.as_raw_handle()) } & !FILE_TYPE_REMOTE;
    matches!(file_type, FILE_TYPE_CHAR | FILE_TYPE_PIPE)
}

/// Copies the owner, group, permissions and timestamps of the input to the output file.
///
/// Mirrors `io_copy_attrs()` from upstream xz and must be called after all data has been
/// written to `dest`:
///
/// - Failing to copy the owner is reported only when running as root, because otherwise it
///   is expected to fail unless the input is owned by the current user anyway.
/// - If the group cannot be copied, the group and other permission bits are both limited to
///   the bits present in both of them, so that copying the permissions does not grant access
///   to users who could not access the input.
/// - The setuid, setgid and sticky bits are never copied.
/// - Access and modification times are copied with full precision; failures are ignored.
///
/// On non-Unix platforms only the timestamps are copied, like upstream does on Windows.
///
/// # Parameters
///
/// * `src` - Metadata of the input file, taken when it was opened
/// * `dest` - The output file
/// * `dest_path` - Path to the output file, used in warnings
///
/// # Returns
///
/// Warnings about attributes that could not be copied. They don't make the operation fail.
#[cfg_attr(not(unix), allow(unused_variables))]
pub(crate) fn copy_attributes(src: &Metadata, dest: &File, dest_path: &Path) -> Vec<Warning> {
    #[cfg(unix)]
    let warnings = copy_unix_permissions(src, dest, dest_path);
    #[cfg(not(unix))]
    let warnings = Vec::new();

    let mut times = FileTimes::new();
    if let Ok(accessed) = src.accessed() {
        times = times.set_accessed(accessed);
    }
    if let Ok(modified) = src.modified() {
        times = times.set_modified(modified);
    }
    // Like upstream, failing to set the timestamps is silently ignored.
    let _ = dest.set_times(times);

    warnings
}

/// Copies the owner, group and permission bits for [`copy_attributes`] and returns the
/// warnings about those that could not be copied.
#[cfg(unix)]
fn copy_unix_permissions(src: &Metadata, dest: &File, dest_path: &Path) -> Vec<Warning> {
    use std::os::unix::fs::{fchown, MetadataExt, PermissionsExt};

    let mut warnings = Vec::new();

    let reason = |source: io::Error| IoErrorNoCode::new(source).to_string();

    if let Err(source) = fchown(dest, Some(src.uid()), None) {
        // SAFETY: geteuid() has no preconditions and always succeeds.
        if unsafe { libc::geteuid() } == 0 {
            warnings.push(Warning::CannotSetOwner {
                path: dest_path.to_path_buf(),
                reason: reason(source),
            });
        }
    }

    // With BSD semantics the output may have been created with a group that the user is not
    // a member of. Nothing has to be done if it already matches the input (and e.g. OpenBSD
    // would reject the call), so skip fchown() in that case.
    // If the group of the output cannot be determined, fchown() is simply attempted.
    let dest_gid = dest.metadata().ok().map(|metadata| metadata.gid());
    let group_result = if dest_gid == Some(src.gid()) {
        Ok(())
    } else {
        fchown(dest, None, Some(src.gid()))
    };
    let group_copied = match group_result {
        Ok(()) => true,
        Err(source) => {
            warnings.push(Warning::CannotSetGroup {
                path: dest_path.to_path_buf(),
                reason: reason(source),
            });
            false
        }
    };

    let mode = output_mode(src.mode(), group_copied);
    if let Err(source) = dest.set_permissions(std::fs::Permissions::from_mode(mode)) {
        warnings.push(Warning::CannotSetPermissions {
            path: dest_path.to_path_buf(),
            reason: reason(source),
        });
    }

    warnings
}

/// Computes the permission bits of the output from the mode of the input.
///
/// The setuid, setgid and sticky bits are always dropped. If the group of the input could not
/// be copied, the group and other bits are both limited to the bits present in both of them,
/// so that 'group' is at least as strict as 'other' and vice versa. The owner may gain
/// permissions this way, but it could have changed them on the input anyway.
#[cfg(unix)]
fn output_mode(src_mode: u32, group_copied: bool) -> u32 {
    if group_copied {
        src_mode & 0o777
    } else {
        let shared = ((src_mode & 0o070) >> 3) & (src_mode & 0o007);
        (src_mode & 0o700) | (shared << 3) | shared
    }
}
