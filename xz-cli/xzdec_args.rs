//! Command line of the small decompressors `xzdec` and `lzmadec`, which is parsed like upstream
//! does with `getopt_long()` (see [`crate::utils::getopt`]).

use std::ffi::OsString;
use std::path::PathBuf;
use std::process;

use crate::utils::getopt::{self, Arg, HasArg, LongOption, Parser, ShortOption};

/// The options of `xzdec` and `lzmadec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opt {
    /// `-c`, `--stdout`, `--to-stdout`, `-d`, `--decompress`, `--uncompress`, `-k`, `--keep`,
    /// `-Q` and `--no-warn`, which are accepted for compatibility with `xz` and ignored
    Ignored,
    /// `-q`, `--quiet`
    Quiet,
    /// `-h`, `--help`
    Help,
    /// `-V`, `--version`
    Version,
}

/// The short options, like those of upstream.
const SHORT_OPTIONS: &[ShortOption<Opt>] = &[
    short(b'c', Opt::Ignored),
    short(b'd', Opt::Ignored),
    short(b'k', Opt::Ignored),
    short(b'h', Opt::Help),
    short(b'q', Opt::Quiet),
    short(b'Q', Opt::Ignored),
    short(b'V', Opt::Version),
];

/// The long options, in the order of upstream.
const LONG_OPTIONS: &[LongOption<Opt>] = &[
    long("stdout", Opt::Ignored),
    long("to-stdout", Opt::Ignored),
    long("decompress", Opt::Ignored),
    long("uncompress", Opt::Ignored),
    long("keep", Opt::Ignored),
    long("quiet", Opt::Quiet),
    long("no-warn", Opt::Ignored),
    long("help", Opt::Help),
    long("version", Opt::Version),
];

/// Returns the short option `name`, which takes no argument, like all options of `xzdec`.
const fn short(name: u8, id: Opt) -> ShortOption<Opt> {
    ShortOption {
        name,
        has_arg: HasArg::No,
        id,
    }
}

/// Returns the long option `name`, which takes no argument, like all options of `xzdec`.
const fn long(name: &'static str, id: Opt) -> LongOption<Opt> {
    LongOption {
        name,
        has_arg: HasArg::No,
        id,
    }
}

/// What the command line of `xzdec` or `lzmadec` asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum XzdecCommand {
    /// Decompress the files, or standard input if there are none
    Decompress(Vec<PathBuf>),
    /// Print the help text
    Help,
    /// Print the version
    Version,
}

/// The parsed command line of `xzdec` or `lzmadec`.
#[derive(Debug, PartialEq, Eq)]
pub struct XzdecArgs {
    /// What the command line asks for
    pub command: XzdecCommand,
    /// Number of `-q` given, up to the `-h` or `-V` that ends the parsing, the second of
    /// which suppresses errors
    pub quiet: u8,
}

/// Parses the command line arguments of this process as those of `xzdec` or `lzmadec` named
/// `program` in messages, like upstream, where the options end at the first operand if
/// `POSIXLY_CORRECT` is set.
///
/// Like upstream, the first `-h` or `-V` is acted upon without parsing the rest, and an
/// invalid option is reported like `getopt_long()` does, even after `-qq`, and the program
/// exits with status 1.
pub fn parse_xzdec_args(program: &str) -> XzdecArgs {
    let args = std::env::args_os().skip(1).collect();
    let stop_at_operand = std::env::var_os("POSIXLY_CORRECT").is_some();
    match parse_args(args, stop_at_operand) {
        Ok(args) => args,
        Err(error) => {
            error.report(program);
            process::exit(1);
        }
    }
}

