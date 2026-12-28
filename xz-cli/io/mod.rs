//! File I/O operations and path manipulation for XZ CLI.

use std::ffi::OsStr;
use std::fs::{File, FileTimes, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use xz_pipeline::config::DecodeMode;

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

/// Compressed-file suffixes and their replacements in decompressed file names.
const DECOMPRESSION_SUFFIXES: [(&str, &str); 5] = [
    (".xz", ""),
    (".txz", ".tar"),
    (".lzma", ""),
    (".tlz", ".tar"),
    (".lz", ""),
];

/// Returns the suffixes of `format`. Inputs that already have one are skipped when
/// compressing, and the first one is appended unless `--suffix` is given.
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

/// Validates a `--suffix` value: it must be non-empty and contain no directory separator.
/// Non-UTF-8 bytes are allowed.
///
/// # Errors
///
/// Returns [`Error::InvalidSuffix`], with non-printable characters masked.
pub fn validate_suffix(suffix: &OsStr) -> std::result::Result<(), Error> {
    // ASCII bytes in the encoded form always stand for themselves, so a byte scan is exact.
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

/// Returns the output file name for `input`.
///
/// Compressing appends the format's suffix or `suffix` verbatim (no dot is added).
/// Decompressing strips a known suffix (not for raw data) or `suffix`, turning `.txz` and
/// `.tlz` into `.tar`. A name that is only a suffix doesn't count as having it. Suffixes are
/// case-sensitive except on Windows.
///
/// # Errors
///
/// Decompressing: the suffix is unknown. Compressing: the name already has the suffix, raw
/// data has no `--suffix`, or the path has no file name.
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
        OperationMode::Test | OperationMode::List => Ok(PathBuf::new()),
    }
}

/// Returns the compressed file name for `input`.
///
/// An input with either the format's suffix or `suffix` is refused, whichever one would be
/// appended.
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

    // Raw data has no built-in suffixes.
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

/// Returns `name` without `suffix` if it ends with it and is longer than it.
///
/// Bytes are compared, ignoring ASCII case on Windows only.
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

/// Returns a buffered stdin reader that tolerates non-blocking mode (see [`NonblockingMode`])
/// and fails once an aborting signal is caught.
pub(crate) fn open_stdin() -> Box<dyn io::Read> {
    Box::new(io::BufReader::with_capacity(
        DEFAULT_BUFFER_SIZE,
        AbortOnSignal::nonblocking(stdin()),
    ))
}

/// Returns an unbuffered stdin reader.
///
/// Reading the descriptor directly, unlike [`io::Stdin`], fails if stdin was closed at
/// startup (see [`crate::utils::std_streams`]).
#[cfg(unix)]
pub(crate) fn stdin() -> RawStdio {
    RawStdio(libc::STDIN_FILENO)
}

/// Returns a reader of standard input.
#[cfg(not(unix))]
pub(crate) fn stdin() -> io::Stdin {
    io::stdin()
}

/// Keeps stdin or stdout in non-blocking mode until dropped, so a blocked read or write can't
/// hide an aborting signal (see [`AbortOnSignal::nonblocking`]).
///
/// If the mode can't be changed the descriptor is used as is; on non-Unix this does nothing.
/// It also does nothing without signal handlers, so a fatal signal can't leave the shared
/// open file description non-blocking (`xzdec` uses blocking I/O for the same reason).
pub(crate) struct NonblockingMode {
    /// The descriptor and its original status flags, if they could be read
    #[cfg(unix)]
    flags: Option<(libc::c_int, libc::c_int)>,
    /// Whether the flags were changed and must be restored on drop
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

    /// Puts `fd` into non-blocking mode unless it already is or there are no signal handlers.
    ///
    /// If the flags can't be read (`fd` isn't open), `fd` is left as is. XZ Utils would skip
    /// the file instead; the later read or write fails anyway.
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

