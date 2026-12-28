//! Writing, synchronizing and closing output files.

use std::fs::{File, Metadata};
use std::io;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::config::CliConfig;
use crate::error::{
    DiagnosticCause, Error, FileFailure, IoErrorNoCode, Result, Warning, WarningSink,
};

use super::{copy_attributes, open_output_file, SeekError, SparseFileWriter};

/// An output file being written.
///
/// Call [`OutputFile::finish`] after the last write to copy attributes, sync and close with
/// error checks, or [`OutputFile::abort`] on failure to remove the partial output. If neither
/// is called (e.g. during a panic), dropping it removes the file.
pub(crate) struct OutputFile {
    writer: OutputFileWriter,
    directory: Option<OutputDirectory>,
    write_error: Option<io::Error>,
    /// Declared last so the file is closed before it is removed on drop.
    created: CreatedFile,
}

impl OutputFile {
    /// Creates the output file at `path` (see [`open_output_file`]).
    ///
    /// # Parameters
    ///
    /// * `sparse` - Turn long runs of zeros into holes
    /// * `synchronous` - Sync the file and its directory in [`OutputFile::finish`]. The
    ///   directory is opened first so a failure there leaves nothing to clean up.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory can't be opened or the file can't be created.
    pub(crate) fn create(
        path: &Path,
        config: &CliConfig,
        sparse: bool,
        synchronous: bool,
    ) -> Result<Self> {
        let directory = if synchronous {
            Some(OutputDirectory::open(path)?)
        } else {
            None
        };
        let file = open_output_file(path, config)?;
        let identity = FileIdentity::of(&file);

        let writer = if sparse {
            OutputFileWriter::Sparse(SparseFileWriter::new(file))
        } else {
            OutputFileWriter::Plain(file)
        };

        Ok(Self {
            writer,
            directory,
            write_error: None,
            created: CreatedFile::new(path, identity, config.force),
        })
    }

    /// Completes the file: flushes pending data, copies the input's attributes, syncs if
    /// requested and closes it.
    ///
    /// If any step fails the output can't be trusted and is removed; the input must then be
    /// kept.
    ///
    /// # Parameters
    ///
    /// * `input_metadata` - Input metadata taken when it was opened
    /// * `warnings` - Receives attribute warnings (see [`copy_attributes`]), even if a later
    ///   step fails
    ///
    /// # Errors
    ///
    /// The write, sync or close error, with any warnings about removing the output.
    pub(crate) fn finish(
        self,
        input_metadata: &Metadata,
        warnings: &mut dyn WarningSink,
    ) -> std::result::Result<(), FileFailure> {
        let Self {
            writer,
            directory,
            write_error: _,
            created,
        } = self;

        match finish_file(writer, &created.path, directory, input_metadata, warnings) {
            Ok(()) => {
                created.keep();
                Ok(())
            }
            Err(error) => Err(FileFailure {
                error,
                warnings: created.remove(),
            }),
        }
    }

    /// Removes the partial output after the operation failed with `error`.
    ///
    /// If a write to this file failed, that is the real cause, so it is reported (see
    /// [`output_error`]) instead of `error`.
    ///
    /// # Returns
    ///
    /// The error to report, with any warnings about removing the output.
    pub(crate) fn abort(self, error: DiagnosticCause) -> FileFailure {
        let Self {
            writer,
            directory,
            write_error,
            created,
        } = self;

        // Close before removing; pending data would be removed anyway.
        writer.discard();
        drop(directory);

        let error = match write_error {
            Some(source) => DiagnosticCause::from(output_error(&created.path, source)),
            None => error,
        };

        FileFailure {
            error,
            warnings: created.remove(),
        }
    }

    /// Closes the partial output without removing it after a fatal error (see
    /// [`Error::is_fatal`]).
    ///
    /// The file is left as written: pending data such as a trailing hole isn't flushed and no
    /// attributes are copied.
    pub(crate) fn abandon(self) {
        let Self {
            writer, created, ..
        } = self;
        writer.discard();
        created.keep();
    }

    /// Opens existing `path` as sparse output, but read-only so writes fail.
    #[cfg(test)]
    pub(crate) fn open_read_only_for_test(path: &Path) -> Self {
        Self::sparse_for_test(path, File::open(path).unwrap())
    }

