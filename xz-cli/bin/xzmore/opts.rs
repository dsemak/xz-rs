//! Argument handling for `xzmore`.

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use xz_cli::{script_name, script_path};

/// Parsed command-line arguments for `xzmore`.
#[derive(Debug, Clone)]
pub struct ParsedArgs {
    /// Name that prefixes the messages: `argv[0]` as it is given, like `$0` in upstream.
    pub program_path: OsString,
    /// Name the program was invoked as (the basename of `argv[0]`), such as `lzmore`, which
    /// the usage is printed with like upstream does with `${0##*/}`.
    pub program_name: OsString,
    /// Shell command that runs the pager (`PAGER`, or `more` if it is unset or empty).
    pub pager_command: OsString,
    /// Input file operands as provided by the user.
    pub files: Vec<PathBuf>,
    /// Whether the first argument is `--help`.
    pub show_help: bool,
    /// Whether the first argument is `--version`.
    pub show_version: bool,
}

/// Parse `xzmore` CLI arguments.
///
/// Like the upstream script, only the first argument is checked for `--help` or `--version`,
/// and every argument otherwise is a file name, including those that start with `-`.
pub fn parse_args(argv0: &OsStr, args: &[OsString]) -> ParsedArgs {
    let pager_command = env::var_os("PAGER")
        .filter(|pager| !pager.is_empty())
        .unwrap_or_else(|| OsString::from("more"));

    let first = args.first().map(OsString::as_os_str);
    let show_help = first == Some(OsStr::new("--help"));
    let show_version = first == Some(OsStr::new("--version"));

    ParsedArgs {
        program_path: script_path(argv0, super::PROGRAM_NAME),
        program_name: script_name(argv0, super::PROGRAM_NAME),
        pager_command,
        files: args.iter().map(PathBuf::from).collect(),
        show_help,
        show_version,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Arguments that start with `-` must be file operands, not options for the pager.
    #[test]
    fn parse_args_treats_options_as_files() {
        let args = vec![
            OsString::from("-n"),
            OsString::from("--"),
            OsString::from("-"),
            OsString::from("--help"),
            OsString::from("a.xz"),
        ];
        let parsed = parse_args(OsStr::new("xzmore"), &args);

        assert!(!parsed.show_help && !parsed.show_version);
        assert_eq!(
            parsed.files,
            ["-n", "--", "-", "--help", "a.xz"].map(PathBuf::from)
        );
    }

    /// Only a first argument that is exactly `--help` or `--version` is recognized.
    #[test]
    fn parse_args_recognizes_only_leading_help_and_version() {
        let parse = |arg: &str| {
            parse_args(
                OsStr::new("xzmore"),
                &[OsString::from(arg), OsString::from("a.xz")],
            )
        };

        assert!(parse("--help").show_help);
        assert!(parse("--version").show_version);
        for arg in ["--he", "--vers", "-h", "-V"] {
            let parsed = parse(arg);
            assert!(!parsed.show_help && !parsed.show_version, "{arg}");
        }
    }

    /// The program name is the basename of `argv[0]`, like `${0##*/}` in upstream.
    #[test]
    fn parse_args_takes_program_name_from_argv0() {
        for (argv0, name) in [
            ("lzmore", "lzmore"),
            ("/usr/local/bin/lzmore", "lzmore"),
            ("bin/xzmore", "xzmore"),
        ] {
            let parsed = parse_args(OsStr::new(argv0), &[]);
            assert_eq!(parsed.program_name, name, "{argv0}");
        }
    }
}
