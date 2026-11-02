//! Utilities for reading file names from `--files` / `--files0`.
//!
//! The `xz` supports supplying input file names via a separate stream
//! (either newline-delimited or NUL-delimited). This module provides the shared
//! logic to read and parse such lists.

#[cfg(unix)]
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::iter::FusedIterator;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

use crate::error::{Error, IoErrorNoCode};
use crate::io::stdin;
use crate::signals;

/// Delimiter used to separate file names in an argument file list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delimiter {
    /// One filename per line (`\n`). Like upstream `xz`, which reads the list in text mode,
    /// a `\r` before the `\n` is part of the name except on Windows. Other effects of text
    /// mode on Windows, such as a CRLF in a NUL-terminated name becoming LF or Ctrl-Z ending
    /// the list, are not emulated.
    Line,
    /// NUL-terminated filenames (`\0`).
    Nul,
}

impl Delimiter {
    /// Returns the byte that terminates each file name.
    fn byte(self) -> u8 {
        match self {
            Self::Line => b'\n',
            Self::Nul => 0,
        }
    }
}

/// Where a list of input file names given with `--files` or `--files0` is read from.
///
/// Like upstream `xz`, the list is read from standard input only if no `=FILE` is given, so
/// that `--files=-` names a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListSource {
    /// The list is read from standard input (no `=FILE`).
    Stdin,
    /// The list is read from this file, which may be named `-`.
    File(PathBuf),
}

/// Opened source of a list of input file names.
///
/// Like upstream `xz`, the list file is opened while parsing the command line, so that an
/// unopenable file is reported first, but it is read only later.
#[derive(Debug)]
enum FileList {
    /// The list is read from standard input.
    Stdin,
    /// The list is read from this file.
    File(File),
}

impl Read for FileList {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Stdin => stdin().read(buf),
            Self::File(file) => file.read(buf),
        }
    }
}

/// List of input file names given with `--files` or `--files0`, which is read one name at a
/// time as it is iterated over.
///
/// Like upstream `xz`, which reads one name at a time and processes each file before reading
/// the next name, only the name being read is held in memory, so that a list that is still
/// being written, or that never ends, is processed as its names arrive.
///
/// The iteration yields the names in the list in order. Like upstream, empty names are
/// skipped, and it ends with an error at a last name that isn't terminated, which is not
/// yielded, at a NUL byte in a list of lines, or at an error in reading the list. On
/// non-Unix platforms, it also ends with an error at a name that is not valid UTF-8; this
/// error has no upstream counterpart, as upstream `xz` on Windows uses the bytes as they are.
///
/// Like upstream, the iteration also ends, without an error, once a signal that aborts the
/// operation has been caught (see [`crate::install_signal_handlers`]): such a signal
/// interrupts a read that blocks, e.g. while waiting for the next name from a pipe.
#[derive(Debug)]
pub struct NameList {
    /// Opened source of the list
    reader: BufReader<FileList>,
    /// Delimiter of the names in the list
    delimiter: Delimiter,
    /// Path of the list, or `None` if it is read from standard input
    path: Option<PathBuf>,
    /// The bytes of the name being read, kept to reuse their allocation
    name: Vec<u8>,
    /// Whether the list has ended, so that it isn't read any further
    ended: bool,
}

impl NameList {
    /// Opens the list of input file names separated by `delimiter` in `source`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::OpenFileList`] if the file cannot be opened.
    pub fn open(source: &ListSource, delimiter: Delimiter) -> Result<Self, Error> {
        let (source, path) = match source {
            ListSource::Stdin => (FileList::Stdin, None),
            ListSource::File(path) => {
                let file = File::open(path).map_err(|source| Error::OpenFileList {
                    path: path.clone(),
                    source: IoErrorNoCode::new(source),
                })?;
                (FileList::File(file), Some(path.clone()))
            }
        };
        Ok(Self {
            reader: BufReader::new(source),
            delimiter,
            path,
            name: Vec::new(),
            ended: false,
        })
    }

    /// Returns the path of the list, or `None` if it is read from standard input.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

impl Iterator for NameList {
    type Item = Result<PathBuf, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.ended {
            return None;
        }
        let name = read_name(&mut self.reader, self.delimiter, &mut self.name).transpose();
        self.ended = !matches!(name, Some(Ok(_)));
        name
    }
}

impl FusedIterator for NameList {}

