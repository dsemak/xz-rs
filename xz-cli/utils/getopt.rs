//! Command line parsing compatible with `getopt_long()`, which upstream `xz` uses.
//!
//! Like `getopt_long()` of the C library, or of GNU, which upstream ships for systems that
//! lack it:
//!
//! - Options are returned in the order they are given, so that the last of options that
//!   override each other wins, and options may be repeated.
//! - Short options may be clustered (`-dc9`), and the argument of a short option is either
//!   the rest of its cluster (`-T2`) or the next command line argument (`-T 2`). With the C
//!   library of Apple, a `-` in a cluster starts a long option (`-c-keep`, see
//!   [`LONG_OPTIONS_IN_CLUSTERS`]).
//! - Long options may be abbreviated to any unambiguous prefix (`--decomp`). Their required
//!   argument is either given after `=` (`--threads=2`) or as the next command line argument
//!   (`--threads 2`), while an optional argument can only be given after `=`.
//! - Options and operands may be mixed, unless `POSIXLY_CORRECT` asks for options to end at
//!   the first operand. `--` ends the options, and `-` is an operand.
//!
//! The errors are worded like those of the `getopt_long()` that upstream uses on the target
//! platform: that of the BSD C library on macOS and the BSDs, and that of GNU elsewhere.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Write};

/// Whether an option takes an argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HasArg {
    /// The option takes no argument.
    No,
    /// The option requires an argument.
    Required,
    /// The option takes an argument if one is attached to it with `=`.
    Optional,
}

/// A short option, like `-T` for which `name` is `b'T'`.
#[derive(Debug)]
pub(crate) struct ShortOption<T> {
    /// ASCII character that names the option
    pub(crate) name: u8,
    /// Whether the option takes an argument
    pub(crate) has_arg: HasArg,
    /// Identifier returned for the option
    pub(crate) id: T,
}

/// A long option, like `--threads` for which `name` is `"threads"`.
#[derive(Debug)]
pub(crate) struct LongOption<T> {
    /// Name of the option without the leading `--`
    pub(crate) name: &'static str,
    /// Whether the option takes an argument
    pub(crate) has_arg: HasArg,
    /// Identifier returned for the option. Long options with the same identifier and
    /// [`HasArg`] are aliases, so that a prefix of both of them isn't ambiguous.
    pub(crate) id: T,
}

/// A command line argument returned by [`Parser`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Arg<T> {
    /// An option with its identifier and argument, if any
    Option(T, Option<OsString>),
    /// An operand, i.e. an argument that isn't an option, like a file name
    Operand(OsString),
}

/// Invalid use of options, which `getopt_long()` reports.
///
/// The names are held as given, without the leading `--`, and like `getopt_long()`, they are
/// reported byte for byte (see [`Error::message`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Error {
    /// A long option that matches no option, as given with its argument, if any
    Unrecognized(Vec<u8>),
    /// A long option that is a prefix of several different options
    Ambiguous {
        /// The option as given, with its argument, if any
        given: Vec<u8>,
        /// The length of the name of the option as given, without the argument
        name_len: usize,
        /// The names of the options that the given one is a prefix of
        possibilities: Vec<&'static str>,
    },
    /// An argument was attached to a long option that takes none.
    ArgumentNotAllowed {
        /// The name of the option as given
        given: Vec<u8>,
        /// The full name of the option
        name: &'static str,
    },
    /// A long option requires an argument, but it is the last command line argument.
    ArgumentRequired {
        /// The name of the option as given
        given: Vec<u8>,
        /// The full name of the option
        name: &'static str,
    },
    /// A short option that matches no option, which may be any byte.
    InvalidShort(u8),
    /// A short option requires an argument, but it is the last command line argument.
    ShortArgumentRequired(u8),
    /// A cluster of short options ends with `-`, which starts a long option without a name
    /// (see [`LONG_OPTIONS_IN_CLUSTERS`]). The C library of Apple rejects it without a
    /// message, so that this error has none.
    MissingLongName,
}

/// Whether the errors are worded like the `getopt_long()` of the BSD C library, which
/// upstream uses on these platforms, rather than like that of GNU.
///
/// [`program_name`] and the tests of the messages in `tests/test_cli/xz/options.rs` repeat
/// this list.
pub(crate) const BSD_MESSAGES: bool = cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd"
));