    /// Wraps `file` as sparse output created at `path`.
    #[cfg(test)]
    pub(crate) fn sparse_for_test(path: &Path, file: File) -> Self {
        Self {
            created: CreatedFile::new(path, FileIdentity::of(&file), false),
            writer: OutputFileWriter::Sparse(SparseFileWriter::new(file)),
            directory: None,
            write_error: None,
        }
    }

    /// Remembers the first write error for [`OutputFile::abort`].
    fn track<T>(&mut self, result: io::Result<T>) -> io::Result<T> {
        if let Err(err) = &result {
            if self.write_error.is_none() && err.kind() != io::ErrorKind::Interrupted {
                self.write_error = Some(copy_io_error(err));
            }
        }
        result
    }
}

impl Write for OutputFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let result = self.writer.write(buf);
        self.track(result)
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        let result = self.writer.write_all(buf);
        self.track(result)
    }

    fn flush(&mut self) -> io::Result<()> {
        let result = self.writer.flush();
        self.track(result)
    }
}

/// Returns a copy of `err`, since [`io::Error`] isn't `Clone`.
fn copy_io_error(err: &io::Error) -> io::Error {
    if let Some(source) = SeekError::inner_of(err) {
        return SeekError::wrap(copy_io_error(source));
    }
    match err.raw_os_error() {
        Some(code) => io::Error::from_raw_os_error(code),
        None => io::Error::new(err.kind(), err.to_string()),
    }
}

/// The steps of [`OutputFile::finish`] except removal on failure. All files are closed on
/// return, so the output can then be removed.
fn finish_file(
    writer: OutputFileWriter,
    path: &Path,
    directory: Option<OutputDirectory>,
    input_metadata: &Metadata,
    warnings: &mut dyn WarningSink,
) -> Result<()> {
    // Seeking over a hole at the end of sparse output can fail here too.
    let file = writer
        .into_file()
        .map_err(|source| DiagnosticCause::from(output_error(path, source)))?;

    for warning in copy_attributes(input_metadata, &file, path) {
        warnings.warn(warning);
    }

    if let Some(directory) = directory {
        directory.sync(&file, path)?;
    }

    close_output(file, path)
}

/// Returns the error for a failed write to `path`; a failed sparse seek (see [`SeekError`])
/// gets its own message.
fn output_error(path: &Path, err: io::Error) -> Error {
    match err.downcast::<SeekError>() {
        Ok(seek) => Error::SeekSparseOutput {
            path: Some(path.to_path_buf()),
            source: IoErrorNoCode::new(seek.into_inner()),
        },
        Err(source) => Error::WriteOutputFile {
            path: path.to_path_buf(),
            source: IoErrorNoCode::new(source),
        },
    }
}

/// A created output file, removed on drop unless kept.
struct CreatedFile {
    path: PathBuf,
    identity: FileIdentity,
    /// `--force`, which makes removal follow a symlink
    force: bool,
    /// Whether the file is removed when this is dropped
    remove_on_drop: bool,
}

impl CreatedFile {
    /// Remembers the just-created file `path`.
    fn new(path: &Path, identity: FileIdentity, force: bool) -> Self {
        Self {
            path: path.to_path_buf(),
            identity,
            force,
            remove_on_drop: true,
        }
    }

    /// Keeps the completed file.
    fn keep(mut self) {
        self.remove_on_drop = false;
    }

    /// Removes the (closed) file, returning warnings about the removal.
    fn remove(mut self) -> Vec<Warning> {
        self.remove_on_drop = false;
        self.identity.remove(&self.path, self.force)
    }
}

impl Drop for CreatedFile {
    /// Removes the file if it was neither kept nor removed. Warnings have nowhere to go here.
    fn drop(&mut self) {
        if self.remove_on_drop {
            let _ = self.identity.remove(&self.path, self.force);
        }
    }
}

/// Identifies a created or opened file so that a replacement under the same name isn't
/// removed.
pub(crate) struct FileIdentity {
    /// Device and inode numbers, or `None` if they could not be determined
    #[cfg(unix)]
    dev_ino: Option<(u64, u64)>,
}

impl FileIdentity {
    /// Returns the identity of the open file `file`.
    #[cfg(unix)]
    fn of(file: &File) -> Self {
        Self {
            dev_ino: file.metadata().ok().map(|metadata| dev_ino(&metadata)),
        }
    }

