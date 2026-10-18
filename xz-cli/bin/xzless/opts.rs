//! Argument handling for `xzless`.
//!
//! Like upstream, which runs `less "$@"`, the arguments are given to the pager as they are. Only
//! the input files are replaced by their decompressed contents, so the options are scanned like
//! `less` 668 does to find where the files start. The scan assumes the options of `less` 668
//! even if `PAGER` names another pager, and it ignores `--use-backslash` and the options set in
//! the `LESS` environment variable.

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// Character that ends the value of a string option of `less` in the same argument.
const END_OPTION_STRING: u8 = b'$';

/// How `less` reads the value of an option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OptionValue {
    /// The option takes no value.
    None,
    /// A decimal number, which may be negative.
    Number,
    /// Any characters up to `$`.
    String,
    /// Digits and commas, like the tab stops of `-x`.
    NumberList,
    /// Digits, or `.` and the digits of a fraction, like the shift of `-#`. If `signed`, they
    /// may follow a `-`.
    Fraction { signed: bool },
}

/// Short options of `less` that take no value.
const FLAG_OPTIONS: &[u8] = b"?aABcCdeEfFgGiIJKLmMnNqQrRsSuUVwWX~";

/// Long options of `less` and how they take their value.
///
/// Like `less`, an option name may be abbreviated, and the first character of each name is
/// matched with case: `LOG-FILE` is a name of its own.
const LONG_OPTIONS: &[(&str, OptionValue)] = &[
    ("auto-buffers", OptionValue::None),
    ("buffers", OptionValue::Number),
    ("chop-long-lines", OptionValue::None),
    ("clear-screen", OptionValue::None),
    ("color", OptionValue::String),
    ("dumb", OptionValue::None),
    ("exit-follow-on-close", OptionValue::None),
    ("file-size", OptionValue::None),
    ("follow-name", OptionValue::None),
    ("force", OptionValue::None),
    ("header", OptionValue::NumberList),
    ("help", OptionValue::None),
    ("hilite-search", OptionValue::None),
    ("hilite-unread", OptionValue::None),
    ("ignore-case", OptionValue::None),
    ("incsearch", OptionValue::None),
    ("intr", OptionValue::String),
    ("jump-target", OptionValue::Fraction { signed: true }),
    ("lesskey-content", OptionValue::String),
    ("lesskey-file", OptionValue::String),
    ("lesskey-src", OptionValue::String),
    ("line-num-width", OptionValue::Number),
    ("line-numbers", OptionValue::None),
    ("log-file", OptionValue::String),
    ("LOG-FILE", OptionValue::String),
    ("long-prompt", OptionValue::None),
    ("match-shift", OptionValue::Fraction { signed: false }),
    ("max-back-scroll", OptionValue::Number),
    ("max-forw-scroll", OptionValue::Number),
    ("modelines", OptionValue::Number),
    ("mouse", OptionValue::None),
    ("no-histdups", OptionValue::None),
    ("no-init", OptionValue::None),
    ("no-keypad", OptionValue::None),
    ("no-lessopen", OptionValue::None),
    ("no-number-headers", OptionValue::None),
    ("no-search-header-columns", OptionValue::None),
    ("no-search-header-lines", OptionValue::None),
    ("no-search-headers", OptionValue::None),
    ("no-vbell", OptionValue::None),
    ("pattern", OptionValue::String),
    ("proc-backspace", OptionValue::None),
    ("proc-return", OptionValue::None),
    ("proc-tab", OptionValue::None),
    ("prompt", OptionValue::String),
    ("quiet", OptionValue::None),
    ("quit-at-eof", OptionValue::None),
    ("quit-if-one-screen", OptionValue::None),
    ("quit-on-intr", OptionValue::None),
    ("quotes", OptionValue::String),
    ("raw-control-chars", OptionValue::None),
    ("redraw-on-quit", OptionValue::None),
    ("rscroll", OptionValue::String),
    ("save-marks", OptionValue::None),
    ("search-options", OptionValue::String),
    ("search-skip-screen", OptionValue::None),
    ("shift", OptionValue::Fraction { signed: false }),
    ("show-preproc-errors", OptionValue::None),
    ("silent", OptionValue::None),
    ("squeeze-blank-lines", OptionValue::None),
    ("status-col-width", OptionValue::Number),
    ("status-column", OptionValue::None),
    ("status-line", OptionValue::None),
    ("tabs", OptionValue::NumberList),
    ("tag", OptionValue::String),
    ("tag-file", OptionValue::String),
    ("tilde", OptionValue::None),
    ("underline-special", OptionValue::None),
    ("use-backslash", OptionValue::None),
    ("use-color", OptionValue::None),
    ("version", OptionValue::None),
    ("wheel-lines", OptionValue::Number),
    ("window", OptionValue::Number),
    ("wordwrap", OptionValue::None),
];