    /// Prepares a regular-file stdout of `size` bytes for sparse output.
    ///
    /// `O_APPEND` prevents seeking over holes, so it is cleared until drop and the position
    /// moved to the end, where appending would have written. Without `O_APPEND` the position
    /// must already be at the end, or seeking would leave old data where zeros belong.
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
        // Restoring flags read from a still-open descriptor can't fail.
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

/// A writer of sparse output to standard output; never created on non-Unix platforms.
#[cfg(not(unix))]
pub(crate) type SparseStdout = SparseFileWriter<File>;

/// Returns a sparse writer for stdout if it is a regular file that can take sparse output
/// (see [`NonblockingMode::prepare_sparse`]). `mode` is the non-blocking state of stdout.
///
/// As with [`open_output`], writing fails once an aborting signal is caught.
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

/// Returns `None`: sparse stdout isn't supported on non-Unix platforms.
#[cfg(not(unix))]
pub(crate) fn open_sparse_stdout(_mode: &mut NonblockingMode) -> Option<SparseStdout> {
    None
}

/// Returns a buffered reader of `file` (from [`open_source_file`]) or of stdin if `None`.
///
/// Reading fails once an aborting signal is caught. When compressing with `--flush-timeout`
/// on Unix, reads also time out so pending output gets flushed (see
/// [`flush_timeout::FlushTimeoutReader`]).
///
/// # Errors
///
/// Returns an error if stdin can't be duplicated for timed reads.
pub(crate) fn input_reader(file: Option<File>, config: &CliConfig) -> Result<Box<dyn io::Read>> {
    #[cfg(unix)]
    if let Some(timeout) = config
        .flush_timeout
        .filter(|_| config.mode == OperationMode::Compress)
    {
        use std::os::fd::AsFd;

        // Bypass the stdin buffer so polling for input can't miss already buffered data.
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

/// Opens a named input file, skipping the inputs xz skips.
///
/// - Empty names are refused first.
/// - Symlinks are followed only with stdout output, `--force` or `--keep` (always on non-Unix).
/// - Directories are skipped.
/// - With file output and in `--list` mode only regular files are accepted; without
///   `--force`/`--keep`, setuid/setgid/sticky files and files with several hard links are
///   skipped too.
/// - `--list` implies `--force`.
///
/// The file is opened non-blocking so a FIFO without a writer can't hang the open, and checks
/// use the opened file's metadata to avoid races. An accepted special file is then reopened
/// blocking so reads wait for a writer instead of seeing EOF.
///
/// # Errors
///
/// [`Error::EmptyFilename`], a [`Warning`] for skipped inputs, or an open error.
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

/// Like [`open_input_file`], but an accepted special file stays non-blocking and this waits
/// until it is readable, so a FIFO waits for a writer instead of seeing EOF.
///
/// Read the file through [`AbortOnSignal::nonblocking`]. The wait gives up once an aborting
/// signal is caught, including one caught just before it starts.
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

/// Returns `(to_stdout, force, follow_symlinks)` for opening inputs.
///
/// `--test` counts as writing to stdout; `--list` doesn't but implies `--force`. Symlinks are
/// followed if either flag is set or with `--keep`.
fn input_file_policy(config: &CliConfig) -> (bool, bool, bool) {
    let list = config.mode == OperationMode::List;
    let to_stdout =
        !list && (config.stdout || matches!(config.mode, OperationMode::Test | OperationMode::Cat));
    let force = list || config.force;
    (to_stdout, force, to_stdout || force || config.keep)
}

/// Opens a named input file non-blocking, applies the skip rules of [`open_input_file`], and
/// returns it with its metadata.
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

        // `mode_t` is narrower than `u32` on macOS, but not on Linux.
        #[allow(clippy::useless_conversion)]
        let (set_id, sticky) = (
            u32::from(libc::S_ISUID | libc::S_ISGID),
            u32::from(libc::S_ISVTX),
        );

        if regular_files_only && !force && !config.keep {
            let mode = metadata.mode();
            if mode & set_id != 0 {
                return Err(DiagnosticCause::from(Warning::SetuidOrSetgid));
            }
            if mode & sticky != 0 {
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
            // ELOOP may also come from a loop in the directory part, so confirm it with lstat().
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

/// The errno `open()` returns for `O_NOFOLLOW` on a final symlink, and whether it is ambiguous:
/// EMLINK on FreeBSD/DragonFly, EFTYPE on NetBSD, ELOOP (also used for directory loops)
/// elsewhere.
#[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
const NOFOLLOW_SYMLINK_ERRNO: (libc::c_int, bool) = (libc::EMLINK, false);
#[cfg(target_os = "netbsd")]
const NOFOLLOW_SYMLINK_ERRNO: (libc::c_int, bool) = (libc::EFTYPE, false);
#[cfg(all(
    unix,
    not(any(target_os = "freebsd", target_os = "dragonfly", target_os = "netbsd"))
))]
const NOFOLLOW_SYMLINK_ERRNO: (libc::c_int, bool) = (libc::ELOOP, true);

/// Opens `path` read-only with extra `open()` `flags`.
///
/// Unlike [`OpenOptions::open`], `EINTR` is retried only until an aborting signal is caught,
/// so waiting for a FIFO writer can't block such a signal forever.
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

/// Opens `path` for reading. Without `O_NOFOLLOW`, symlinks are always followed.
///
/// Windows denies access to a directory instead of opening it, so that is checked here.
#[cfg(not(unix))]
fn open_input_nofollow(path: &Path, _follow_symlinks: bool, _nonblocking: bool) -> Result<File> {
    File::open(path).map_err(|source| {
        if path.is_dir() {
            DiagnosticCause::from(Warning::Directory)
        } else {
            DiagnosticCause::from(Error::OpenInput {
                source: IoErrorNoCode::new(source),
            })
        }
    })
}

/// Opens `path` for writing, or stdout if `path` is `None` or empty or `--stdout` is set.
///
/// The writer is unbuffered so the progress indicator never counts data a write error would
/// lose ([`io::Stdout`] on non-Unix still line-buffers). Stdout may be non-blocking (see
/// `NonblockingMode`) and fails once an aborting signal is caught.
///
/// # Errors
///
/// Returns an error if the file exists without `--force` or can't be created.
pub fn open_output(path: Option<&Path>, config: &CliConfig) -> Result<Box<dyn io::Write>> {
    match path.filter(|path| !config.stdout && !path.as_os_str().is_empty()) {
        Some(path) => Ok(Box::new(open_output_file(path, config)?)),
        None => Ok(Box::new(AbortOnSignal::nonblocking(stdout()))),
    }
}

/// Writes `data` to stdout and flushes it, e.g. for `--filters-help`.
///
/// Unlike [`io::stdout`], this fails with `EBADF` if stdout was closed at startup (see
/// `crate::utils::std_streams`).
///
/// # Errors
///
/// Returns the error of writing to standard output.
pub fn write_stdout(data: &[u8]) -> io::Result<()> {
    let mut stdout = stdout();
    io::Write::write_all(&mut stdout, data)?;
    io::Write::flush(&mut stdout)
}

/// Writes `data` to stdout the way the wrapper scripts do with `printf ... || exit 2`.
///
/// A failure is reported as the shell running `script_path` (`$0`) would (see
/// [`script_write_failed`]).
///
/// # Returns
///
/// `0` on success, otherwise the command's exit status (see [`script_write_error_status`]).
pub fn script_write_stdout(script_path: &OsStr, data: &[u8]) -> i32 {
    match write_stdout(data) {
        Ok(()) => 0,
        Err(err) => script_write_failed(script_path, "printf", err),
    }
}

/// Handles a stdout write failure of shell builtin `command` (`printf`, `echo`) in the script
/// at `script_path`. Unless `SIGPIPE` would kill the command, the error is printed as the shell
/// would (see [`print_script_write_error`]).
///
/// # Returns
///
/// The command's exit status (see [`script_write_error_status`]).
pub fn script_write_failed(script_path: &OsStr, command: &str, err: io::Error) -> i32 {
    let status = script_write_error_status(&err);
    if status == 2 {
        print_script_write_error(script_path, command, err);
    }
    status
}

/// Prints a shell-style write error such as `$0: printf: write error: Bad file descriptor`
/// (without the line number bash adds).
pub fn print_script_write_error(script_path: &OsStr, command: &str, err: io::Error) {
    print_message(&format!(
        "{}: {command}: write error: {}",
        script_path.to_string_lossy(),
        IoErrorNoCode::new(err)
    ));
}

/// Returns an unbuffered stdout writer.
///
/// Unlike [`io::Stdout`], it fails if stdout was closed at startup (see
/// [`crate::utils::std_streams`]), and it doesn't buffer a partial line and retry it on
/// `EINTR`, which would keep a signal from aborting a write to a full pipe.
#[cfg(unix)]
pub(crate) fn stdout() -> RawStdio {
    RawStdio(libc::STDOUT_FILENO)
}

/// Returns a writer for standard output.
#[cfg(not(unix))]
pub(crate) fn stdout() -> io::Stdout {
    io::stdout()
}

/// Set when [`write_stderr`] fails; checked at exit like a stdio error indicator.
static STDERR_FAILED: AtomicBool = AtomicBool::new(false);

/// Writes `data` to stderr, recording a failure for [`stderr_failed`] instead of returning it.
///
/// On Unix, unlike [`io::Stderr`], this fails if stderr was closed at startup (see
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

/// Prints `message` and a newline to stderr with [`write_stderr`], as two separate writes
/// like xz's unbuffered `stderr` does.
pub(crate) fn print_message(message: &str) {
    write_stderr(message.as_bytes());
    write_stderr(b"\n");
}

/// Returns `true` if [`write_stderr`] has failed, which makes the exit status an error.
pub(crate) fn stderr_failed() -> bool {
    STDERR_FAILED.load(Ordering::Relaxed)
}

/// Reads or writes a standard stream's file descriptor without buffering or retrying.
#[cfg(unix)]
pub(crate) struct RawStdio(libc::c_int);

/// Largest length passed to one `read()`/`write()`; some platforms reject more than
/// `c_int::MAX`, as std also accounts for.
#[cfg(unix)]
const MAX_RW_LEN: usize = libc::c_int::MAX.unsigned_abs() as usize;

#[cfg(unix)]
impl std::os::fd::AsRawFd for RawStdio {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.0
    }
}

#[cfg(unix)]
impl io::Read for RawStdio {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(MAX_RW_LEN);
        // SAFETY: `buf` is valid for writing `len` bytes.
        let read = unsafe { libc::read(self.0, buf.as_mut_ptr().cast(), len) };
        usize::try_from(read).map_err(|_| io::Error::last_os_error())
    }
}

