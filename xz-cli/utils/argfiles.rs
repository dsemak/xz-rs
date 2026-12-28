//! Reading input file names from `--files` / `--files0` lists.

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
    /// One filename per line (`\n`). A `\r` before the `\n` is part of the name except on
    /// Windows, where C text mode would strip it. Other text mode effects (CRLF in
    /// NUL-terminated names, Ctrl-Z as end of file) are not emulated.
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

/// Where a `--files`/`--files0` list is read from. Standard input is used only without
/// `=FILE`, so `--files=-` names a file called `-`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListSource {
    /// The list is read from standard input (no `=FILE`).
    Stdin,
    /// The list is read from this file, which may be named `-`.
    File(PathBuf),
}

/// Opened list source. The file is opened during argument parsing, so an unopenable list is
/// reported up front, but read only later.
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

/// A `--files`/`--files0` list, read lazily one name per iteration.
///
/// Each file is processed before the next name is read, so a list that is still being
/// written (or never ends) works as names arrive.
///
/// Empty names are skipped. Iteration ends with an error at an unterminated last name (not
/// yielded), at a NUL in a line list, or on a read error. On non-Unix platforms a non-UTF-8
/// name is also an error (XZ Utils on Windows would use the raw bytes).
///
/// Iteration ends silently once an abort signal is caught (see
/// [`crate::install_signal_handlers`]); the signal also interrupts a blocking read.
#[derive(Debug)]
pub struct NameList {
    /// Opened source of the list
    reader: BufReader<FileList>,
    /// Delimiter of the names in the list
    delimiter: Delimiter,
    /// Path of the list, or `None` if it is read from standard input
    path: Option<PathBuf>,
    /// Buffer for the name being read, reused across names
    name: Vec<u8>,
    /// Whether the list has ended
    ended: bool,
}

impl NameList {
    /// Opens a list of names separated by `delimiter`.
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

/// Reads the next non-empty name into `name` and returns it (see [`NameList`]).
///
/// # Returns
///
/// `Ok(None)` at the end of the list or once an abort signal has been caught.
fn read_name(
    reader: &mut impl BufRead,
    delimiter: Delimiter,
    name: &mut Vec<u8>,
) -> Result<Option<PathBuf>, Error> {
    let terminator = delimiter.byte();
    name.clear();
    loop {
        // A signal caught between this check and the read is noticed only once the read
        // returns, as in XZ Utils.
        if signals::user_abort() {
            return Ok(None);
        }
        let available = match reader.fill_buf() {
            Ok(available) => available,
            // Non-abort signals (e.g. progress requests) interrupt reads too.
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

        // Emulate C text mode on Windows: CRLF ends a line.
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

/// Converts name bytes to a `PathBuf`. Unix keeps arbitrary bytes; elsewhere they must be
/// UTF-8.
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

    /// Reads all names like [`NameList`], returning them and the terminating error, if any.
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

    /// Test that a CR before LF is part of the name except on Windows, and elsewhere always
    /// is.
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

    /// Test that a read error ends the list after the complete names, dropping a partial
    /// one.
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

    /// Reader that returns one chunk per read, each preceded by an
    /// [`io::ErrorKind::Interrupted`] failure.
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

    /// Test that reads interrupted by non-abort signals are retried.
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

    /// Test that an unterminated last name is an error and isn't returned.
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

    /// Test that a NUL in a line list is an error and the name before it isn't returned.
    #[test]
    fn nul_byte_ends_list_of_lines_with_error() {
        let (names, error) = read_names(&b"alpha\nbeta\0\ngamma\n"[..], Delimiter::Line);
        assert_eq!(names, vec![PathBuf::from("alpha")]);
        assert!(matches!(error, Some(Error::FileListNulCharacter)));
    }

    /// Test that the list is read only as far as names are requested, and not after it
    /// ended.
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