/// Parsed command-line arguments for `xzless`.
#[derive(Debug, Clone)]
pub struct ParsedArgs {
    /// Pager binary to execute (defaults to `less`, can be overridden via `PAGER`).
    pub pager_program: OsString,
    /// Arguments given to the pager before the input files: the options and the `--` that
    /// ends them, unchanged.
    pub pager_args: Vec<OsString>,
    /// Input file operands as provided by the user.
    pub files: Vec<PathBuf>,
    /// Whether the last option lacks its value, which `less` reports instead of reading
    /// standard input.
    pub missing_option_value: bool,
    /// Whether the first argument is `--help`.
    pub show_help: bool,
    /// Whether the first argument is `--version`.
    pub show_version: bool,
}

/// Parse `xzless` CLI arguments.
///
/// This intentionally does *not* validate options: like upstream, everything except `--help`
/// or `--version` as the first argument is left to the pager.
pub fn parse_args(args: &[OsString]) -> ParsedArgs {
    let pager_program = env::var_os("PAGER").unwrap_or_else(|| OsString::from("less"));

    let first = args.first().map(OsString::as_os_str);
    let show_help = first == Some(OsStr::new("--help"));
    let show_version = first == Some(OsStr::new("--version"));

    // Like `less`, options end at `--` (even one expected as the value of the previous
    // option) or at the first argument that is neither an option nor the value of one.
    let mut missing_option_value = false;
    let mut options_end = args.len();
    for (index, arg) in args.iter().enumerate() {
        let bytes = arg.as_encoded_bytes();
        if bytes == b"--" {
            options_end = index + 1;
            break;
        }
        if missing_option_value {
            missing_option_value = false;
        } else if is_option(bytes) {
            missing_option_value = option_value_pending(bytes);
        } else {
            options_end = index;
            break;
        }
    }

    ParsedArgs {
        pager_program,
        pager_args: args[..options_end].to_vec(),
        files: args[options_end..].iter().map(PathBuf::from).collect(),
        missing_option_value,
        show_help,
        show_version,
    }
}

/// Whether `less` takes `arg` as options: `-` and `+` followed by anything.
fn is_option(arg: &[u8]) -> bool {
    matches!(arg, [b'-' | b'+', _, ..])
}

