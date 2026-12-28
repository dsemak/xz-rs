//! Argument handling for `xzdiff` and `xzcmp`.
//!
//! The invocation name selects whether files are compared like `cmp` or like `diff`.

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use xz_cli::{script_name, script_path, ScriptCommand};

/// How the files are compared, chosen by the invocation name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Compare like `diff`, as `xzdiff` does.
    Diff,
    /// Compare like `cmp`, as `xzcmp` does.
    Cmp,
}

impl Mode {
    /// Returns the mode for `program_name` (the basename of `argv[0]`): any name containing
    /// `cmp` selects [`Mode::Cmp`].
    ///
    /// The match ignores case on Windows, where file names do.
    pub fn from_program_name(program_name: &OsStr) -> Self {
        let name = program_name.as_encoded_bytes();
        let contains_cmp = if cfg!(windows) {
            name.windows(3)
                .any(|window| window.eq_ignore_ascii_case(b"cmp"))
        } else {
            name.windows(3).any(|window| window == b"cmp")
        };
        if contains_cmp {
            Self::Cmp
        } else {
            Self::Diff
        }
    }

    /// Returns `xzdiff` or `xzcmp`, used in the version text and temporary file names.
    pub fn program(self) -> &'static str {
        match self {
            Self::Diff => "xzdiff",
            Self::Cmp => "xzcmp",
        }
    }

    /// Returns the environment variable that may replace the comparison program.
    fn command_variable(self) -> &'static str {
        match self {
            Self::Diff => "DIFF",
            Self::Cmp => "CMP",
        }
    }

    /// Returns the comparison program that is run unless the user replaces it.
    fn default_command(self) -> &'static [&'static str] {
        match self {
            Self::Diff => &["diff"],
            Self::Cmp => &["cmp"],
        }
    }
}

/// Parsed command-line arguments for `xzdiff` and `xzcmp`.
#[derive(Debug, Clone)]
pub struct ParsedArgs {
    /// `argv[0]` as given (`$0`), which prefixes messages.
    pub program_path: OsString,
    /// Basename of `argv[0]` (`${0##*/}`), such as `lzcmp`, used in the usage and the
    /// `--help` hint.
    pub program_name: OsString,
    /// Whether the files are compared like `diff` or like `cmp`.
    pub mode: Mode,
    /// The comparison command: `DIFF` or `CMP` if it is set and not empty, otherwise `diff`
    /// or `cmp`.
    pub compare_command: ScriptCommand,
    /// Options forwarded to the comparison command.
    pub compare_args: Vec<OsString>,
    /// `FILE1 [FILE2]` operands as provided by the user.
    pub operands: Vec<PathBuf>,
    /// Whether `--help` (or `--h*`) was requested.
    pub show_help: bool,
    /// Whether `--version` (or `--v*`) was requested.
    pub show_version: bool,
}