/// Reads the next non-empty name separated by `delimiter` from `reader` into `name`, like
/// upstream `read_name()`, and returns it (see [`NameList`]).
///
/// Returns `Ok(None)` at the end of the list or once a signal that aborts the operation has
/// been caught.
fn read_name(
    reader: &mut impl BufRead,
    delimiter: Delimiter,
    name: &mut Vec<u8>,
) -> Result<Option<PathBuf>, Error> {
    let terminator = delimiter.byte();
    name.clear();
    loop {
        // Like upstream, a signal caught between this check and the read below is only
        // noticed once the read returns.
        if signals::user_abort() {
            return Ok(None);
        }
        let available = match reader.fill_buf() {
            Ok(available) => available,
            // A signal that doesn't abort the operation, such as one that asks for the
            // progress, interrupts the read too.
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(source) => {
                return Err(Error::ReadFileList {
                    source: IoErrorNoCode::new(source),
                })
            }
        };
        if available.is_empty() {
            return if name.is_empty() {
                Ok(None)
            } else {
                Err(Error::FileListUnterminated)
            };
        }

        let Some(end) = available.iter().position(|&b| b == terminator || b == 0) else {
            let len = available.len();
            name.extend_from_slice(available);
            reader.consume(len);
            continue;
        };
        let found = available[end];
        name.extend_from_slice(&available[..end]);
        reader.consume(end + 1);
        if found != terminator {
            return Err(Error::FileListNulCharacter);
        }

        // Like upstream, which reads the list in text mode, a CRLF ends a line on Windows.
        #[cfg(windows)]
        if delimiter == Delimiter::Line && name.last() == Some(&b'\r') {
            name.pop();
        }
        if !name.is_empty() {
            return path_from_bytes(name)
                .map(Some)
                .map_err(|source| Error::ReadFileList {
                    source: IoErrorNoCode::new(source),
                });
        }
    }
}

