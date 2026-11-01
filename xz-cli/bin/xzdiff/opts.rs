//! Argument handling for `xzdiff` and `xzcmp`.
//!
//! Like the upstream `xzdiff` script, which is installed as `xzcmp` too, the name it is
//! invoked with selects whether the files are compared like `cmp` or like `diff`.

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use xz_cli::{script_name, ScriptCommand};

/// How the files are compared, which the name the program is invoked with selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Compare like `diff`, as `xzdiff` does.
    Diff,
    /// Compare like `cmp`, as `xzcmp` does.
    Cmp,
}

impl Mode {
    /// Returns the mode of the program invoked as `program_name`, the basename of
    /// `argv[0]`: like upstream, any name that contains `cmp` compares like `cmp`.
    ///
    /// On Windows, where file names ignore case, the case of the name is ignored too, like
    /// upstream puts the program name in lowercase on DOS-like systems.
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

    /// Returns the name of the program in this mode, `xzdiff` or `xzcmp`, which upstream
    /// prints in the version text and uses in the names of temporary files.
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
    /// Name that prefixes the messages: `argv[0]` as it is given, like `$0` in upstream.
    pub program_path: OsString,
    /// Name the program was invoked as (the basename of `argv[0]`), such as `lzcmp`, which
    /// the usage and the hint to run `--help` are printed with like upstream does with
    /// `${0##*/}`.
    pub program_name: OsString,
    /// Whether the files are compared like `diff` or like `cmp`.
    pub mode: Mode,
    /// The comparison command: `DIFF` or `CMP` if it is set and not empty, otherwise `diff`
    /// or `cmp`.
    pub compare_command: ScriptCommand,
    /// Options forwarded to the comparison command.
    pub compare_args: Vec<OsString>,
    /// FILE1 [FILE2] operands as provided by the user.
    pub operands: Vec<PathBuf>,
    /// Whether `--help` (or `--h*`) was requested.
    pub show_help: bool,
    /// Whether `--version` (or `--v*`) was requested.
    pub show_version: bool,
}

/// Parse the CLI arguments of the program invoked as `argv0`.
///
/// This intentionally does *not* validate options: unknown flags are forwarded to the
/// comparison command to match upstream behavior. Like upstream, parsing stops at the first
/// `--help` or `--version`, so later arguments are ignored then.
pub fn parse_args(argv0: &OsStr, args: &[OsString]) -> ParsedArgs {
    // Upstream's `$0` is always the path of the script, so the name of the binary stands in
    // for a missing or empty `argv[0]`.
    let default_name = env!("CARGO_BIN_NAME");
    let program_path = if argv0.is_empty() {
        OsString::from(default_name)
    } else {
        argv0.to_os_string()
    };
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

    /// Like upstream, the first of `--help` and `--version` wins and ends parsing.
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

    /// Like upstream, any name that contains `cmp` compares like `cmp` and is reported as
    /// `xzcmp`, and the names are taken from `argv[0]`.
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
            assert_eq!(parsed.program_path, argv0, "{argv0}");
            assert_eq!(parsed.program_name, name, "{argv0}");
            assert_eq!(parsed.mode, mode, "{argv0}");
            assert_eq!(parsed.mode.program(), program, "{argv0}");
        }
    }

    /// The name of the binary stands in for an empty `argv[0]`.
    #[test]
    fn parse_args_without_argv0_uses_binary_name() {
        let parsed = parse_args(OsStr::new(""), &[]);
        assert_eq!(parsed.program_path, env!("CARGO_BIN_NAME"));
        assert_eq!(parsed.program_name, env!("CARGO_BIN_NAME"));
        assert_eq!(parsed.mode, Mode::Diff);
    }
}
