//! Argument handling for `xzcmp`.

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use xz_cli::ScriptCommand;

/// Parsed command-line arguments for `xzcmp`.
#[derive(Debug, Clone)]
pub struct ParsedArgs {
    /// The `cmp` command: `CMP` if it is set and not empty, otherwise `cmp`.
    pub cmp_command: ScriptCommand,
    /// Options forwarded to the underlying `cmp` invocation.
    pub cmp_args: Vec<OsString>,
    /// FILE1 [FILE2] operands as provided by the user.
    pub operands: Vec<PathBuf>,
    /// Whether `--help` (or `--h*`) was requested.
    pub show_help: bool,
    /// Whether `--version` (or `--v*`) was requested.
    pub show_version: bool,
}

/// Parse `xzcmp` CLI arguments.
///
/// This intentionally does *not* validate options: unknown flags are forwarded to `cmp`
/// to match upstream behavior.
pub fn parse_args(args: &[OsString]) -> ParsedArgs {
    let cmp_command = ScriptCommand::from_env(env::var_os("CMP"), &["cmp"]);

    let mut cmp_args = Vec::new();
    let mut operands = Vec::new();
    let mut show_help = false;
    let mut show_version = false;

    let mut it = args.iter().cloned().peekable();

    while let Some(arg) = it.peek().cloned() {
        let s = arg.to_string_lossy();
        if s.starts_with("--h") {
            show_help = true;
            it.next();
            continue;
        }
        if s.starts_with("--v") {
            show_version = true;
            it.next();
            continue;
        }

        if arg == OsStr::new("--") {
            it.next();
            break;
        }

        // Stop option parsing at the first non-option, but treat "-" as an operand.
        if s.starts_with('-') && arg != OsStr::new("-") {
            cmp_args.push(arg);
            it.next();
            continue;
        }

        break;
    }

    for arg in it {
        operands.push(PathBuf::from(arg));
    }

    ParsedArgs {
        cmp_command,
        cmp_args,
        operands,
        show_help,
        show_version,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `-` must be treated as an operand, not as a cmp option.
    #[test]
    fn parse_args_treats_dash_as_operand() {
        let args = vec![OsString::from("-"), OsString::from("file.txt")];
        let parsed = parse_args(&args);

        assert!(parsed.cmp_args.is_empty());
        assert!(parsed.operands == vec![PathBuf::from("-"), PathBuf::from("file.txt")]);
    }

    /// Options must be forwarded to `cmp` until the first operand or `--`.
    #[test]
    fn parse_args_splits_options_and_operands() {
        let args = vec![
            OsString::from("-s"),
            OsString::from("--"),
            OsString::from("a"),
            OsString::from("b"),
        ];
        let parsed = parse_args(&args);

        assert!(parsed.cmp_args == vec![OsString::from("-s")]);
        assert!(parsed.operands == vec![PathBuf::from("a"), PathBuf::from("b")]);
    }
}