    /// Returns the identity from metadata of an open file.
    #[cfg(unix)]
    pub(crate) fn of_metadata(metadata: &Metadata) -> Self {
        Self {
            dev_ino: Some(dev_ino(metadata)),
        }
    }

    /// Files aren't identified on non-Unix platforms.
    #[cfg(not(unix))]
    fn of(_file: &File) -> Self {
        Self {}
    }

    /// Files aren't identified on non-Unix platforms.
    #[cfg(not(unix))]
    pub(crate) fn of_metadata(_metadata: &Metadata) -> Self {
        Self {}
    }

    /// Removes the closed file `path` if it is still the identified file. With `--force` a
    /// symlink is followed for the check. Failures are only warnings.
    #[cfg_attr(not(unix), allow(unused_variables))]
    pub(crate) fn remove(&self, path: &Path, force: bool) -> Vec<Warning> {
        #[cfg(unix)]
        {
            let current = if force {
                std::fs::metadata(path)
            } else {
                std::fs::symlink_metadata(path)
            };
            let current = current.ok().map(|metadata| dev_ino(&metadata));
            // An unknown identity can't be verified, so don't remove.
            if current.is_none() || current != self.dev_ino {
                return vec![Warning::FileMoved {
                    path: path.to_path_buf(),
                }];
            }
        }

        // Racy between the check and the removal, but it catches the common case.
        match std::fs::remove_file(path) {
            Ok(()) => Vec::new(),
            Err(source) => vec![Warning::CannotRemove {
                path: path.to_path_buf(),
                reason: IoErrorNoCode::new(source).to_string(),
            }],
        }
    }
}

/// Returns the device and inode numbers from `metadata`.
#[cfg(unix)]
fn dev_ino(metadata: &Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;

    (metadata.dev(), metadata.ino())
}

/// Unbuffered output file writer that returns the file once complete, so the progress
/// indicator never counts data a write error would lose.
enum OutputFileWriter {
    /// Writes all data as is.
    Plain(File),
    /// Turns long runs of zeros into holes.
    Sparse(SparseFileWriter),
}

impl OutputFileWriter {
    /// Writes out all pending data and returns the file.
    fn into_file(self) -> io::Result<File> {
        match self {
            Self::Plain(file) => Ok(file),
            Self::Sparse(writer) => writer.into_inner(),
        }
    }

    /// Closes the file without writing out pending data.
    fn discard(self) {
        match self {
            Self::Plain(file) => drop(file),
            Self::Sparse(writer) => writer.discard(),
        }
    }
}

impl Write for OutputFileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(file) => file.write(buf),
            Self::Sparse(writer) => writer.write(buf),
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match self {
            Self::Plain(file) => file.write_all(buf),
            Self::Sparse(writer) => writer.write_all(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(file) => file.flush(),
            Self::Sparse(writer) => writer.flush(),
        }
    }
}

/// `O_SEARCH` where it works with `fsync()`, so a directory without read permission can be
/// synced. On Linux glibc lacks it and musl maps it to `O_PATH`, which `fsync()` rejects, so
/// `O_RDONLY` is used there.
#[cfg(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "solaris",
    target_os = "illumos",
    target_os = "aix",
    target_os = "cygwin"
))]
const O_SEARCH: libc::c_int = libc::O_SEARCH;
#[cfg(all(
    unix,
    not(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "solaris",
        target_os = "illumos",
        target_os = "aix",
        target_os = "cygwin"
    ))
))]
const O_SEARCH: libc::c_int = libc::O_RDONLY;

/// The output file's directory, kept open to sync it after the file. Non-Unix platforms sync
/// only the file.
struct OutputDirectory {
    #[cfg(unix)]
    dir: File,
}

impl OutputDirectory {
    /// Opens the directory in which the output file `dest_path` is going to be created.
    #[cfg(unix)]
    fn open(dest_path: &Path) -> Result<Self> {
        use std::fs::OpenOptions;
        use std::os::unix::fs::OpenOptionsExt;

        let dir_path = match dest_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };

        // O_NOCTTY and O_NONBLOCK matter if O_DIRECTORY is ignored and the path is no
        // longer a directory. `read(true)` only satisfies std; O_RDONLY is zero, so
        // it doesn't disturb O_SEARCH.
        OpenOptions::new()
            .read(true)
            .custom_flags(O_SEARCH | libc::O_DIRECTORY | libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(dir_path)
            .map(|dir| Self { dir })
            .map_err(|source| {
                DiagnosticCause::from(Error::OpenOutputDirectory {
                    path: dir_path.to_path_buf(),
                    source: IoErrorNoCode::new(source),
                })
            })
    }

    /// Directories aren't synced on non-Unix platforms, so nothing is opened.
    #[cfg(not(unix))]
    #[allow(clippy::unnecessary_wraps)]
    fn open(_dest_path: &Path) -> Result<Self> {
        Ok(Self {})
    }

    /// Syncs the output file `dest`, then this directory.
    #[cfg_attr(not(unix), allow(clippy::unused_self))]
    fn sync(self, dest: &File, dest_path: &Path) -> Result<()> {
        fsync(dest).map_err(|source| {
            DiagnosticCause::from(Error::SyncOutput {
                path: dest_path.to_path_buf(),
                source: IoErrorNoCode::new(source),
            })
        })?;

        #[cfg(unix)]
        fsync(&self.dir).map_err(|source| {
            DiagnosticCause::from(Error::SyncOutputDirectory {
                path: dest_path.to_path_buf(),
                source: IoErrorNoCode::new(source),
            })
        })?;

        Ok(())
    }
}