#[cfg(unix)]
impl io::Write for RawStdio {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = buf.len().min(MAX_RW_LEN);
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

/// Creates the output file at `path` as a [`File`].
///
/// `--force` unlinks an existing file first; creation is always exclusive, so an existing
/// symlink is never followed and a hard link (maybe to the input) is never truncated. On Unix
/// the mode is `0600` until [`copy_attributes`] copies the input's permissions. On Windows,
/// exclusive creation still opens devices like `nul`, so those are refused.
///
/// # Errors
///
/// Returns an error if the file exists without `--force`, can't be removed or created, or is a
/// device on Windows.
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

/// Returns `true` if `file` is a character device (such as `nul` or `con`) or a pipe.
///
/// An unknown type, also returned when `GetFileType()` fails, is accepted; a file opened by
/// name always has a known type in practice.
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

/// Copies owner, group, permissions and timestamps from the input to `dest`. Call it after all
/// data has been written.
///
/// - A failure to copy the owner is reported only as root; for others it is expected.
/// - If the group can't be copied, group and other bits are limited to their intersection so
///   no one gains access they didn't have to the input.
/// - Setuid, setgid and sticky bits are never copied.
/// - Timestamps are copied at full precision; failures are ignored.
///
/// On non-Unix platforms only timestamps are copied.
///
/// # Parameters
///
/// * `src` - Input metadata taken when it was opened
/// * `dest_path` - Output path, used in warnings
///
/// # Returns
///
/// Warnings about attributes that couldn't be copied.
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
    // Timestamps are best-effort; xz ignores failures here too.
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

    // With BSD semantics the new file may get a group the user isn't in. Skip fchown() when
    // the group already matches, since e.g. OpenBSD would reject it; try it if unknown.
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

/// Returns the output permission bits for input mode `src_mode`.
///
/// Special bits are dropped. If the group wasn't copied, group and other get the intersection
/// of their bits. The owner bits are kept as is; the owner could change them on the input
/// anyway.
#[cfg(unix)]
fn output_mode(src_mode: u32, group_copied: bool) -> u32 {
    if group_copied {
        src_mode & 0o777
    } else {
        let shared = ((src_mode & 0o070) >> 3) & (src_mode & 0o007);
        (src_mode & 0o700) | (shared << 3) | shared
    }
}
