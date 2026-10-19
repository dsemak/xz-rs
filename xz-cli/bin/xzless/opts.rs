//! Argument handling for `xzless`.
//!
//! Like upstream, which runs `less "$@"`, the arguments are given to `less` as they are, so
//! only the first argument is checked for `--help` or `--version`.

use std::ffi::{OsStr, OsString};

/// Parsed command-line arguments for `xzless`.
#[derive(Debug, Clone)]
pub struct ParsedArgs {
    /// Whether the first argument is `--help`.
    pub show_help: bool,
    /// Whether the first argument is `--version`.
    pub show_version: bool,
}

/// Parse `xzless` CLI arguments.
///
/// This intentionally does *not* validate options: like upstream, everything except `--help`
/// or `--version` as the first argument is left to `less`.
pub fn parse_args(args: &[OsString]) -> ParsedArgs {
    let first = args.first().map(OsString::as_os_str);
    ParsedArgs {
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
        let parsed = parse_args(&os_args(&["--help", "--foo"]));
        assert!(parsed.show_help && !parsed.show_version);
        let parsed = parse_args(&os_args(&["--version", "a.xz"]));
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
            let parsed = parse_args(&os_args(args));
            assert!(!parsed.show_help && !parsed.show_version, "{args:?}");
        }
    }
}