/// Returns the name of the program that `getopt_long()` of the platform prints before its
/// messages, as bytes: in the BSD C library (see [`BSD_MESSAGES`]), `getprogname()`, a file
/// name without path that the C library takes from how the program is executed, and with
/// GNU `argv[0]`, which is `program`, the name in the other messages of the program (see
/// [`crate::progname`]).
pub(crate) fn program_name(program: &str) -> Vec<u8> {
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd"
    ))]
    {
        // SAFETY: `getprogname()` has no preconditions. It returns either NULL or a pointer
        // to a NUL-terminated string that lives as long as the process.
        let name = unsafe { libc::getprogname() };
        if !name.is_null() {
            // SAFETY: `name` is a valid NUL-terminated string (see above).
            return unsafe { std::ffi::CStr::from_ptr(name) }
                .to_bytes()
                .to_vec();
        }
    }
    program.as_bytes().to_vec()
}

/// Whether a `-` in a cluster of short options starts a long option named by the rest of the
/// cluster, like in `getopt_long()` of the C library of Apple, where `-c-keep` is `-c --keep`
/// and `-c-` is an error without a message ([`Error::MissingLongName`]), rather than being
/// an invalid short option like in that of GNU.
///
/// The other BSDs share this code of `getopt_long()`, but they are left out until the
/// behaviour of upstream there is verified, so that `-` stays an invalid short option.
const LONG_OPTIONS_IN_CLUSTERS: bool = cfg!(any(target_os = "macos", target_os = "ios"));

/// Whether the C library escapes the control characters in the messages of `getopt_long()`,
/// like that of Apple does when it prints them (see [`escape_controls`]).
const ESCAPED_CONTROLS: bool = cfg!(any(target_os = "macos", target_os = "ios"));

impl Error {
    /// Returns the message, which `getopt_long()` of the platform prints after the name of
    /// the program, as bytes, since the names are printed as given even if they aren't valid
    /// UTF-8. Like the BSD C library, it depends on whether `POSIXLY_CORRECT` is set (see
    /// [`Error::message_with`]).
    pub(crate) fn message(&self) -> Vec<u8> {
        self.message_with(std::env::var_os("POSIXLY_CORRECT").is_some())
    }

    /// Returns the message like [`Error::message`] with `POSIXLY_CORRECT` set if
    /// `posixly_correct` is `true` (see [`Error::message_bsd`]), whatever the environment of
    /// the process.
    pub(crate) fn message_with(&self, posixly_correct: bool) -> Vec<u8> {
        let message = if BSD_MESSAGES {
            self.message_bsd(posixly_correct)
        } else {
            self.message_gnu()
        };
        if ESCAPED_CONTROLS {
            escape_controls(&message)
        } else {
            message
        }
    }

    /// Prints the error to stderr like `getopt_long()` of the platform does, for the program
    /// named `program` in its other messages (see [`program_name`]).
    ///
    /// Like `getopt_long()`, the names in the message are printed as given, even if they
    /// aren't valid UTF-8, after the name it uses for the program, and nothing is printed
    /// for [`Error::MissingLongName`]. A failure to report the error can't be reported.
    pub(crate) fn report(&self, program: &str) {
        let message = self.message();
        if message.is_empty() {
            return;
        }
        let message = [&program_name(program), b": ".as_slice(), &message, b"\n"].concat();
        let _ = io::stderr().write_all(&message);
    }

    /// Returns the message of the BSD C library, which quotes names in `` `...' `` and names
    /// a long option as it is given.
    ///
    /// If `posixly_correct` is `true`, like the C library when `POSIXLY_CORRECT` is set, even
    /// to an empty value, an unknown short option is called illegal, the word of POSIX,
    /// rather than invalid, that of GNU.
    fn message_bsd(&self, posixly_correct: bool) -> Vec<u8> {
        let (start, name, end): (&str, &[u8], &str) = match self {
            Error::Unrecognized(given) => ("unrecognized option `--", given, "'"),
            Error::Ambiguous {
                given, name_len, ..
            } => ("option `--", &given[..*name_len], "' is ambiguous"),
            Error::ArgumentNotAllowed { given, .. } => {
                ("option `--", given, "' doesn't allow an argument")
            }
            Error::ArgumentRequired { given, .. } => {
                ("option `--", given, "' requires an argument")
            }
            Error::InvalidShort(name) => {
                let start = if posixly_correct {
                    "illegal option -- "
                } else {
                    "invalid option -- "
                };
                (start, std::slice::from_ref(name), "")
            }
            Error::ShortArgumentRequired(name) => (
                "option requires an argument -- ",
                std::slice::from_ref(name),
                "",
            ),
            Error::MissingLongName => return Vec::new(),
        };
        [start.as_bytes(), name, end.as_bytes()].concat()
    }

