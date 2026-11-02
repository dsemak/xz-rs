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

/// An output file that is being written.
///
/// Once all data has been written, [`OutputFile::finish`] must be called to copy the
/// attributes of the input, synchronize the file to permanent storage if requested and
/// close it, checking for errors at every step. If the operation writing the file fails,
/// [`OutputFile::abort`] must be called instead to remove the incomplete output. If neither
/// is called (e.g. when unwinding from a panic), the incomplete output is removed when the
/// [`OutputFile`] is dropped.
pub(crate) struct OutputFile {
    writer: OutputFileWriter,
    directory: Option<OutputDirectory>,
    write_error: Option<io::Error>,
    /// Declared last, so that the file is closed before it is removed when dropped.
    created: CreatedFile,
}

impl OutputFile {
    /// Creates the output file at `path`, applying `--force` overwrite semantics.
    ///
    /// # Parameters
    ///
    /// * `path` - Path to the output file
    /// * `config` - CLI configuration
    /// * `sparse` - Attempt to create a sparse file by turning long runs of zeros into holes
    /// * `synchronous` - Synchronize the file and its directory to permanent storage in
    ///   [`OutputFile::finish`]. Like upstream xz, the directory is opened before the file is
    ///   created, so that there is nothing to clean up if that fails.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be opened or if [`open_output_file`] fails.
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

    /// Completes the output file after all data has been written to it.
    ///
    /// Mirrors `io_close()` from upstream xz: pending data is written out, the attributes
    /// of the input are copied, the file and its directory are synchronized if requested and
    /// the file is closed. The input must not be removed unless this succeeds, so if any step
    /// fails the output file is removed, since its contents cannot be trusted.
    ///
    /// # Parameters
    ///
    /// * `input_metadata` - Metadata of the input file, taken when it was opened
    /// * `warnings` - Receives warnings about attributes that could not be copied (see
    ///   [`copy_attributes`]) as they are produced. Like upstream, they are reported even if a
    ///   later step fails.
    ///
    /// # Errors
    ///
    /// Returns an error if writing, synchronizing or closing the file fails, together with
    /// warnings about removing the output file.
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

    /// Removes the incomplete output file after the operation writing it has failed.
    ///
    /// Mirrors `io_close()` from upstream xz for an unsuccessful operation. If writing to
    /// this file failed, the operation failed because of that, so like upstream a write error
    /// about the output file (see [`output_error`]) is reported instead of `error`.
    ///
    /// # Parameters
    ///
    /// * `error` - The error that made the operation fail
    ///
    /// # Returns
    ///
    /// The error to report, together with warnings about removing the output file.
    pub(crate) fn abort(self, error: DiagnosticCause) -> FileFailure {
        let Self {
            writer,
            directory,
            write_error,
            created,
        } = self;

        // Close the files before removing the output; there is no point in writing out
        // pending data that is going to be removed.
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

    /// Closes the incomplete output file without removing it after the operation writing it
    /// has failed with a fatal error (see [`Error::is_fatal`]).
    ///
    /// Like upstream xz, which exits at once then, the data written so far is left in the
    /// file as it is: pending data, such as a hole at the end of sparse output, isn't written
    /// out, and the attributes of the input aren't copied.
    pub(crate) fn abandon(self) {
        let Self {
            writer, created, ..
        } = self;
        writer.discard();
        created.keep();
    }

    /// Opens the existing file `path` like [`OutputFile::create`] would create sparse output,
    /// but only for reading, so that writing to it fails.
    #[cfg(test)]
    pub(crate) fn open_read_only_for_test(path: &Path) -> Self {
        Self::sparse_for_test(path, File::open(path).unwrap())
    }

    /// Writes sparse output to `file` as if it were the file `path` that
    /// [`OutputFile::create`] has created.
    #[cfg(test)]
    pub(crate) fn sparse_for_test(path: &Path, file: File) -> Self {
        Self {
            created: CreatedFile::new(path, FileIdentity::of(&file), false),
            writer: OutputFileWriter::Sparse(SparseFileWriter::new(file)),
            directory: None,
            write_error: None,
        }
    }

    /// Remembers the first error from writing to the file, so that [`OutputFile::abort`] can
    /// report it.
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

/// Returns an equivalent of `err`, which cannot be cloned but is also returned to the caller.
fn copy_io_error(err: &io::Error) -> io::Error {
    if let Some(source) = SeekError::inner_of(err) {
        return SeekError::wrap(copy_io_error(source));
    }
    match err.raw_os_error() {
        Some(code) => io::Error::from_raw_os_error(code),
        None => io::Error::new(err.kind(), err.to_string()),
    }
}

/// Performs the steps of [`OutputFile::finish`] except removing the output on failure.
///
/// The files are closed when this returns, so the output can then be removed.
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

/// Returns the error to report about the output file `path` after writing to it has failed
/// with `err`.
///
/// Like upstream, a failed seek over a hole of sparse output (see [`SeekError`]) is reported
/// differently from a failed write.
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

/// The output file that was created, which is removed when this is dropped unless it is
/// kept.
struct CreatedFile {
    path: PathBuf,
    identity: FileIdentity,
    /// Whether `--force` was used, which makes the removal follow a symbolic link
    force: bool,
    /// Whether the file is removed when this is dropped
    remove_on_drop: bool,
}

impl CreatedFile {
    /// Remembers the file `path` with the identity `identity` that has just been created.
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
    /// Removes the file if it was neither kept nor removed. There is nobody to report
    /// warnings to then, so they are ignored.
    fn drop(&mut self) {
        if self.remove_on_drop {
            let _ = self.identity.remove(&self.path, self.force);
        }
    }
}

/// Identifies a file that was created or opened, so that a file that has replaced it under
/// the same name is not removed.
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

    /// Returns the identity of the file whose metadata, taken from the open file, is
    /// `metadata`.
    #[cfg(unix)]
    pub(crate) fn of_metadata(metadata: &Metadata) -> Self {
        Self {
            dev_ino: Some(dev_ino(metadata)),
        }
    }

    /// Files are not identified on non-Unix platforms, like upstream does on Windows.
    #[cfg(not(unix))]
    fn of(_file: &File) -> Self {
        Self {}
    }

    /// Files are not identified on non-Unix platforms, like upstream does on Windows.
    #[cfg(not(unix))]
    pub(crate) fn of_metadata(_metadata: &Metadata) -> Self {
        Self {}
    }

    /// Removes the (closed) file `path` if it still is the file that was identified.
    ///
    /// Mirrors `io_unlink()` from upstream xz, which removes both the incomplete output file
    /// and the input file, including following a symbolic link with `--force`. Failures are
    /// only warnings.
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
            // If the identity of the file is unknown, it cannot be verified, so the file is
            // not removed.
            if current.is_none() || current != self.dev_ino {
                return vec![Warning::FileMoved {
                    path: path.to_path_buf(),
                }];
            }
        }

