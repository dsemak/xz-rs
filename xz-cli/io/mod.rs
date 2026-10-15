//! File I/O operations and path manipulation for XZ CLI.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::config::{CliConfig, OperationMode, DEFAULT_BUFFER_SIZE, LZMA_EXTENSION, XZ_EXTENSION};
use crate::error::{DiagnosticCause, Error, IoErrorNoCode, Result, Warning};

mod sparse_writer;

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
/// # Errors
///
/// Returns an error if the file cannot be opened.
pub fn open_input(path: &Path) -> Result<Box<dyn io::Read>> {
    let path = (!path.as_os_str().is_empty() && path != Path::new("-")).then_some(path);

    let Some(path) = path else {
        return Ok(Box::new(io::BufReader::with_capacity(
            DEFAULT_BUFFER_SIZE,
            io::stdin(),
        )));
    };

    let file = File::open(path).map_err(|source| {
        DiagnosticCause::from(Error::OpenInput {
            source: IoErrorNoCode::new(source),
        })
    })?;

    Ok(Box::new(io::BufReader::with_capacity(
        DEFAULT_BUFFER_SIZE,
        file,
    )))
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
    use std::os::unix::fs::OpenOptionsExt;

    let mut flags = libc::O_NOCTTY;
    if nonblocking {
        flags |= libc::O_NONBLOCK;
    }
    if !follow_symlinks {
        flags |= libc::O_NOFOLLOW;
    }

    match OpenOptions::new().read(true).custom_flags(flags).open(path) {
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
            io::stdout(),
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
            io::stdout(),
        )))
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

    match OpenOptions::new().write(true).create_new(true).open(path) {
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