/// Convert a byte slice to a `PathBuf`.
///
/// On Unix, arbitrary OS bytes are preserved. On other platforms, the slice
/// must be valid UTF-8.
///
/// # Errors
///
/// Returns an error if the byte slice is not valid UTF-8 on non-Unix platforms.
#[cfg_attr(unix, allow(clippy::unnecessary_wraps))]
fn path_from_bytes(bytes: &[u8]) -> io::Result<PathBuf> {
    #[cfg(unix)]
    {
        Ok(PathBuf::from(OsString::from_vec(bytes.to_vec())))
    }
    #[cfg(not(unix))]
    {
        let path = String::from_utf8(bytes.to_vec())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(PathBuf::from(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;

    /// Reads all the names separated by `delimiter` from `reader` like [`NameList`] does,
    /// returning them and the error that ended the list, if any.
    fn read_names(reader: impl Read, delimiter: Delimiter) -> (Vec<PathBuf>, Option<Error>) {
        // A tiny buffer splits the names across reads.
        let mut reader = BufReader::with_capacity(2, reader);
        let mut name = Vec::new();
        let mut names = Vec::new();
        loop {
            match read_name(&mut reader, delimiter, &mut name) {
                Ok(Some(path)) => names.push(path),
                Ok(None) => return (names, None),
                Err(err) => return (names, Some(err)),
            }
        }
    }

    /// Test that line-delimited paths are parsed correctly.
    #[test]
    fn parses_line_delimited_paths_without_extra_copying_through_utf8() {
        let (names, error) = read_names(&b"alpha\nbeta\n\ngamma\n"[..], Delimiter::Line);
        assert_eq!(
            names,
            vec![
                PathBuf::from("alpha"),
                PathBuf::from("beta"),
                PathBuf::from("gamma")
            ]
        );
        assert!(error.is_none());
    }

    /// Test that, like upstream, which reads the list in text mode, a CR before the LF is part
    /// of the name except on Windows, and that a CR elsewhere always is.
    #[test]
    fn keeps_carriage_return_before_newline_except_on_windows() {
        let (names, error) = read_names(&b"alpha\r\nbe\rta\n\r\n"[..], Delimiter::Line);
        let expected: &[&str] = if cfg!(windows) {
            &["alpha", "be\rta"]
        } else {
            &["alpha\r", "be\rta", "\r"]
        };
        assert_eq!(
            names,
            expected.iter().map(PathBuf::from).collect::<Vec<_>>()
        );
        assert!(error.is_none());

        let (names, _) = read_names(&b"alpha\r\0"[..], Delimiter::Nul);
        assert_eq!(names, vec![PathBuf::from("alpha\r")]);
    }

    /// Reader that returns its data and then fails.
    struct FailingReader<'a>(&'a [u8]);

    impl Read for FailingReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            let len = buf.len().min(self.0.len());
            buf[..len].copy_from_slice(&self.0[..len]);
            self.0 = &self.0[len..];
            Ok(len)
        }
    }

    /// Test that, like upstream, which reads one name at a time, an error in reading the list
    /// ends it after the names read before the error, and that a name read in part is not
    /// returned.
    #[test]
    fn read_error_ends_list_after_names_before_it() {
        for buf in [&b"alpha\nbeta\n"[..], b"alpha\nbeta\ngam"] {
            let (names, error) = read_names(FailingReader(buf), Delimiter::Line);
            assert_eq!(names, vec![PathBuf::from("alpha"), PathBuf::from("beta")]);
            assert!(matches!(
                error,
                Some(Error::ReadFileList { ref source })
                    if source.kind() == io::ErrorKind::PermissionDenied
            ));
        }

        // A NUL byte in a list of lines ends it before the error.
        let (names, error) = read_names(FailingReader(b"alpha\nbe\0ta\n"), Delimiter::Line);
        assert_eq!(names, vec![PathBuf::from("alpha")]);
        assert!(matches!(error, Some(Error::FileListNulCharacter)));
    }

    /// Reader that returns its chunks one per read, failing with
    /// [`io::ErrorKind::Interrupted`] before each of them, and then reaches the end of its
    /// input.
    struct InterruptedReader<'a> {
        chunks: &'a [&'a [u8]],
        interrupted: bool,
    }

    impl Read for InterruptedReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some((chunk, rest)) = self.chunks.split_first() else {
                return Ok(0);
            };
            self.interrupted = !self.interrupted;
            if self.interrupted {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            assert!(chunk.len() <= buf.len());
            buf[..chunk.len()].copy_from_slice(chunk);
            self.chunks = rest;
            Ok(chunk.len())
        }
    }

    /// Test that, like upstream, a read interrupted by a signal that doesn't abort the
    /// operation is retried.
    #[test]
    fn interrupted_reads_are_retried() {
        let reader = InterruptedReader {
            chunks: &[b"al", b"ph", b"a\n", b"be", b"ta", b"\n"],
            interrupted: false,
        };
        let (names, error) = read_names(reader, Delimiter::Line);
        assert_eq!(names, vec![PathBuf::from("alpha"), PathBuf::from("beta")]);
        assert!(error.is_none());
    }

    /// Test that NUL-delimited paths are parsed correctly.
    #[cfg(unix)]
    #[test]
    fn parses_nul_delimited_non_utf8_paths() {
        let (names, error) = read_names(&b"valid\0\0bad-\xFF-name\0"[..], Delimiter::Nul);
        assert_eq!(names.len(), 2);
        assert_eq!(names[0], PathBuf::from("valid"));
        assert_eq!(names[1].as_os_str().as_bytes(), b"bad-\xFF-name");
        assert!(error.is_none());
    }

    /// Test that, like upstream, a last name that isn't terminated ends the list with an
    /// error and is not returned.
    #[test]
    fn unterminated_last_name_ends_list_with_error() {
        for (buf, delimiter) in [
            (&b"alpha\n\nbeta"[..], Delimiter::Line),
            (b"alpha\0beta", Delimiter::Nul),
            (b"alpha\0beta\n", Delimiter::Nul),
        ] {
            let (names, error) = read_names(buf, delimiter);
            assert_eq!(names, vec![PathBuf::from("alpha")]);
            assert!(matches!(error, Some(Error::FileListUnterminated)));
        }
    }

    /// Test that, like upstream, a NUL byte in a list of lines ends the list with an error,
    /// and that the name before it is not returned.
    #[test]
    fn nul_byte_ends_list_of_lines_with_error() {
        let (names, error) = read_names(&b"alpha\nbeta\0\ngamma\n"[..], Delimiter::Line);
        assert_eq!(names, vec![PathBuf::from("alpha")]);
        assert!(matches!(error, Some(Error::FileListNulCharacter)));
    }

    /// Test that, like upstream, which reads one name at a time, the list file is read only
    /// as far as the names are asked for, and that the list isn't read any further once it
    /// has ended.
    #[test]
    fn reads_list_one_name_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("list");
        std::fs::write(&path, b"").unwrap();
        let mut list = NameList::open(&ListSource::File(path.clone()), Delimiter::Line).unwrap();
        std::fs::write(&path, b"alpha\n").unwrap();
        assert_eq!(list.next().unwrap().unwrap(), PathBuf::from("alpha"));

        // A name appended to the list after the names before it have been read is read too.
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        io::Write::write_all(&mut file, b"beta\ngam").unwrap();
        assert_eq!(list.next().unwrap().unwrap(), PathBuf::from("beta"));
        assert!(matches!(
            list.next(),
            Some(Err(Error::FileListUnterminated))
        ));

        io::Write::write_all(&mut file, b"ma\n").unwrap();
        assert!(list.next().is_none());
    }

    /// Test that a list of names is read from stdin for no file, and from the file otherwise
    /// with its delimiter.
    #[test]
    fn opens_name_list_with_delimiter() {
        let stdin = NameList::open(&ListSource::Stdin, Delimiter::Line).unwrap();
        assert!(matches!(stdin.reader.get_ref(), FileList::Stdin));
        assert_eq!(stdin.path(), None);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("list");
        let source = ListSource::File(path.clone());
        let err = NameList::open(&source, Delimiter::Nul).unwrap_err();
        assert!(matches!(
            err,
            Error::OpenFileList { path: ref failed, ref source }
                if *failed == path && source.kind() == io::ErrorKind::NotFound
        ));

        std::fs::write(&path, b"alpha\0beta\n\0").unwrap();
        let list = NameList::open(&source, Delimiter::Nul).unwrap();
        assert_eq!(list.path(), Some(path.as_path()));
        assert_eq!(
            list.collect::<Result<Vec<_>, _>>().unwrap(),
            vec![PathBuf::from("alpha"), PathBuf::from("beta\n")]
        );
    }
}