/// Scan the options in `arg` like `less` does.
///
/// Returns `true` if `arg` ends with an option whose value is the next argument. An invalid
/// option makes `less` ignore the rest of the argument.
fn option_value_pending(arg: &[u8]) -> bool {
    let mut pos = 0;
    while let Some(&c) = arg.get(pos) {
        pos += 1;
        let value = match c {
            b' ' | b'\t' | END_OPTION_STRING => continue,
            // `--name` is a long option, and `--+name` resets it to its default.
            b'-' if arg.get(pos) == Some(&b'-') => {
                pos += 1;
                if arg.get(pos) == Some(&b'+') {
                    pos += 1;
                }
                let name_len = arg[pos..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphabetic() || **c == b'-')
                    .count();
                let Some(value) = long_option_value(&arg[pos..pos + name_len]) else {
                    return false;
                };
                pos += name_len;
                match arg.get(pos) {
                    None | Some(b' ') => value,
                    Some(b'=') if value != OptionValue::None => {
                        pos += 1;
                        value
                    }
                    _ => return false,
                }
            }
            // `-+` resets the following options to their defaults.
            b'-' => {
                if arg.get(pos) == Some(&b'+') {
                    pos += 1;
                }
                continue;
            }
            // `+cmd` and `++cmd` take the rest of the option string as commands.
            b'+' => {
                pos = value_end(arg, pos, OptionValue::String);
                continue;
            }
            // `-N` sets the window size like `-zN`.
            b'0'..=b'9' => {
                pos -= 1;
                OptionValue::Number
            }
            _ => match short_option_value(c) {
                Some(value) => value,
                None => return false,
            },
        };
        if value != OptionValue::None {
            if pos == arg.len() {
                return true;
            }
            pos = value_end(arg, pos, value);
        }
    }
    false
}

/// Return how the short option `c` of `less` takes its value, or `None` if there is no such
/// option.
fn short_option_value(c: u8) -> Option<OptionValue> {
    let value = match c {
        b'b' | b'h' | b'y' | b'z' => OptionValue::Number,
        b'D' | b'k' | b'o' | b'O' | b'p' | b'P' | b't' | b'T' | b'"' => OptionValue::String,
        b'x' => OptionValue::NumberList,
        b'j' => OptionValue::Fraction { signed: true },
        b'#' => OptionValue::Fraction { signed: false },
        // Options that Apple adds to its `less`, which is the default pager on macOS.
        #[cfg(target_os = "macos")]
        b']' => OptionValue::Number,
        #[cfg(target_os = "macos")]
        b'}' => OptionValue::String,
        _ if FLAG_OPTIONS.contains(&c) => OptionValue::None,
        _ => return None,
    };
    Some(value)
}

/// Return how the long option `name`, which may be abbreviated, takes its value.
///
/// Returns `None` if `less` has no such option or the abbreviation is ambiguous.
fn long_option_value(name: &[u8]) -> Option<OptionValue> {
    let mut found = None;
    let mut ambiguous = false;
    for &(option, value) in LONG_OPTIONS {
        for uppercase in [false, true] {
            if !long_name_matches(name, option.as_bytes(), uppercase) {
                continue;
            }
            if name.len() == option.len() {
                return Some(value);
            }
            ambiguous |= found.is_some();
            found = Some(value);
        }
    }

    if ambiguous {
        None
    } else {
        found
    }
}

/// Whether `name` is `option` or an abbreviation of it, with the case rules of `less`.
///
/// The first character must be the same, and the others must be lowercase. If `uppercase`,
/// `name` must instead not start with a lowercase letter and is matched in lowercase, so that
/// `PATTERN` and `Pattern` mean `pattern`.
fn long_name_matches(name: &[u8], option: &[u8], uppercase: bool) -> bool {
    if name.is_empty() || name.len() > option.len() || (uppercase && name[0].is_ascii_lowercase()) {
        return false;
    }

    name.iter()
        .zip(option)
        .enumerate()
        .all(|(index, (&c, &option_c))| {
            let c = if uppercase { c.to_ascii_lowercase() } else { c };
            let option_c = if index > 0 {
                option_c.to_ascii_lowercase()
            } else {
                option_c
            };
            c == option_c
        })
}

