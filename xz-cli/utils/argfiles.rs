//! Utilities for reading file names from `--files` / `--files0`.
//!
//! The `xz` supports supplying input file names via a separate stream
//! (either newline-delimited or NUL-delimited). This module provides the shared
//! logic to read and parse such lists.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

/// Delimiter used to separate file names in an argument file list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delimiter {
    /// One filename per line (`\n`). A trailing `\r` is stripped (CRLF support).
    Line,
    /// NUL-terminated filenames (`\0`).
    Nul,
}

/// Source of a list of input file names, opened but not yet read.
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
    /// Opens the list of input file names in `path`, or stdin if it is `None`.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be opened.
    fn open(path: Option<&Path>) -> io::Result<Self> {
        match path {
            None => Ok(Self::Stdin),
            Some(path) => File::open(path).map(Self::File),
        }
    }

    /// Reads the whole list and returns the file names in it.
    ///
    /// # Errors
    ///
    /// Returns an error if the list cannot be read.
    fn read(self, delimiter: Delimiter) -> io::Result<Vec<PathBuf>> {
        let mut buf = Vec::new();
        match self {
            Self::Stdin => io::stdin().lock().read_to_end(&mut buf)?,
            Self::File(mut file) => file.read_to_end(&mut buf)?,
        };

        match delimiter {
            Delimiter::Line => parse_line_delimited(&buf),
            Delimiter::Nul => parse_nul_delimited(&buf),
        }
    }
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
    /// Opens the list of input file names separated by `delimiter` in `path`, which is read
    /// from stdin if it is `-`.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be opened.
    pub fn open(path: &Path, delimiter: Delimiter) -> io::Result<Self> {
        let path = (path != Path::new("-")).then(|| path.to_path_buf());
        let source = FileList::open(path.as_deref())?;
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
    pub fn read(self) -> io::Result<Vec<PathBuf>> {
        self.source.read(self.delimiter)
    }
}

/// Parse a line-delimited list of file names.
fn parse_line_delimited(buf: &[u8]) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for line in buf.split(|b| *b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        out.push(path_from_bytes(line)?);
    }

    Ok(out)
}

/// Parse a NUL-delimited list of file names.
fn parse_nul_delimited(buf: &[u8]) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for part in buf.split(|b| *b == 0) {
        if part.is_empty() {
            continue;
        }
        out.push(path_from_bytes(part)?);
    }

    Ok(out)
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
        let parsed = parse_line_delimited(b"alpha\nbeta\r\ngamma\n").unwrap();
        assert_eq!(
            parsed,
            vec![
                PathBuf::from("alpha"),
                PathBuf::from("beta"),
                PathBuf::from("gamma")
            ]
        );
    }

    /// Test that NUL-delimited paths are parsed correctly.
    #[cfg(unix)]
    #[test]
    fn parses_nul_delimited_non_utf8_paths() {
        let parsed = parse_nul_delimited(b"valid\0bad-\xFF-name\0").unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0], PathBuf::from("valid"));
        assert_eq!(parsed[1].as_os_str().as_bytes(), b"bad-\xFF-name");
    }

    /// Test that the list is read from stdin for no path, and that a list file is opened
    /// right away but read only later.
    #[test]
    fn opens_list_before_reading_it() {
        assert!(matches!(FileList::open(None).unwrap(), FileList::Stdin));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("list");
        assert_eq!(
            FileList::open(Some(&path)).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        std::fs::write(&path, b"").unwrap();
        let list = FileList::open(Some(&path)).unwrap();
        std::fs::write(&path, b"alpha\nbeta\n").unwrap();
        assert_eq!(
            list.read(Delimiter::Line).unwrap(),
            vec![PathBuf::from("alpha"), PathBuf::from("beta")]
        );
    }

    /// Test that a list of names is read from stdin for `-`, and from the file otherwise
    /// with its delimiter.
    #[test]
    fn opens_name_list_with_delimiter() {
        let stdin = NameList::open(Path::new("-"), Delimiter::Line).unwrap();
        assert!(matches!(stdin.source, FileList::Stdin));
        assert_eq!(stdin.path(), None);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("list");
        assert_eq!(
            NameList::open(&path, Delimiter::Nul).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        std::fs::write(&path, b"alpha\0beta\n\0").unwrap();
        let list = NameList::open(&path, Delimiter::Nul).unwrap();
        assert_eq!(list.path(), Some(path.as_path()));
        assert_eq!(
            list.read().unwrap(),
            vec![PathBuf::from("alpha"), PathBuf::from("beta\n")]
        );
    }
}