    /// Returns the message of GNU, which quotes names in `'...'`, names a long option by its
    /// full name once it is found, and lists the possibilities of an ambiguous one.
    fn message_gnu(&self) -> Vec<u8> {
        let (start, name, end): (&str, &[u8], &str) = match self {
            Error::Unrecognized(given) => ("unrecognized option '--", given, "'"),
            Error::Ambiguous { given, .. } => {
                ("option '--", given, "' is ambiguous; possibilities:")
            }
            Error::ArgumentNotAllowed { name, .. } => {
                ("option '--", name.as_bytes(), "' doesn't allow an argument")
            }
            Error::ArgumentRequired { name, .. } => {
                ("option '--", name.as_bytes(), "' requires an argument")
            }
            Error::InvalidShort(name) => ("invalid option -- '", std::slice::from_ref(name), "'"),
            Error::ShortArgumentRequired(name) => (
                "option requires an argument -- '",
                std::slice::from_ref(name),
                "'",
            ),
            Error::MissingLongName => return Vec::new(),
        };
        let mut message = [start.as_bytes(), name, end.as_bytes()].concat();
        if let Error::Ambiguous { possibilities, .. } = self {
            for name in possibilities {
                message.extend_from_slice(format!(" '--{name}'").as_bytes());
            }
        }
        message
    }
}

/// Returns `message` with the control characters other than tab and newline escaped, like
/// the C library of Apple prints the messages of `getopt_long()`: as `\a`, `\b`, `\v`, `\f`
/// and `\r`, or else as three octal digits like `\033`.
fn escape_controls(message: &[u8]) -> Vec<u8> {
    let mut escaped = Vec::with_capacity(message.len());
    for &byte in message {
        match byte {
            b'\t' | b'\n' | 0x20.. => escaped.push(byte),
            0x07 => escaped.extend_from_slice(b"\\a"),
            0x08 => escaped.extend_from_slice(b"\\b"),
            0x0b => escaped.extend_from_slice(b"\\v"),
            0x0c => escaped.extend_from_slice(b"\\f"),
            b'\r' => escaped.extend_from_slice(b"\\r"),
            _ => escaped.extend_from_slice(format!("\\{byte:03o}").as_bytes()),
        }
    }
    escaped
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.message()))
    }
}

impl std::error::Error for Error {}

/// Parser of command line arguments, which returns the options and operands in the order
/// they are given.
#[derive(Debug)]
pub(crate) struct Parser<'a, T> {
    /// Known short options
    short: &'a [ShortOption<T>],
    /// Known long options
    long: &'a [LongOption<T>],
    /// Arguments not parsed yet
    args: std::vec::IntoIter<OsString>,
    /// Argument with a cluster of short options that is being parsed, and the index of the
    /// next option in it
    cluster: Option<(OsString, usize)>,
    /// Whether the options have ended, so that the remaining arguments are operands
    options_ended: bool,
    /// Whether the options end at the first operand
    stop_at_operand: bool,
}

impl<'a, T: Copy + PartialEq> Parser<'a, T> {
    /// Creates a parser of the arguments `args`, which don't include the program name, with
    /// the options `short` and `long`.
    ///
    /// If `stop_at_operand` is `true`, like `getopt_long()` when `POSIXLY_CORRECT` is set,
    /// the options end at the first operand.
    pub(crate) fn new(
        short: &'a [ShortOption<T>],
        long: &'a [LongOption<T>],
        args: Vec<OsString>,
        stop_at_operand: bool,
    ) -> Self {
        Self {
            short,
            long,
            args: args.into_iter(),
            cluster: None,
            options_ended: false,
            stop_at_operand,
        }
    }

