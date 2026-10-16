//! File I/O operations and path manipulation for XZ CLI.

use std::ffi::OsStr;
use std::fs::{File, FileTimes, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::config::{CliConfig, OperationMode, DEFAULT_BUFFER_SIZE, LZMA_EXTENSION, XZ_EXTENSION};
use crate::error::{DiagnosticCause, Error, IoErrorNoCode, Result, Warning};
use crate::signals::AbortOnSignal;

mod output_file;
mod sparse_writer;

pub(crate) use output_file::{FileIdentity, OutputFile};
pub(crate) use sparse_writer::SparseFileWriter;

#[cfg(test)]
mod tests;

/// Checks if a file path has a recognized compression extension.
///
/// Recognizes `.xz` and `.lzma` extensions (case-insensitive).
///
/// # Parameters
///
/// * `path` - The file path to check
///
/// # Returns
///
/// Returns `true` if the file has a `.xz` or `.lzma` extension, `false` otherwise.
pub fn has_compression_extension(path: &Path) -> bool {
    // Get the extension as a lowercase string, if present
    if let Some(ext) = path.extension().and_then(OsStr::to_str) {
        let ext = ext.to_ascii_lowercase();
        ext == XZ_EXTENSION || ext == LZMA_EXTENSION
    } else {
        false
    }
}

/// Returns the compression suffixes that are rejected when compressing a file.
///
/// Matches upstream xz: format-specific suffixes are always checked, even when
/// a custom `--suffix` is specified.
fn format_compression_suffixes(default_extension: &str) -> &'static [&'static str] {
    if default_extension == LZMA_EXTENSION {
        &[".lzma", ".tlz"]
    } else {
        &[".xz", ".txz"]
    }
}

/// Validates a `--suffix` value.
///
/// Like upstream xz, an empty suffix (output name equal to the input name) and a suffix
/// containing a directory separator (output in another directory) are rejected.
///
/// # Errors
///
/// Returns [`Error::InvalidSuffix`] if the suffix is rejected.
pub fn validate_suffix(suffix: &str) -> std::result::Result<(), Error> {
    let has_separator = suffix
        .chars()
        .any(|c| std::path::is_separator(c) || (cfg!(windows) && c == ':'));
    if suffix.is_empty() || has_separator {
        return Err(Error::InvalidSuffix {
            suffix: suffix.to_string(),
        });
    }
    Ok(())
}

/// Generates an output filename based on input path and operation mode.
///
/// # Parameters
///
/// * `input` - The input file path
/// * `mode` - The operation mode
/// * `suffix` - Optional custom suffix for compression (e.g., ".myext")
///
/// # Returns
///
/// The generated output path.
///
/// # Errors
///
/// Returns an error in these cases:
///
/// - Decompression mode: Input file lacks a recognized compression extension
/// - Decompression mode: Cannot determine a valid file stem from the input path
/// - Compression mode: File already has a format-specific or custom suffix
pub fn generate_output_filename(
    input: &Path,
    mode: OperationMode,
    suffix: Option<&str>,
    default_extension: &str,
) -> Result<PathBuf> {
    match mode {
        OperationMode::Compress => {
            let mut output = input.to_path_buf();
            // Strip leading dot from suffix if present
            let extension = suffix.map_or(default_extension, |s| s.strip_prefix('.').unwrap_or(s));

            // Refuse to compress files that already have a format-specific suffix,
            // and (when --suffix is set) files that already have the custom suffix.
            if let Some(file_name) = input.file_name().and_then(OsStr::to_str) {
                for known_suffix in format_compression_suffixes(default_extension) {
                    if file_name.ends_with(known_suffix) {
                        return Err(DiagnosticCause::from(Warning::AlreadyHasSuffix {
                            path: input.to_path_buf(),
                            suffix: (*known_suffix).to_string(),
                        }));
                    }
                }

                if suffix.is_some() {
                    let target_suffix = format!(".{extension}");
                    if file_name.ends_with(&target_suffix) {
                        return Err(DiagnosticCause::from(Warning::AlreadyHasSuffix {
                            path: input.to_path_buf(),
                            suffix: target_suffix,
                        }));
                    }
                }
            }

            // If the file has an extension, append the compression extension after it
            match input.extension().and_then(OsStr::to_str) {
                Some(ext) => {
                    let new_ext = format!("{ext}.{extension}");
                    output.set_extension(new_ext);
                }
                None => {
                    output.set_extension(extension);
                }
            }
            Ok(output)
        }
        OperationMode::Decompress | OperationMode::Cat => {
            // If suffix is specified, check for that suffix
            if let Some(suf) = suffix {
                let suf_with_dot = if suf.starts_with('.') {
                    suf.to_string()
                } else {
                    format!(".{suf}")
                };

                if let Some(file_name) = input.file_name().and_then(OsStr::to_str) {
                    if file_name.ends_with(&suf_with_dot) {
                        let parent = input.parent().unwrap_or_else(|| Path::new("."));
                        let new_name = &file_name[..file_name.len() - suf_with_dot.len()];
                        return Ok(parent.join(new_name));
                    }
                }

                return Err(DiagnosticCause::from(Warning::InvalidExtension {
                    path: input.to_path_buf(),
                }));
            }

            // Ensure the input file has a recognized compression extension
            if !has_compression_extension(input) {
                return Err(DiagnosticCause::from(Warning::InvalidExtension {
                    path: input.to_path_buf(),
                }));
            }

            // Get the file stem (filename without last extension)
            let stem = input
                .file_stem()
                .ok_or_else(|| Error::InvalidOutputFilename {
                    path: input.to_path_buf(),
                })
                .map_err(DiagnosticCause::from)?;

            // Use the parent directory, or current directory if none
            let parent = input.parent().unwrap_or_else(|| Path::new("."));
            Ok(parent.join(stem))
        }
        // No output file for test mode or list mode
        OperationMode::Test | OperationMode::List => Ok(PathBuf::new()),
    }
}

