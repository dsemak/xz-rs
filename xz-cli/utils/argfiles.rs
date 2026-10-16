//! Utilities for reading file names from `--files` / `--files0`.
//!
//! The `xz` supports supplying input file names via a separate stream
//! (either newline-delimited or NUL-delimited). This module provides the shared
//! logic to read and parse such lists.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

use crate::error::{Error, IoErrorNoCode};

/// Value that the command line parser gives `--files` and `--files0` when they are used
/// without `=FILE`, in which case the list is read from standard input.
///
/// A command line argument cannot contain a NUL byte, so unlike `-`, which upstream `xz`
/// opens as a file in `--files=-`, this never stands for a file.
pub const STDIN_LIST_ARG: &str = "\0";

/// Delimiter used to separate file names in an argument file list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delimiter {
    /// One filename per line (`\n`). A trailing `\r` is stripped (CRLF support).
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListSource {
    /// The list is read from standard input (no `=FILE`).
    Stdin,
    /// The list is read from this file, which may be named `-`.
    File(PathBuf),
}

impl ListSource {
    /// Returns the source of the list for the value `arg` of `--files` or `--files0`, which
    /// is [`STDIN_LIST_ARG`] if the option is used without `=FILE`.
    pub fn from_arg(arg: OsString) -> Self {
        if arg == OsStr::new(STDIN_LIST_ARG) {
            Self::Stdin
        } else {
            Self::File(PathBuf::from(arg))
        }
    }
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
    /// Reads the whole list and returns the file names in it.
    ///
    /// # Errors
    ///
    /// Returns an error if the list cannot be read.
    fn read(self, delimiter: Delimiter) -> io::Result<Names> {
        let mut buf = Vec::new();
        match self {
            Self::Stdin => io::stdin().lock().read_to_end(&mut buf)?,
            Self::File(mut file) => file.read_to_end(&mut buf)?,
        };

        parse_names(&buf, delimiter)
    }
}

/// File names read from a list of input file names.
#[derive(Debug)]
pub struct Names {
    /// The names in the list, in order, up to the error that ended it if any
    pub names: Vec<PathBuf>,
    /// The error that ended the list before its end, if any. Like upstream `xz`, which
    /// reads one name at a time, it is reported after the names before it are processed.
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

    /// Reads the whole list and returns the file names in it.
    ///
    /// # Errors
    ///
    /// Returns an error if the list cannot be read.
    pub fn read(self) -> io::Result<Names> {
        self.source.read(self.delimiter)
    }
}

/// Parses a list of file names, each terminated by `delimiter`.
///
/// Like upstream `xz`, empty names are skipped, and the list ends with an error at a last
/// name that isn't terminated, which is not returned, or at a NUL byte in a list of lines.
///
/// # Errors
///
/// Returns an error if a name is not valid UTF-8 on non-Unix platforms.
fn parse_names(buf: &[u8], delimiter: Delimiter) -> io::Result<Names> {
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
        let name = match delimiter {
            Delimiter::Line => name.strip_suffix(b"\r").unwrap_or(name),
            Delimiter::Nul => name,
        };
        if !name.is_empty() {
            names.push(path_from_bytes(name)?);
        }
    };

    Ok(Names { names, error })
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
        let parsed = parse_names(b"alpha\nbeta\r\n\ngamma\n", Delimiter::Line).unwrap();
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

    /// Test that NUL-delimited paths are parsed correctly.
    #[cfg(unix)]
    #[test]
    fn parses_nul_delimited_non_utf8_paths() {
        let parsed = parse_names(b"valid\0\0bad-\xFF-name\0", Delimiter::Nul).unwrap();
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
            let parsed = parse_names(buf, delimiter).unwrap();
            assert_eq!(parsed.names, vec![PathBuf::from("alpha")]);
            assert!(matches!(parsed.error, Some(Error::FileListUnterminated)));
        }
    }

    /// Test that, like upstream, a NUL byte in a list of lines ends the list with an error,
    /// and that the name before it is not returned.
    #[test]
    fn nul_byte_ends_list_of_lines_with_error() {
        let parsed = parse_names(b"alpha\nbeta\0\ngamma\n", Delimiter::Line).unwrap();
        assert_eq!(parsed.names, vec![PathBuf::from("alpha")]);
        assert!(matches!(parsed.error, Some(Error::FileListNulCharacter)));
    }

    /// Test that only the value given for `--files` or `--files0` without `=FILE` stands
    /// for standard input, so that `-` is a file.
    #[test]
    fn list_source_is_stdin_only_without_file() {
        assert_eq!(
            ListSource::from_arg(OsString::from(STDIN_LIST_ARG)),
            ListSource::Stdin
        );
        assert_eq!(
            ListSource::from_arg(OsString::from("-")),
            ListSource::File(PathBuf::from("-"))
        );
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
            list.read().unwrap().names,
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
            list.read().unwrap().names,
            vec![PathBuf::from("alpha"), PathBuf::from("beta\n")]
        );
    }
}
