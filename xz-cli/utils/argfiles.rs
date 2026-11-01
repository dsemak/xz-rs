//! Utilities for reading file names from `--files` / `--files0`.
//!
//! The `xz` supports supplying input file names via a separate stream
//! (either newline-delimited or NUL-delimited). This module provides the shared
//! logic to read and parse such lists.

#[cfg(unix)]
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

use crate::error::{Error, IoErrorNoCode};
use crate::io::stdin;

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

/// Opened source of a list of input file names, not yet read.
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

impl FileList {
    /// Reads the whole list and returns the file names in it, up to an error in reading it.
    fn read(self, delimiter: Delimiter) -> Names {
        match self {
            Self::Stdin => read_names(stdin(), delimiter),
            Self::File(file) => read_names(file, delimiter),
        }
    }
}

/// Reads the list of file names separated by `delimiter` from `reader`.
///
/// Like upstream `xz`, which reads one name at a time, an error in reading the list ends it
/// after the names read before the error, unless the list has ended before them.
fn read_names(mut reader: impl Read, delimiter: Delimiter) -> Names {
    let mut buf = Vec::new();
    let read = reader.read_to_end(&mut buf);
    let mut names = parse_names(&buf, delimiter);
    if let Err(source) = read {
        // An unterminated last name is one cut short by the error, as upstream's fgetc fails
        // while reading it; an earlier error such as a NUL byte ended the list before the
        // error was reached.
        if matches!(names.error, None | Some(Error::FileListUnterminated)) {
            names.error = Some(Error::ReadFileList {
                source: IoErrorNoCode::new(source),
            });
        }
    }
    names
}

/// File names read from a list of input file names.
#[derive(Debug)]
pub struct Names {
    /// The names in the list, in order, up to the error that ended it if any
    pub names: Vec<PathBuf>,
    /// The error that ended the list before its end, including an error in reading it, if
    /// any. Like upstream `xz`, which reads one name at a time, it is reported after the
    /// names before it are processed.
    pub error: Option<Error>,
}

/// List of input file names given with `--files` or `--files0`, opened but not yet read.
#[derive(Debug)]
pub struct NameList {
    /// Opened source of the list
    source: FileList,
    /// Delimiter of the names in the list
    delimiter: Delimiter,
    /// Path of the list, or `None` if it is read from standard input
    path: Option<PathBuf>,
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
            source,
            delimiter,
            path,
        })
    }

    /// Returns the path of the list, or `None` if it is read from standard input.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Reads the whole list and returns the file names in it, up to an error in reading it,
    /// which ends the list (see [`Names::error`]).
    pub fn read(self) -> Names {
        self.source.read(self.delimiter)
    }
}