/// Opens an input reader for the given path, or stdin if path is empty.
///
/// # Parameters
///
/// * `path` - Path to the input file, `"-"` for stdin, or empty string for stdin
///
/// # Returns
///
/// A trait object implementing [`io::Read`] that wraps either:
///
/// - A buffered file reader for non-empty paths
/// - A buffered stdin reader for empty paths
///
/// Reading fails once a signal that aborts the operation has been caught (see
/// [`crate::install_signal_handlers`]).
///
/// # Errors
///
/// Returns an error if the file cannot be opened.
pub fn open_input(path: &Path) -> Result<Box<dyn io::Read>> {
    let path = (!path.as_os_str().is_empty() && path != Path::new("-")).then_some(path);

    let Some(path) = path else {
        return Ok(open_stdin());
    };

    let file = File::open(path).map_err(|source| {
        DiagnosticCause::from(Error::OpenInput {
            source: IoErrorNoCode::new(source),
        })
    })?;

    Ok(Box::new(io::BufReader::with_capacity(
        DEFAULT_BUFFER_SIZE,
        AbortOnSignal::new(file),
    )))
}

/// Returns a buffered reader of stdin.
///
/// Reading fails once a signal that aborts the operation has been caught (see
/// [`crate::install_signal_handlers`]).
pub(crate) fn open_stdin() -> Box<dyn io::Read> {
    Box::new(io::BufReader::with_capacity(
        DEFAULT_BUFFER_SIZE,
        AbortOnSignal::new(io::stdin()),
    ))
}

/// Opens a named input file, rejecting inputs that upstream xz skips.
///
/// Mirrors `io_open_src_real()` from upstream xz:
///
/// - Symlinks are followed only when writing to stdout or with `--force`/`--keep`.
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
/// Returns a [`Warning`] for skipped inputs and an error if the file cannot be opened.
pub fn open_input_file(path: &Path, config: &CliConfig) -> Result<File> {
    // Upstream treats --test as writing to stdout. --list never does, but behaves as if
    // --force was given.
    let list = config.mode == OperationMode::List;
    let to_stdout =
        !list && (config.stdout || matches!(config.mode, OperationMode::Test | OperationMode::Cat));
    let force = list || config.force;
    let follow_symlinks = to_stdout || force || config.keep;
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

        if !metadata.is_file() {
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
    }

    Ok(file)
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
            // O_NOFOLLOW reports a symlink as ELOOP (EMLINK on FreeBSD/DragonFly), but the same
            // errno may also come from a loop in the directory part, so confirm it with lstat().
            let nofollow_errno = if cfg!(any(target_os = "freebsd", target_os = "dragonfly")) {
                libc::EMLINK
            } else {
                libc::ELOOP
            };
            let is_symlink = !follow_symlinks
                && source.raw_os_error() == Some(nofollow_errno)
                && std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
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

/// Opens `path` for reading, refusing to follow a final symlink unless `follow_symlinks` is set.
#[cfg(not(unix))]
fn open_input_nofollow(path: &Path, follow_symlinks: bool, _nonblocking: bool) -> Result<File> {
    if !follow_symlinks && std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err(DiagnosticCause::from(Warning::SymbolicLink));
    }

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
/// - A buffered file writer for file output
/// - A buffered stdout writer for stdout output
///
/// Writing to stdout fails once a signal that aborts the operation has been caught (see
/// [`crate::install_signal_handlers`]).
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
        Ok(Box::new(io::BufWriter::with_capacity(
            DEFAULT_BUFFER_SIZE,
            AbortOnSignal::new(stdout()),
        )))
    } else if let Some(path) = path {
        Ok(Box::new(io::BufWriter::with_capacity(
            DEFAULT_BUFFER_SIZE,
            open_output_file(path, config)?,
        )))
    } else {
        // Fallback to stdout if no path is provided
        Ok(Box::new(io::BufWriter::with_capacity(
            DEFAULT_BUFFER_SIZE,
            AbortOnSignal::new(stdout()),
        )))
    }
}

/// Returns an unbuffered writer for standard output.
///
/// On Unix, this writes to the file descriptor directly like upstream. [`io::Stdout`] keeps
/// the end of the data after the last newline in a buffer of its own and retries writing it
/// when interrupted, so a signal could not abort writing that to a full pipe.
#[cfg(unix)]
fn stdout() -> RawStdout {
    RawStdout
}

/// Returns a writer for standard output.
#[cfg(not(unix))]
fn stdout() -> io::Stdout {
    io::stdout()
}

/// Writes to the standard output file descriptor without buffering or retrying.
#[cfg(unix)]
struct RawStdout;

#[cfg(unix)]
impl io::Write for RawStdout {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Like std, don't pass more than `c_int::MAX` bytes, which some platforms reject.
        let len = buf.len().min(libc::c_int::MAX.unsigned_abs() as usize);
        // SAFETY: `buf` is valid for reading `len` bytes.
        let written = unsafe { libc::write(libc::STDOUT_FILENO, buf.as_ptr().cast(), len) };
        usize::try_from(written).map_err(|_| io::Error::last_os_error())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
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
/// # Errors
///
/// Returns an error if the file exists and overwrite isn't forced, if an existing file cannot
/// be removed, or if creation fails.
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
