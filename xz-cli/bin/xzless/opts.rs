//! Argument handling for `xzless`.
//!
//! Arguments go to `less` untouched (`less "$@"`); only the first one is checked for `--help`
//! or `--version`.

use std::ffi::{OsStr, OsString};

use xz_cli::{script_name, script_path};

/// Parsed command-line arguments for `xzless`.
#[derive(Debug, Clone)]
pub struct ParsedArgs {
    /// `argv[0]` as given (`$0`), which prefixes shell-style messages.
    pub program_path: OsString,
    /// Basename of `argv[0]` (`${0##*/}`), such as `lzless`, used in the usage and messages.
    pub program_name: OsString,
    /// Whether the first argument is `--help`.
    pub show_help: bool,
    /// Whether the first argument is `--version`.
    pub show_version: bool,
}

/// Parses `xzless` arguments.
///
/// Options are not validated: everything but a leading `--help` or `--version` is for `less`.
pub fn parse_args(argv0: &OsStr, args: &[OsString]) -> ParsedArgs {
    let first = args.first().map(OsString::as_os_str);
    ParsedArgs {
        program_path: script_path(argv0, super::PROGRAM_NAME),
        program_name: script_name(argv0, super::PROGRAM_NAME),
        show_help: first == Some(OsStr::new("--help")),
        show_version: first == Some(OsStr::new("--version")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    /// Only `--help` and `--version` as the first argument are handled by `xzless`.
    #[test]
    fn parse_args_handles_only_exact_help_and_version_first() {
        let parsed = parse_args(OsStr::new("xzless"), &os_args(&["--help", "--foo"]));
        assert!(parsed.show_help && !parsed.show_version);
        let parsed = parse_args(OsStr::new("xzless"), &os_args(&["--version", "a.xz"]));
        assert!(parsed.show_version && !parsed.show_help);

        for args in [
            &[][..],
            &["--hilite-search", "a.xz"],
            &["--h", "a.xz"],
            &["--vers"],
            &["--version=1"],
            &["-F", "--help"],
            &["a.xz", "--version"],
        ] {
            let parsed = parse_args(OsStr::new("xzless"), &os_args(args));
            assert!(!parsed.show_help && !parsed.show_version, "{args:?}");
        }
    }

    /// The program name is the basename of `argv[0]`.
    #[test]
    fn parse_args_takes_program_name_from_argv0() {
        for (argv0, name) in [
            ("lzless", "lzless"),
            ("/usr/local/bin/lzless", "lzless"),
            ("bin/xzless", "xzless"),
        ] {
            let parsed = parse_args(OsStr::new(argv0), &[]);
            assert_eq!(parsed.program_name, name, "{argv0}");
        }
    }
}