/// Parses a list of file names, each terminated by `delimiter`.
///
/// Like upstream `xz`, empty names are skipped, and the list ends with an error at a last
/// name that isn't terminated, which is not returned, or at a NUL byte in a list of lines.
/// On non-Unix platforms, it also ends with an error at a name that is not valid UTF-8; this
/// error has no upstream counterpart, as upstream `xz` on Windows uses the bytes as they are.
fn parse_names(buf: &[u8], delimiter: Delimiter) -> Names {
    let terminator = delimiter.byte();
    let mut names = Vec::new();
    let mut rest = buf;
    let error = loop {
        let Some(end) = rest.iter().position(|&b| b == terminator || b == 0) else {
            break (!rest.is_empty()).then_some(Error::FileListUnterminated);
        };
        if rest[end] != terminator {
            break Some(Error::FileListNulCharacter);
        }

        let name = &rest[..end];
        rest = &rest[end + 1..];
        // Like upstream, which reads the list in text mode, a CRLF ends a line on Windows.
        #[cfg(windows)]
        let name = match delimiter {
            Delimiter::Line => name.strip_suffix(b"\r").unwrap_or(name),
            Delimiter::Nul => name,
        };
        if !name.is_empty() {
            match path_from_bytes(name) {
                Ok(name) => names.push(name),
                Err(source) => {
                    break Some(Error::ReadFileList {
                        source: IoErrorNoCode::new(source),
                    })
                }
            }
        }
    };

    Names { names, error }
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

    /// Test that line-delimited paths are parsed correctly.
    #[test]
    fn parses_line_delimited_paths_without_extra_copying_through_utf8() {
        let parsed = parse_names(b"alpha\nbeta\n\ngamma\n", Delimiter::Line);
        assert_eq!(
            parsed.names,
            vec![
                PathBuf::from("alpha"),
                PathBuf::from("beta"),
                PathBuf::from("gamma")
            ]
        );
        assert!(parsed.error.is_none());
    }

    /// Test that, like upstream, which reads the list in text mode, a CR before the LF is part
    /// of the name except on Windows, and that a CR elsewhere always is.
    #[test]
    fn keeps_carriage_return_before_newline_except_on_windows() {
        let parsed = parse_names(b"alpha\r\nbe\rta\n\r\n", Delimiter::Line);
        let expected: &[&str] = if cfg!(windows) {
            &["alpha", "be\rta"]
        } else {
            &["alpha\r", "be\rta", "\r"]
        };
        assert_eq!(
            parsed.names,
            expected.iter().map(PathBuf::from).collect::<Vec<_>>()
        );
        assert!(parsed.error.is_none());

        let parsed = parse_names(b"alpha\r\0", Delimiter::Nul);
        assert_eq!(parsed.names, vec![PathBuf::from("alpha\r")]);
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
            let read = read_names(FailingReader(buf), Delimiter::Line);
            assert_eq!(
                read.names,
                vec![PathBuf::from("alpha"), PathBuf::from("beta")]
            );
            assert!(matches!(
                read.error,
                Some(Error::ReadFileList { ref source })
                    if source.kind() == io::ErrorKind::PermissionDenied
            ));
        }

        // A NUL byte in a list of lines ends it before the error.
        let read = read_names(FailingReader(b"alpha\nbe\0ta\n"), Delimiter::Line);
        assert_eq!(read.names, vec![PathBuf::from("alpha")]);
        assert!(matches!(read.error, Some(Error::FileListNulCharacter)));
    }

    /// Test that NUL-delimited paths are parsed correctly.
    #[cfg(unix)]
    #[test]
    fn parses_nul_delimited_non_utf8_paths() {
        let parsed = parse_names(b"valid\0\0bad-\xFF-name\0", Delimiter::Nul);
        assert_eq!(parsed.names.len(), 2);
        assert_eq!(parsed.names[0], PathBuf::from("valid"));
        assert_eq!(parsed.names[1].as_os_str().as_bytes(), b"bad-\xFF-name");
        assert!(parsed.error.is_none());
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
            let parsed = parse_names(buf, delimiter);
            assert_eq!(parsed.names, vec![PathBuf::from("alpha")]);
            assert!(matches!(parsed.error, Some(Error::FileListUnterminated)));
        }
    }

    /// Test that, like upstream, a NUL byte in a list of lines ends the list with an error,
    /// and that the name before it is not returned.
    #[test]
    fn nul_byte_ends_list_of_lines_with_error() {
        let parsed = parse_names(b"alpha\nbeta\0\ngamma\n", Delimiter::Line);
        assert_eq!(parsed.names, vec![PathBuf::from("alpha")]);
        assert!(matches!(parsed.error, Some(Error::FileListNulCharacter)));
    }

    /// Test that a list file is opened right away but read only later.
    #[test]
    fn opens_list_before_reading_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("list");
        std::fs::write(&path, b"").unwrap();
        let list = NameList::open(&ListSource::File(path.clone()), Delimiter::Line).unwrap();
        std::fs::write(&path, b"alpha\nbeta\n").unwrap();
        assert_eq!(
            list.read().names,
            vec![PathBuf::from("alpha"), PathBuf::from("beta")]
        );
    }

    /// Test that a list of names is read from stdin for no file, and from the file otherwise
    /// with its delimiter.
    #[test]
    fn opens_name_list_with_delimiter() {
        let stdin = NameList::open(&ListSource::Stdin, Delimiter::Line).unwrap();
        assert!(matches!(stdin.source, FileList::Stdin));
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
            list.read().names,
            vec![PathBuf::from("alpha"), PathBuf::from("beta\n")]
        );
    }
}
