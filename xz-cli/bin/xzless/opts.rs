//! Argument handling for `xzless`.
//!
//! Like upstream, which runs `less "$@"`, the arguments are given to `less` as they are, so
//! only the first argument is checked for `--help` or `--version`.

use std::ffi::{OsStr, OsString};

use xz_cli::{script_name, script_path};

/// Parsed command-line arguments for `xzless`.
#[derive(Debug, Clone)]
pub struct ParsedArgs {
    /// Name that prefixes the messages of the shell: `argv[0]` as it is given, like `$0` in
    /// upstream.
    pub program_path: OsString,
    /// Name the program was invoked as (the basename of `argv[0]`), such as `lzless`, which
    /// the usage and messages are printed with like upstream does with `${0##*/}`.
    pub program_name: OsString,
    /// Whether the first argument is `--help`.
    pub show_help: bool,
    /// Whether the first argument is `--version`.
    pub show_version: bool,
}

/// Parse `xzless` CLI arguments.
///
/// This intentionally does *not* validate options: like upstream, everything except `--help`
/// or `--version` as the first argument is left to `less`.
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

    /// The program name is the basename of `argv[0]`, like `${0##*/}` in upstream.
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