    /// Parses the short option at `index` in the cluster `arg`, or the long option that
    /// follows a `-` there (see [`LONG_OPTIONS_IN_CLUSTERS`]).
    fn short_option(&mut self, arg: OsString, index: usize) -> Result<Arg<T>, Error> {
        let bytes = arg.as_encoded_bytes();
        let name = bytes[index];
        let rest = index + 1;
        let has_rest = rest < bytes.len();

        if LONG_OPTIONS_IN_CLUSTERS && name == b'-' {
            if !has_rest {
                return Err(Error::MissingLongName);
            }
            return self.long_option(&arg, rest);
        }

        let Some(option) = self.short.iter().find(|option| option.name == name) else {
            if has_rest {
                self.cluster = Some((arg, rest));
            }
            return Err(Error::InvalidShort(name));
        };

        let value = match option.has_arg {
            HasArg::No => {
                if has_rest {
                    self.cluster = Some((arg, rest));
                }
                None
            }
            _ if has_rest => Some(tail(&arg, rest)),
            HasArg::Optional => None,
            HasArg::Required => match self.args.next() {
                Some(value) => Some(value),
                None => return Err(Error::ShortArgumentRequired(option.name)),
            },
        };
        Ok(Arg::Option(option.id, value))
    }

    /// Parses the long option whose name starts at the byte `start` of `arg`, after `--` or
    /// after a `-` in a cluster of short options.
    fn long_option(&mut self, arg: &OsStr, start: usize) -> Result<Arg<T>, Error> {
        let given = &arg.as_encoded_bytes()[start..];
        let (name, value_index) = match given.iter().position(|&byte| byte == b'=') {
            Some(index) => (&given[..index], Some(start + index + 1)),
            None => (given, None),
        };
        let given_name = || name.to_vec();

        let option = match self
            .long
            .iter()
            .find(|option| option.name.as_bytes() == name)
        {
            Some(option) => option,
            None => self.abbreviated_long_option(name, given)?,
        };

        let value = match (option.has_arg, value_index) {
            (HasArg::No, Some(_)) => {
                return Err(Error::ArgumentNotAllowed {
                    given: given_name(),
                    name: option.name,
                })
            }
            (_, Some(index)) => Some(tail(arg, index)),
            (HasArg::Required, None) => match self.args.next() {
                Some(value) => Some(value),
                None => {
                    return Err(Error::ArgumentRequired {
                        given: given_name(),
                        name: option.name,
                    })
                }
            },
            (_, None) => None,
        };
        Ok(Arg::Option(option.id, value))
    }

    /// Returns the long option that `name` is an unambiguous prefix of, where `given` is the
    /// whole option without the leading `--`.
    ///
    /// Like in `getopt_long()`, a prefix of several options is ambiguous unless they are
    /// aliases of the first of them.
    fn abbreviated_long_option(
        &self,
        name: &[u8],
        given: &[u8],
    ) -> Result<&'a LongOption<T>, Error> {
        let mut matches = self
            .long
            .iter()
            .filter(|option| option.name.as_bytes().starts_with(name));

        let Some(first) = matches.next() else {
            return Err(Error::Unrecognized(given.to_vec()));
        };
        let others: Vec<_> = matches
            .filter(|option| option.has_arg != first.has_arg || option.id != first.id)
            .map(|option| option.name)
            .collect();
        if others.is_empty() {
            return Ok(first);
        }
        Err(Error::Ambiguous {
            given: given.to_vec(),
            name_len: name.len(),
            possibilities: std::iter::once(first.name).chain(others).collect(),
        })
    }
}

impl<T: Copy + PartialEq> Iterator for Parser<'_, T> {
    type Item = Result<Arg<T>, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some((arg, index)) = self.cluster.take() {
            return Some(self.short_option(arg, index));
        }

        let arg = self.args.next()?;
        if self.options_ended {
            return Some(Ok(Arg::Operand(arg)));
        }
        let bytes = arg.as_encoded_bytes();
        if bytes == b"--" {
            self.options_ended = true;
            return self.args.next().map(|arg| Ok(Arg::Operand(arg)));
        }
        if bytes.starts_with(b"--") {
            return Some(self.long_option(&arg, 2));
        }
        if bytes.len() > 1 && bytes[0] == b'-' {
            return Some(self.short_option(arg, 1));
        }
        if self.stop_at_operand {
            self.options_ended = true;
        }
        Some(Ok(Arg::Operand(arg)))
    }
}