/// Calls plain `fsync()`.
///
/// [`File::sync_all`] uses the much slower `F_FULLFSYNC` on Apple platforms, which xz doesn't.
#[cfg(unix)]
fn fsync(file: &File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;

    // SAFETY: the file descriptor is owned by `file`, which keeps it open during the call.
    if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Flushes the file to permanent storage.
#[cfg(not(unix))]
fn fsync(file: &File) -> io::Result<()> {
    file.sync_all()
}

/// Closes the output, reporting the error that dropping a [`File`] would ignore.
///
/// Some file systems (e.g. NFS) report write errors only on close. Not checked on non-Unix.
#[cfg_attr(not(unix), allow(unused_variables, clippy::unnecessary_wraps))]
fn close_output(dest: File, dest_path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::io::IntoRawFd;

        // SAFETY: into_raw_fd() transfers ownership, so the descriptor is closed exactly once.
        if unsafe { libc::close(dest.into_raw_fd()) } != 0 {
            return Err(DiagnosticCause::from(Error::CloseOutput {
                path: dest_path.to_path_buf(),
                source: IoErrorNoCode::new(io::Error::last_os_error()),
            }));
        }
    }
    #[cfg(not(unix))]
    drop(dest);

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::Path;

    use crate::config::CliConfig;
    use crate::error::{Diagnostic, DiagnosticCause, Error, Warning};

    use super::OutputFile;

    /// Creates `name` in `dir` with `data` and returns its metadata.
    fn input_metadata(dir: &Path, name: &str, data: &[u8]) -> std::fs::Metadata {
        let path = dir.join(name);
        std::fs::write(&path, data).unwrap();
        std::fs::metadata(&path).unwrap()
    }

    /// The output is complete after `finish`, with and without synchronizing it and with
    /// and without sparse output (including a trailing hole).
    #[test]
    fn finish_completes_output() {
        let dir = tempfile::tempdir().unwrap();
        let mut data = b"ABC".to_vec();
        data.extend(std::iter::repeat_n(0u8, 64 * 1024));
        let metadata = input_metadata(dir.path(), "input", &data);

        for sparse in [false, true] {
            for synchronous in [false, true] {
                let path = dir.path().join(format!("out-{sparse}-{synchronous}"));
                let mut output =
                    OutputFile::create(&path, &CliConfig::default(), sparse, synchronous).unwrap();
                output.write_all(&data).unwrap();
                let mut warnings = Vec::new();
                output.finish(&metadata, &mut warnings).unwrap();

                assert!(warnings.is_empty(), "{warnings:?}");
                assert_eq!(std::fs::read(&path).unwrap(), data);
                assert_eq!(
                    std::fs::metadata(&path).unwrap().modified().unwrap(),
                    metadata.modified().unwrap()
                );
            }
        }
    }

    /// The directory is opened only when syncing, and its error names the directory.
    #[cfg(unix)]
    #[test]
    fn create_reports_directory_that_cannot_be_opened() {
        let dir = tempfile::tempdir().unwrap();
        let missing_dir = dir.path().join("missing");
        let path = missing_dir.join("out.xz");

        let err = match OutputFile::create(&path, &CliConfig::default(), false, true) {
            Ok(_) => panic!("creating the output in a missing directory succeeded"),
            Err(err) => err,
        };
        match err.as_error() {
            Some(Error::OpenOutputDirectory { path, .. }) => assert_eq!(path, &missing_dir),
            other => panic!("unexpected error: {other:?}"),
        }
        let diagnostic = Diagnostic::new(err, "xz", Some(Path::new("input")));
        assert_eq!(
            diagnostic.to_string(),
            format!(
                "xz: {}: Opening the directory failed: No such file or directory",
                missing_dir.display()
            )
        );

        let err = match OutputFile::create(&path, &CliConfig::default(), false, false) {
            Ok(_) => panic!("creating the output in a missing directory succeeded"),
            Err(err) => err,
        };
        assert!(
            matches!(err.as_error(), Some(Error::CreateOutput { .. })),
            "unexpected error: {err:?}"
        );
    }

    /// The directory of an output file without a directory part is the current directory.
    #[cfg(unix)]
    #[test]
    fn directory_of_bare_file_name_is_current_directory() {
        use std::os::unix::fs::MetadataExt;

        let dir = super::OutputDirectory::open(Path::new("out.xz")).unwrap();
        let current = std::fs::metadata(".").unwrap();
        let opened = dir.dir.metadata().unwrap();
        assert_eq!((opened.dev(), opened.ino()), (current.dev(), current.ino()));
    }

    /// If the output cannot be completed, an error about the output file is returned and
    /// the incomplete output is removed.
    #[test]
    fn finish_removes_output_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let metadata = input_metadata(dir.path(), "input", b"data");
        let path = dir.path().join("out");
        std::fs::write(&path, b"").unwrap();

        // Writing out the zeros that the sparse output keeps pending fails because the file
        // is open only for reading.
        let mut output = OutputFile::open_read_only_for_test(&path);
        output.write_all(&[0; 4]).unwrap();

        let mut warnings = Vec::new();
        let failure = match output.finish(&metadata, &mut warnings) {
            Ok(()) => panic!("finishing the output succeeded"),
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
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(failure.warnings.is_empty(), "{:?}", failure.warnings);
        assert!(!path.exists());

        let diagnostic = Diagnostic::new(failure.error, "xz", Some(Path::new("input")));
        assert!(
            diagnostic
                .to_string()
                .starts_with(&format!("xz: {}: Write error: ", path.display())),
            "{diagnostic}"
        );
    }

    /// Abort removes the output and reports the operation's error, or the write error about
    /// the output file if a write failed.
    #[test]
    fn abort_removes_output_and_reports_write_error() {
        let dir = tempfile::tempdir().unwrap();
        let operation_error = || {
            DiagnosticCause::from(Error::Decompression {
                message: "Compressed data is corrupt".into(),
            })
        };

        let path = dir.path().join("out");
        let mut output = OutputFile::create(&path, &CliConfig::default(), false, false).unwrap();
        output.write_all(b"partial").unwrap();
        let failure = output.abort(operation_error());
        assert!(
            matches!(failure.error.as_error(), Some(Error::Decompression { .. })),
            "unexpected error: {:?}",
            failure.error
        );
        assert!(failure.warnings.is_empty(), "{:?}", failure.warnings);
        assert!(!path.exists());

        // Writing data other than zeros fails right away because the file is open only for
        // reading.
        std::fs::write(&path, b"").unwrap();
        let mut output = OutputFile::open_read_only_for_test(&path);
        assert!(output.write_all(&[1; 1024 * 1024]).is_err());
        let failure = output.abort(operation_error());
        match failure.error.as_error() {
            Some(Error::WriteOutputFile {
                path: error_path, ..
            }) => assert_eq!(error_path, &path),
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(failure.warnings.is_empty(), "{:?}", failure.warnings);
        assert!(!path.exists());
    }

    /// A failed sparse seek is reported about the output file, both mid-stream and at the end.
    #[cfg(unix)]
    #[test]
    fn failed_seek_in_sparse_output_is_reported() {
        use std::os::fd::OwnedFd;

        let dir = tempfile::tempdir().unwrap();
        let metadata = input_metadata(dir.path(), "input", b"data");
        let path = dir.path().join("out");
        // Seeking fails because the output is a pipe, whose read end is kept open so that
        // only seeking can fail.
        let unseekable_output = || {
            let (reader, writer) = std::io::pipe().unwrap();
            let output = OutputFile::sparse_for_test(&path, OwnedFd::from(writer).into());
            (reader, output)
        };
        let check = |error: DiagnosticCause| {
            assert!(
                matches!(
                    error.as_error(),
                    Some(Error::SeekSparseOutput { path: Some(error_path), .. })
                        if error_path == &path
                ),
                "unexpected error: {error:?}"
            );
            let diagnostic = Diagnostic::new(error, "xz", Some(Path::new("input")));
            assert_eq!(
                diagnostic.to_string(),
                format!(
                    "xz: {}: Seeking failed when trying to create a sparse file: Illegal seek",
                    path.display()
                )
            );
        };

        let (_reader, mut output) = unseekable_output();
        output.write_all(&[0; 2 * 8192]).unwrap();
        assert!(output.write_all(b"A").is_err());
        let failure = output.abort(DiagnosticCause::from(Error::Decompression {
            message: "Compressed data is corrupt".into(),
        }));
        check(failure.error);

        let (_reader, mut output) = unseekable_output();
        output.write_all(&[0; 2 * 8192]).unwrap();
        let failure = match output.finish(&metadata, &mut Vec::new()) {
            Ok(()) => panic!("finishing the output succeeded"),
            Err(failure) => failure,
        };
        check(failure.error);
    }

    /// An output file that is dropped without being finished or aborted, e.g. when unwinding
    /// from a panic, is removed.
    #[test]
    fn dropped_output_is_removed() {
        let dir = tempfile::tempdir().unwrap();

        for sparse in [false, true] {
            let path = dir.path().join(format!("out-{sparse}"));
            let mut output =
                OutputFile::create(&path, &CliConfig::default(), sparse, false).unwrap();
            output.write_all(&[1; 1024 * 1024]).unwrap();
            assert!(path.exists());

            drop(output);
            assert!(!path.exists(), "sparse: {sparse}");
        }
    }

    /// A replaced partial output is not removed, with a warning about the output file.
    #[cfg(unix)]
    #[test]
    fn abort_keeps_output_that_has_been_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out");
        let mut output = OutputFile::create(&path, &CliConfig::default(), false, false).unwrap();
        output.write_all(b"partial").unwrap();

        std::fs::rename(&path, dir.path().join("moved")).unwrap();
        std::fs::write(&path, b"other").unwrap();

        let failure = output.abort(DiagnosticCause::from(Error::Decompression {
            message: "Compressed data is corrupt".into(),
        }));
        assert_eq!(
            failure.warnings,
            [Warning::FileMoved { path: path.clone() }]
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"other");

        let diagnostic = Diagnostic::new(
            DiagnosticCause::from(failure.warnings[0].clone()),
            "xz",
            Some(Path::new("input")),
        );
        assert_eq!(
            diagnostic.to_string(),
            format!(
                "xz: {}: File seems to have been moved, not removing",
                path.display()
            )
        );
    }

    /// Sync and close errors are attributed to the output file with xz's messages.
    #[test]
    fn output_errors_are_attributed_to_output_file() {
        let source = || crate::error::IoErrorNoCode::new(std::io::Error::other("I/O error"));
        let output = Path::new("dir/out.xz");
        let cases = [
            (
                Error::SyncOutput {
                    path: output.to_path_buf(),
                    source: source(),
                },
                "Synchronizing the file failed: I/O error",
            ),
            (
                Error::SyncOutputDirectory {
                    path: output.to_path_buf(),
                    source: source(),
                },
                "Synchronizing the directory of the file failed: I/O error",
            ),
            (
                Error::CloseOutput {
                    path: output.to_path_buf(),
                    source: source(),
                },
                "Closing the file failed: I/O error",
            ),
        ];

        for (error, message) in cases {
            let diagnostic = Diagnostic::new(
                DiagnosticCause::from(error),
                "xz",
                Some(Path::new("dir/in")),
            );
            assert_eq!(diagnostic.to_string(), format!("xz: dir/out.xz: {message}"));
        }
    }
}