/// Parses the arguments of the program invoked as `argv0`.
///
/// Options are not validated: they go to the comparison command. Parsing stops at the first
/// `--help` or `--version`.
pub fn parse_args(argv0: &OsStr, args: &[OsString]) -> ParsedArgs {
    let default_name = env!("CARGO_BIN_NAME");
    let program_path = script_path(argv0, default_name);
    let program_name = script_name(argv0, default_name);
    let mode = Mode::from_program_name(&program_name);

    let mut parsed = ParsedArgs {
        program_path,
        program_name,
        mode,
        compare_command: ScriptCommand::from_env(
            env::var_os(mode.command_variable()),
            mode.default_command(),
        ),
        compare_args: Vec::new(),
        operands: Vec::new(),
        show_help: false,
        show_version: false,
    };

    let mut it = args.iter().cloned().peekable();

    while let Some(arg) = it.peek().cloned() {
        let s = arg.to_string_lossy();
        if s.starts_with("--h") {
            parsed.show_help = true;
            return parsed;
        }
        if s.starts_with("--v") {
            parsed.show_version = true;
            return parsed;
        }

        if arg == OsStr::new("--") {
            it.next();
            break;
        }

        // Stop option parsing at the first non-option, but treat "-" as an operand.
        if s.starts_with('-') && arg != OsStr::new("-") {
            parsed.compare_args.push(arg);
            it.next();
            continue;
        }

        break;
    }

    parsed.operands = it.map(PathBuf::from).collect();
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    /// `-` must be treated as an operand, not as an option of the comparison command.
    #[test]
    fn parse_args_treats_dash_as_operand() {
        let parsed = parse_args(OsStr::new("xzdiff"), &os_args(&["-", "file.txt"]));

        assert!(parsed.compare_args.is_empty());
        assert!(parsed.operands == vec![PathBuf::from("-"), PathBuf::from("file.txt")]);
    }

    /// Options must be forwarded to the comparison command until the first operand or `--`.
    #[test]
    fn parse_args_splits_options_and_operands() {
        let parsed = parse_args(OsStr::new("xzdiff"), &os_args(&["-u", "--", "a", "b"]));

        assert!(parsed.compare_args == vec![OsString::from("-u")]);
        assert!(parsed.operands == vec![PathBuf::from("a"), PathBuf::from("b")]);
    }

    /// The first of `--help` and `--version` wins and ends parsing.
    #[test]
    fn parse_args_stops_at_first_help_or_version() {
        for (args, help, version) in [
            (&["--version", "--help"][..], false, true),
            (&["--help", "--version"], true, false),
            (&["-s", "--ver", "--he", "a"], false, true),
            (&["--h", "a", "b"], true, false),
        ] {
            let parsed = parse_args(OsStr::new("xzdiff"), &os_args(args));
            assert_eq!(parsed.show_help, help, "{args:?}");
            assert_eq!(parsed.show_version, version, "{args:?}");
        }
    }

    /// Any name containing `cmp` selects `xzcmp`; the names come from `argv[0]`.
    #[test]
    fn parse_args_takes_mode_and_names_from_argv0() {
        let upper_cmp = if cfg!(windows) {
            (Mode::Cmp, "xzcmp")
        } else {
            (Mode::Diff, "xzdiff")
        };
        for (argv0, name, (mode, program)) in [
            ("xzdiff", "xzdiff", (Mode::Diff, "xzdiff")),
            ("xzcmp", "xzcmp", (Mode::Cmp, "xzcmp")),
            ("/usr/bin/lzcmp", "lzcmp", (Mode::Cmp, "xzcmp")),
            ("bin/lzdiff", "lzdiff", (Mode::Diff, "xzdiff")),
            ("./ocmpx", "ocmpx", (Mode::Cmp, "xzcmp")),
            ("cmp/foo", "foo", (Mode::Diff, "xzdiff")),
            ("x/..", "..", (Mode::Diff, "xzdiff")),
            ("XZCMP", "XZCMP", upper_cmp),
        ] {
            let parsed = parse_args(OsStr::new(argv0), &[]);
            let path = if cfg!(windows) { name } else { argv0 };
            assert_eq!(parsed.program_path, path, "{argv0}");
            assert_eq!(parsed.program_name, name, "{argv0}");
            assert_eq!(parsed.mode, mode, "{argv0}");
            assert_eq!(parsed.mode.program(), program, "{argv0}");
        }
    }

    /// The name of the binary stands in for an empty `argv[0]`, and also selects the mode.
    #[test]
    fn parse_args_without_argv0_uses_binary_name() {
        let binary = env!("CARGO_BIN_NAME");
        let parsed = parse_args(OsStr::new(""), &[]);
        assert_eq!(parsed.program_path, binary);
        assert_eq!(parsed.program_name, binary);
        // This module is also built into `xzcmp` and `lzcmp`.
        let mode = if binary.contains("cmp") {
            Mode::Cmp
        } else {
            Mode::Diff
        };
        assert_eq!(parsed.mode, mode);
    }
}