/// Returns the part of `arg` from the byte `index` on, which must follow an ASCII character.
fn tail(arg: &OsStr, index: usize) -> OsString {
    let bytes = arg.as_encoded_bytes();
    // Checked in release builds too: the safety of the split below depends on it.
    assert!(index > 0 && bytes[index - 1].is_ascii());
    // SAFETY: the bytes come from `arg`, and splitting right after an ASCII byte yields a
    // valid encoded string, since ASCII never occurs inside a multi-byte character.
    unsafe { OsStr::from_encoded_bytes_unchecked(&bytes[index..]) }.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Identifiers of the test options.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Opt {
        Decompress,
        Stdout,
        Threads,
        Files,
        Memlimit,
        MemlimitCompress,
    }

    const SHORT: &[ShortOption<Opt>] = &[
        ShortOption {
            name: b'd',
            has_arg: HasArg::No,
            id: Opt::Decompress,
        },
        ShortOption {
            name: b'c',
            has_arg: HasArg::No,
            id: Opt::Stdout,
        },
        ShortOption {
            name: b'T',
            has_arg: HasArg::Required,
            id: Opt::Threads,
        },
    ];

    const LONG: &[LongOption<Opt>] = &[
        LongOption {
            name: "decompress",
            has_arg: HasArg::No,
            id: Opt::Decompress,
        },
        LongOption {
            name: "uncompress",
            has_arg: HasArg::No,
            id: Opt::Decompress,
        },
        LongOption {
            name: "stdout",
            has_arg: HasArg::No,
            id: Opt::Stdout,
        },
        LongOption {
            name: "threads",
            has_arg: HasArg::Required,
            id: Opt::Threads,
        },
        LongOption {
            name: "files",
            has_arg: HasArg::Optional,
            id: Opt::Files,
        },
        LongOption {
            name: "memlimit-compress",
            has_arg: HasArg::Required,
            id: Opt::MemlimitCompress,
        },
        LongOption {
            name: "memlimit",
            has_arg: HasArg::Required,
            id: Opt::Memlimit,
        },
        LongOption {
            name: "memory",
            has_arg: HasArg::Required,
            id: Opt::Memlimit,
        },
    ];

    fn parse_with(args: &[&str], stop_at_operand: bool) -> Vec<Result<Arg<Opt>, Error>> {
        let args = args.iter().map(OsString::from).collect();
        Parser::new(SHORT, LONG, args, stop_at_operand).collect()
    }

    fn parse(args: &[&str]) -> Vec<Result<Arg<Opt>, Error>> {
        parse_with(args, false)
    }

    fn option(id: Opt, value: Option<&str>) -> Result<Arg<Opt>, Error> {
        Ok(Arg::Option(id, value.map(OsString::from)))
    }

    fn operand(value: &str) -> Result<Arg<Opt>, Error> {
        Ok(Arg::Operand(OsString::from(value)))
    }

    /// Clustered short options are returned one by one, and an option argument is the rest
    /// of the cluster or the next argument, even if it starts with `-`.
    #[test]
    fn short_options() {
        assert_eq!(
            parse(&["-dcT2", "-T", "-3", "-dT"]),
            [
                option(Opt::Decompress, None),
                option(Opt::Stdout, None),
                option(Opt::Threads, Some("2")),
                option(Opt::Threads, Some("-3")),
                option(Opt::Decompress, None),
                Err(Error::ShortArgumentRequired(b'T')),
            ]
        );
        assert_eq!(
            parse(&["-dxc"]),
            [
                option(Opt::Decompress, None),
                Err(Error::InvalidShort(b'x')),
                option(Opt::Stdout, None),
            ]
        );
    }

    /// Long options take an argument after `=` or, if it is required, as the next argument.
    #[test]
    fn long_options() {
        assert_eq!(
            parse(&[
                "--threads=2",
                "--threads",
                "--stdout",
                "--files",
                "x",
                "--files=y"
            ]),
            [
                option(Opt::Threads, Some("2")),
                option(Opt::Threads, Some("--stdout")),
                option(Opt::Files, None),
                operand("x"),
                option(Opt::Files, Some("y")),
            ]
        );
        assert_eq!(
            parse(&["--stdout=1", "--std=", "--threads=", "--thr"]),
            [
                Err(Error::ArgumentNotAllowed {
                    given: "stdout".into(),
                    name: "stdout"
                }),
                Err(Error::ArgumentNotAllowed {
                    given: "std".into(),
                    name: "stdout"
                }),
                option(Opt::Threads, Some("")),
                Err(Error::ArgumentRequired {
                    given: "thr".into(),
                    name: "threads"
                }),
            ]
        );
    }

    /// Long options may be abbreviated unless that is ambiguous, which aliases are not.
    #[test]
    fn abbreviated_long_options() {
        assert_eq!(
            parse(&[
                "--decomp",
                "--un",
                "--memlimit",
                "1",
                "--memo=2",
                "--mem=3",
                "--bogus=1"
            ]),
            [
                option(Opt::Decompress, None),
                option(Opt::Decompress, None),
                option(Opt::Memlimit, Some("1")),
                option(Opt::Memlimit, Some("2")),
                Err(Error::Ambiguous {
                    given: "mem=3".into(),
                    name_len: 3,
                    possibilities: vec!["memlimit-compress", "memlimit", "memory"],
                }),
                Err(Error::Unrecognized("bogus=1".into())),
            ]
        );
        assert_eq!(
            parse(&["--memlimit-c=1", "--memlimit-c"]),
            [
                option(Opt::MemlimitCompress, Some("1")),
                Err(Error::ArgumentRequired {
                    given: "memlimit-c".into(),
                    name: "memlimit-compress"
                }),
            ]
        );
    }

    /// With the C library of Apple, a `-` in a cluster of short options starts a long option
    /// named by the rest of the cluster, which takes an argument like after `--`, and a `-`
    /// that ends the cluster is an error. Elsewhere, it is an invalid short option.
    #[test]
    fn long_options_in_clusters() {
        if !LONG_OPTIONS_IN_CLUSTERS {
            assert_eq!(
                parse(&["-c-d", "-d-"]),
                [
                    option(Opt::Stdout, None),
                    Err(Error::InvalidShort(b'-')),
                    option(Opt::Decompress, None),
                    option(Opt::Decompress, None),
                    Err(Error::InvalidShort(b'-')),
                ]
            );
            return;
        }
        assert_eq!(
            parse(&[
                "-c-std",
                "-d-threads",
                "2",
                "-c-thr=3",
                "-T1-x",
                "-d-mem",
                "-c--x",
                "-c-",
            ]),
            [
                option(Opt::Stdout, None),
                option(Opt::Stdout, None),
                option(Opt::Decompress, None),
                option(Opt::Threads, Some("2")),
                option(Opt::Stdout, None),
                option(Opt::Threads, Some("3")),
                option(Opt::Threads, Some("1-x")),
                option(Opt::Decompress, None),
                Err(Error::Ambiguous {
                    given: "mem".into(),
                    name_len: 3,
                    possibilities: vec!["memlimit-compress", "memlimit", "memory"],
                }),
                option(Opt::Stdout, None),
                Err(Error::Unrecognized("-x".into())),
                option(Opt::Stdout, None),
                Err(Error::MissingLongName),
            ]
        );
        assert_eq!(
            parse(&["-d-std=1", "-c-thr"]),
            [
                option(Opt::Decompress, None),
                Err(Error::ArgumentNotAllowed {
                    given: "std".into(),
                    name: "stdout"
                }),
                option(Opt::Stdout, None),
                Err(Error::ArgumentRequired {
                    given: "thr".into(),
                    name: "threads"
                }),
            ]
        );
        assert!(Error::MissingLongName.message_with(false).is_empty());
    }

    /// Options and operands may be mixed, and `--` ends the options while `-` is an operand.
    #[test]
    fn operands() {
        assert_eq!(
            parse(&["a", "-d", "-", "b", "--", "-c", "--"]),
            [
                operand("a"),
                option(Opt::Decompress, None),
                operand("-"),
                operand("b"),
                operand("-c"),
                operand("--"),
            ]
        );
        assert_eq!(
            parse_with(&["-d", "a", "-c", "--"], true),
            [
                option(Opt::Decompress, None),
                operand("a"),
                operand("-c"),
                operand("--"),
            ]
        );
    }

    /// The errors are worded like `getopt_long()` of the platform words them.
    #[test]
    fn error_messages() {
        let ambiguous = Error::Ambiguous {
            given: "mem=3".into(),
            name_len: 3,
            possibilities: vec!["memlimit", "memory"],
        };
        let not_allowed = Error::ArgumentNotAllowed {
            given: "kee".into(),
            name: "keep",
        };
        let required = Error::ArgumentRequired {
            given: "thr".into(),
            name: "threads",
        };
        let cases = [
            (
                Error::Unrecognized("bogus=1".into()),
                "unrecognized option `--bogus=1'",
                "unrecognized option '--bogus=1'",
            ),
            (
                ambiguous,
                "option `--mem' is ambiguous",
                "option '--mem=3' is ambiguous; possibilities: '--memlimit' '--memory'",
            ),
            (
                not_allowed,
                "option `--kee' doesn't allow an argument",
                "option '--keep' doesn't allow an argument",
            ),
            (
                required,
                "option `--thr' requires an argument",
                "option '--threads' requires an argument",
            ),
            (
                Error::InvalidShort(b'Z'),
                "invalid option -- Z",
                "invalid option -- 'Z'",
            ),
            (
                Error::ShortArgumentRequired(b'T'),
                "option requires an argument -- T",
                "option requires an argument -- 'T'",
            ),
        ];
        for (error, bsd, gnu) in cases {
            let expected = if BSD_MESSAGES { bsd } else { gnu };
            assert_eq!(error.message_with(false), expected.as_bytes(), "{error:?}");
        }
    }

    /// Like with `POSIXLY_CORRECT` set, the BSD C library calls an unknown short option
    /// illegal rather than invalid, and words the other messages the same.
    #[test]
    fn error_messages_posixly_correct() {
        let cases = [
            (
                Error::InvalidShort(b'Z'),
                "invalid option -- Z",
                "illegal option -- Z",
            ),
            (
                Error::Unrecognized(b"bogus".to_vec()),
                "unrecognized option `--bogus'",
                "unrecognized option `--bogus'",
            ),
            (
                Error::ShortArgumentRequired(b'T'),
                "option requires an argument -- T",
                "option requires an argument -- T",
            ),
        ];
        for (error, default, posixly_correct) in cases {
            assert_eq!(error.message_bsd(false), default.as_bytes(), "{error:?}");
            assert_eq!(
                error.message_bsd(true),
                posixly_correct.as_bytes(),
                "{error:?}"
            );
        }
    }

    /// The names in the messages are kept as given, and the C library of Apple escapes the
    /// control characters in them other than tab and newline.
    #[test]
    fn error_messages_keep_bytes() {
        /// Checks that `error` has the message `apple` with the C library of Apple, `bsd`
        /// with the other BSD C libraries and `gnu` elsewhere.
        fn check(error: &Error, apple: &[u8], bsd: &[u8], gnu: &[u8]) {
            let expected = if ESCAPED_CONTROLS {
                apple
            } else if BSD_MESSAGES {
                bsd
            } else {
                gnu
            };
            assert_eq!(error.message_with(false), expected, "{error:?}");
        }

        check(
            &Error::InvalidShort(0xc3),
            b"invalid option -- \xc3",
            b"invalid option -- \xc3",
            b"invalid option -- '\xc3'",
        );
        check(
            &Error::InvalidShort(0x01),
            b"invalid option -- \\001",
            b"invalid option -- \x01",
            b"invalid option -- '\x01'",
        );
        check(
            &Error::Unrecognized(b"a\x07\x08\t\n\x0b\x0c\r\x1b\x7f\\\xff".to_vec()),
            b"unrecognized option `--a\\a\\b\t\n\\v\\f\\r\\033\x7f\\\xff'",
            b"unrecognized option `--a\x07\x08\t\n\x0b\x0c\r\x1b\x7f\\\xff'",
            b"unrecognized option '--a\x07\x08\t\n\x0b\x0c\r\x1b\x7f\\\xff'",
        );
    }

    /// Arguments that aren't valid Unicode are kept as they are.
    #[cfg(unix)]
    #[test]
    fn non_unicode_arguments() {
        use std::os::unix::ffi::OsStrExt;

        let value = OsStr::from_bytes(b"\xff.x");
        let args = vec![
            OsString::from(OsStr::from_bytes(b"--files=\xff.x")),
            OsString::from(OsStr::from_bytes(b"-T\xff.x")),
            value.to_owned(),
            OsString::from(OsStr::from_bytes(b"-\xff")),
        ];
        let parsed: Vec<_> = Parser::new(SHORT, LONG, args, false).collect();
        assert_eq!(
            parsed,
            [
                Ok(Arg::Option(Opt::Files, Some(value.to_owned()))),
                Ok(Arg::Option(Opt::Threads, Some(value.to_owned()))),
                Ok(Arg::Operand(value.to_owned())),
                Err(Error::InvalidShort(0xff)),
            ]
        );
    }
}