        // Like upstream, there is a race condition between checking the file and removing
        // it, but at least an attempt has been made to avoid removing the wrong file.
        match std::fs::remove_file(path) {
            Ok(()) => Vec::new(),
            Err(source) => vec![Warning::CannotRemove {
                path: path.to_path_buf(),
                reason: IoErrorNoCode::new(source).to_string(),
            }],
        }
    }
}

/// Returns the device and inode numbers of the file whose metadata is `metadata`.
#[cfg(unix)]
fn dev_ino(metadata: &Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;

    (metadata.dev(), metadata.ino())
}

/// Writer for an output file that gives the file back once the output is complete.
///
/// Like upstream, each write reaches the file before it returns, so that the progress
/// indicator counts no output that a write error would lose.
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

/// `O_SEARCH` where it is available and usable with `fsync()`, like upstream xz.
///
/// It allows synchronizing a directory that lacks read permission. On Linux it is not
/// defined by glibc and musl defines it as `O_PATH`, which cannot be used with `fsync()`,
/// so `O_RDONLY` is used instead.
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

/// The directory of an output file, kept open so that it can be synchronized after the file
/// has been written.
///
/// Like upstream xz, only the file itself is synchronized on non-Unix platforms.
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

        // O_NOCTTY and O_NONBLOCK are there in case O_DIRECTORY is ignored and the path no
        // longer refers to a directory. Read access is requested only because the standard
        // library requires an access mode; O_RDONLY is zero, so it doesn't affect O_SEARCH.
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

    /// Directories are not synchronized on non-Unix platforms, so nothing is opened.
    #[cfg(not(unix))]
    #[allow(clippy::unnecessary_wraps)]
    fn open(_dest_path: &Path) -> Result<Self> {
        Ok(Self {})
    }

    /// Synchronizes the output file `dest` and this directory to permanent storage.
    ///
    /// Mirrors `io_sync_dest()` from upstream xz.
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

/// Calls `fsync()` like upstream xz.
///
/// [`File::sync_all`] is not used because on Apple platforms it requests `F_FULLFSYNC`,
/// which upstream does not do and which is much slower.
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

/// Flushes the file to permanent storage like `_commit()` does in upstream xz.
#[cfg(not(unix))]
fn fsync(file: &File) -> io::Result<()> {
    file.sync_all()
}

/// Closes the output file, reporting errors that dropping a [`File`] would ignore.
///
/// Some file systems (e.g. NFS) report write errors only when the file is closed, so the
/// output cannot be trusted if closing fails. Errors are not detected on non-Unix platforms.
#[cfg_attr(not(unix), allow(unused_variables, clippy::unnecessary_wraps))]
fn close_output(dest: File, dest_path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::io::IntoRawFd;

        // SAFETY: into_raw_fd() transfers the ownership of the open file descriptor, so it
        // is closed exactly once.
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

    /// Like upstream, the directory is opened before the output is created only when
    /// synchronizing, and an error about it is attributed to the directory.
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

    /// If the operation fails, the incomplete output is removed and the error of the
    /// operation is reported, unless writing to the output failed, which is then reported as
    /// a write error about the output file like upstream does.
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

    /// Like upstream, a failed seek over a hole of sparse output is reported as such about the
    /// output file, both when it fails before data that follows the hole, which makes the
    /// operation fail, and when it fails at the end of the output.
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

    /// Like upstream, the incomplete output is not removed if its name no longer refers to
    /// the file that was created, which is reported as a warning about the output file.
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

    /// Errors about synchronizing and closing the output are attributed to the output file
    /// with the messages of upstream xz.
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