/// Parses the arguments `args` of `xzdec` or `lzmadec` like `getopt_long()`, where the
/// options end at the first operand if `stop_at_operand` is `true`.
///
/// # Errors
///
/// Returns the first invalid use of options.
fn parse_args(args: Vec<OsString>, stop_at_operand: bool) -> Result<XzdecArgs, getopt::Error> {
    let mut files = Vec::new();
    let mut quiet: u8 = 0;
    for arg in Parser::new(SHORT_OPTIONS, LONG_OPTIONS, args, stop_at_operand) {
        let command = match arg? {
            Arg::Option(Opt::Ignored, _) => continue,
            Arg::Option(Opt::Quiet, _) => {
                quiet = quiet.saturating_add(1);
                continue;
            }
            Arg::Option(Opt::Help, _) => XzdecCommand::Help,
            Arg::Option(Opt::Version, _) => XzdecCommand::Version,
            Arg::Operand(file) => {
                files.push(PathBuf::from(file));
                continue;
            }
        };
        return Ok(XzdecArgs { command, quiet });
    }
    Ok(XzdecArgs {
        command: XzdecCommand::Decompress(files),
        quiet,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns what the arguments `args` ask for.
    fn parse(args: &[&str], stop_at_operand: bool) -> Result<XzdecArgs, getopt::Error> {
        parse_args(args.iter().map(OsString::from).collect(), stop_at_operand)
    }

    /// Returns the command to decompress `files` after `quiet` times `-q`.
    fn decompress(files: &[&str], quiet: u8) -> XzdecArgs {
        XzdecArgs {
            command: XzdecCommand::Decompress(files.iter().map(PathBuf::from).collect()),
            quiet,
        }
    }

    /// Test that the options of `xz` that upstream `xzdec` accepts are ignored, including
    /// abbreviated long ones, and that `-q` is counted.
    #[test]
    fn compatibility_options_are_ignored() {
        assert_eq!(
            parse(
                &["-dkcQ", "a", "--to", "--un", "--decomp", "--st", "--no"],
                false
            ),
            Ok(decompress(&["a"], 0))
        );
        assert_eq!(
            parse(&["-qkq", "--qu", "-", "", "-q"], false),
            Ok(decompress(&["-", ""], 4))
        );
    }

    /// Test that the first `-h` or `-V` wins without parsing the rest, after counting the
    /// `-q` before it.
    #[test]
    fn first_help_or_version_wins() {
        for (args, command, quiet) in [
            (&["-h", "-x"][..], XzdecCommand::Help, 0),
            (&["--he", "-V"], XzdecCommand::Help, 0),
            (&["-qVh"], XzdecCommand::Version, 1),
            (&["a", "-qq", "--vers", "--bogus"], XzdecCommand::Version, 2),
        ] {
            assert_eq!(
                parse(args, false),
                Ok(XzdecArgs { command, quiet }),
                "{args:?}"
            );
        }
    }

    /// Test that the options of `xz` that upstream `xzdec` lacks are invalid, including the
    /// memory usage limit, and that options take no argument.
    #[test]
    fn other_options_are_invalid() {
        for (args, error) in [
            (&["-M1MiB"][..], getopt::Error::InvalidShort(b'M')),
            (&["-v"], getopt::Error::InvalidShort(b'v')),
            (&["-x", "-h"], getopt::Error::InvalidShort(b'x')),
            (
                &["--memlimit=1"],
                getopt::Error::Unrecognized(b"memlimit=1".to_vec()),
            ),
            (
                &["--memory"],
                getopt::Error::Unrecognized(b"memory".to_vec()),
            ),
            (
                &["--keep=1"],
                getopt::Error::ArgumentNotAllowed {
                    given: b"keep".to_vec(),
                    name: "keep",
                },
            ),
        ] {
            assert_eq!(parse(args, false), Err(error), "{args:?}");
        }
    }

    /// Test that the options end at `--`, or with `POSIXLY_CORRECT` at the first operand.
    #[test]
    fn options_end_like_getopt() {
        assert_eq!(
            parse(&["--", "-h", "--bogus"], false),
            Ok(decompress(&["-h", "--bogus"], 0))
        );
        assert_eq!(
            parse(&["a", "-d", "-x"], true),
            Ok(decompress(&["a", "-d", "-x"], 0))
        );
        assert_eq!(parse(&[], true), Ok(decompress(&[], 0)));
    }
}