/// Return where the value of an option that starts at `start` in `arg` ends, which is where
/// `less` goes on scanning options.
///
/// If a number is required but missing, which `less` reports, the scan goes on at `start`.
fn value_end(arg: &[u8], start: usize, value: OptionValue) -> usize {
    let count = |from: usize, accept: fn(&u8) -> bool| {
        from + arg[from..].iter().take_while(|c| accept(c)).count()
    };

    match value {
        OptionValue::None => start,
        OptionValue::Number => {
            let mut pos = count(start, |c| *c == b' ');
            if arg.get(pos) == Some(&b'-') {
                pos += 1;
            }
            let end = count(pos, u8::is_ascii_digit);
            if end > pos {
                end
            } else {
                start
            }
        }
        OptionValue::String => {
            let pos = count(start, |c| *c == b' ');
            count(pos, |c| *c != END_OPTION_STRING)
        }
        OptionValue::NumberList => {
            let pos = count(start, |c| *c == b' ');
            count(pos, |c| c.is_ascii_digit() || *c == b',')
        }
        OptionValue::Fraction { signed } => {
            let mut pos = count(start, |c| *c == b' ');
            if signed && arg.get(pos) == Some(&b'-') {
                pos += 1;
            }
            if arg.get(pos) == Some(&b'.') {
                pos += 1;
            }
            count(pos, u8::is_ascii_digit)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    /// Return the pager arguments and the files that `args` is split into.
    fn split(args: &[&str]) -> (Vec<OsString>, Vec<PathBuf>) {
        let parsed = parse_args(&os_args(args));
        (parsed.pager_args, parsed.files)
    }

    /// `-` must be treated as a file operand, not as a pager option.
    #[test]
    fn parse_args_treats_dash_as_operand() {
        let args = vec![OsString::from("-"), OsString::from("file.txt")];
        let parsed = parse_args(&args);

        assert!(parsed.pager_args.is_empty());
        assert!(parsed.files == vec![PathBuf::from("-"), PathBuf::from("file.txt")]);
    }

    /// Options must be forwarded to the pager, with the `--` that ends them, until the first
    /// operand.
    #[test]
    fn parse_args_splits_options_and_files() {
        let (pager_args, files) = split(&["-F", "--", "a.xz", "b.txt"]);
        assert_eq!(pager_args, os_args(&["-F", "--"]));
        assert_eq!(files, vec![PathBuf::from("a.xz"), PathBuf::from("b.txt")]);

        let (pager_args, files) = split(&["-F", "a.xz", "-N", "--"]);
        assert_eq!(pager_args, os_args(&["-F"]));
        assert_eq!(files, vec![PathBuf::from("a.xz"), "-N".into(), "--".into()]);
    }

    /// Only `--help` and `--version` as the first argument are handled by `xzless`.
    #[test]
    fn parse_args_handles_only_exact_help_and_version_first() {
        let parsed = parse_args(&os_args(&["--help", "--foo"]));
        assert!(parsed.show_help && !parsed.show_version);
        let parsed = parse_args(&os_args(&["--version", "a.xz"]));
        assert!(parsed.show_version && !parsed.show_help);

        for args in [
            &["--hilite-search", "a.xz"][..],
            &["--h", "a.xz"],
            &["--vers"],
            &["--version=1"],
            &["-F", "--help"],
            &["a.xz", "--version"],
        ] {
            let parsed = parse_args(&os_args(args));
            assert!(!parsed.show_help && !parsed.show_version, "{args:?}");
        }

        let (pager_args, files) = split(&["--hilite-search", "a.xz"]);
        assert_eq!(pager_args, os_args(&["--hilite-search"]));
        assert_eq!(files, vec![PathBuf::from("a.xz")]);
    }

    /// The value of an option may be the next argument and is not an input file.
    #[test]
    fn parse_args_skips_separate_option_values() {
        for options in [
            &["-p", "pat"][..],
            &["-Np", "pat"],
            &["-z5p", "pat"],
            &["-pfoo$p", "pat"],
            &["-b", "16"],
            &["-x", "4"],
            &["-#", ".5"],
            &["-\"", "ab"],
            &["--pattern", "pat"],
            &["--pat", "pat"],
            &["--PATTERN", "pat"],
            &["--pattern=", "pat"],
            &["--header", "2"],
            &["--status-col-", "2"],
            &["--tag", "main"],
            &["-p", "-N"],
            &["-x4p", "pat"],
            &["-x1Qp", "pat"],
            &["-xp", "pat"],
            &["-x,p", "pat"],
            &["-j1Qp", "pat"],
            &["-j-.5p", "pat"],
            &["-#1Qp", "pat"],
            &["-#.p", "pat"],
            &["-yp", "pat"],
            &["-zp", "pat"],
            &["-y-p", "pat"],
            &["-bap", "pat"],
            &["--tabs=4p", "pat"],
            &["--tabs 4p", "pat"],
            &["--tabs= 4p", "pat"],
            &["--jump-target=.5p", "pat"],
            &["--shift=5-p", "pat"],
            &["--header=1,2p", "pat"],
            &["--buffers=4p", "pat"],
            &["--window=p", "pat"],
            &["--Pattern", "pat"],
            &["--LOG", "log"],
            &["--Log-file", "log"],
            &["--+j", "1"],
            &["--+tabs=4p", "pat"],
        ] {
            let mut args = options.to_vec();
            args.push("a.xz");
            let (pager_args, files) = split(&args);
            assert_eq!(pager_args, os_args(options), "{args:?}");
            assert_eq!(files, vec![PathBuf::from("a.xz")], "{args:?}");
        }
    }

    /// Options with their value in the same argument, `+cmd`, and invalid or ambiguous
    /// options do not take the next argument.
    #[test]
    fn parse_args_keeps_operands_after_complete_options() {
        for option in [
            "-ppat",
            "-z5",
            "-5",
            "-N",
            "-+N",
            "-pfoo$N",
            "+2",
            "++/pat",
            "--pattern=pat",
            "--hilite-search",
            "--h",
            "--status-col",
            "--max-",
            "--no-such-option",
            "--quit-at-eof=1",
            "-Zp",
            "-x.p",
            "-j5.p",
            "-#5,p",
            "-#-.5p",
            "--line-num-width=.5p",
            "--Log",
            "--lOG",
            "--pATTERN",
            "--tags",
            "--tabs4",
            "--+",
            "--+Qp",
        ] {
            let (pager_args, files) = split(&[option, "a.xz"]);
            assert_eq!(pager_args, os_args(&[option]), "{option}");
            assert_eq!(files, vec![PathBuf::from("a.xz")], "{option}");
        }
    }

    /// Apple's `less` has options of its own.
    #[cfg(target_os = "macos")]
    #[test]
    fn parse_args_knows_apple_options() {
        let (pager_args, files) = split(&["-]p", "pat", "a.xz"]);
        assert_eq!(pager_args, os_args(&["-]p", "pat"]));
        assert_eq!(files, vec![PathBuf::from("a.xz")]);

        let (pager_args, files) = split(&["-}p", "a.xz"]);
        assert_eq!(pager_args, os_args(&["-}p"]));
        assert_eq!(files, vec![PathBuf::from("a.xz")]);
    }

    /// `--` ends the options even where an option value is expected, which `less` reports.
    #[test]
    fn parse_args_reports_missing_option_value() {
        let parsed = parse_args(&os_args(&["-p"]));
        assert!(parsed.missing_option_value);
        assert!(parsed.files.is_empty());

        let parsed = parse_args(&os_args(&["-p", "--", "a.xz"]));
        assert!(parsed.missing_option_value);
        assert_eq!(parsed.pager_args, os_args(&["-p", "--"]));
        assert_eq!(parsed.files, vec![PathBuf::from("a.xz")]);

        let parsed = parse_args(&os_args(&["-p", "pat"]));
        assert!(!parsed.missing_option_value);
        assert!(parsed.files.is_empty());
    }
}
