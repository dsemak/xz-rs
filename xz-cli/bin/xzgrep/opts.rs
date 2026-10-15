//! Argument handling for `xzgrep`.
//!
//! Mirrors the option parsing of the upstream `xzgrep` script: options are forwarded to
//! `grep` together with their arguments, clustered short options are split where needed, and
//! the first operand is the pattern unless `-e`, `-f` or an equivalent long option was given.

use std::collections::VecDeque;
use std::env;
use std::ffi::{OsStr, OsString};
use std::ops::Range;
use std::path::{Path, PathBuf};

/// Short options that don't take an argument and can be followed by other options in the
/// same command-line argument (e.g. `-in`). Digits are an alias for `-C` in GNU `grep`.
const CLUSTERABLE_SHORT_OPTIONS: &[u8] = b"0123456789abcdEFGhHiIKlLnoPqrRsTuUvVwxyzZ";

/// Short options that take an argument, which is the next command-line argument when it is
/// not attached to the option.
const SHORT_OPTIONS_WITH_ARGUMENT: &[u8] = b"ABCDefmX";

/// Prefixes of long options that take an argument (other than `--file`, which upstream
/// matches exactly so that `--files-with-matches` isn't mistaken for it).
const LONG_OPTION_WITH_ARGUMENT_PREFIXES: &[&str] = &["--binary-", "--la", "--ma", "--reg"];

/// Short options that upstream `xzgrep` rejects.
const UNSUPPORTED_SHORT_OPTIONS: &[u8] = b"drRzZ";

/// Prefixes of long options that upstream `xzgrep` rejects.
const UNSUPPORTED_LONG_OPTION_PREFIXES: &[&str] = &["--di", "--exc", "--inc", "--rec", "--nu"];

/// Environment variables that affect argument handling.
#[derive(Debug, Clone, Default)]
pub struct Environment {
    /// Value of `GREP`: the `grep` command to run, possibly with arguments.
    pub grep: Option<OsString>,
    /// Whether `POSIXLY_CORRECT` is set, which ends option parsing at the first operand.
    pub posixly_correct: bool,
}

impl Environment {
    /// Reads the variables from the environment of this process.
    pub fn from_process() -> Self {
        Self {
            grep: env::var_os("GREP"),
            posixly_correct: env::var_os("POSIXLY_CORRECT").is_some(),
        }
    }
}

/// Parsed command-line arguments for `xzgrep`.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct ParsedArgs {
    /// Basename of argv[0], used in the usage text.
    pub program_name: OsString,
    /// Name of the wrapper mode (`xzgrep`, `xzegrep` or `xzfgrep`), used in the version text.
    pub invoked_as: OsString,
    /// `grep` binary to execute: the first word of `GREP` if set, `grep` otherwise.
    pub grep_program: OsString,
    /// Arguments that are part of the `grep` command: the other words of `GREP` if set,
    /// otherwise `-E`/`-F` for `xzegrep`/`xzfgrep`.
    pub grep_base_args: Vec<OsString>,
    /// Options and pattern specification forwarded to the underlying `grep` invocation.
    pub grep_args: Vec<OsString>,
    /// FILE operands as provided by the user (may be empty, meaning stdin).
    pub files: Vec<PathBuf>,
    /// Whether `--help` was requested.
    pub show_help: bool,
    /// Whether `--version` was requested.
    pub show_version: bool,
    /// Whether the user requested `--no-filename` / `-h`.
    pub no_filename: bool,
    /// Whether the user requested `--with-filename` / `-H`.
    pub with_filename: bool,
    /// Whether the user requested `--files-with-matches` / `-l`.
    pub files_with_matches: bool,
    /// Whether the user requested `--files-without-match` / `-L`.
    pub files_without_matches: bool,
}

/// Parse `xzgrep` CLI arguments.
///
/// Like upstream, options are not validated apart from the few that `xzgrep` handles itself
/// or rejects: other flags are forwarded to `grep`. Parsing stops at `--help` or `--version`,
/// so later arguments are ignored then.
///
/// # Errors
///
/// Returns the message to print if an option is not supported, if an option lacks its
/// argument, or if the pattern is missing.
pub fn parse_args(
    argv0: &OsStr,
    args: &[OsString],
    environment: &Environment,
) -> Result<ParsedArgs, String> {
    let program_name = basename(argv0);
    let (default_grep_args, invoked_as) = wrapper_mode_from_argv0(&program_name);

    // Like `${GREP:-grep}`, an empty `GREP` selects the default.
    let grep_words = environment.grep.as_deref().map(split_words);
    let (grep_program, grep_base_args) = match grep_words.as_deref() {
        Some([program, args @ ..]) => (program.clone(), args.to_vec()),
        _ => (OsString::from("grep"), default_grep_args),
    };

    let mut parsed = ParsedArgs {
        program_name,
        invoked_as,
        grep_program,
        grep_base_args,
        grep_args: Vec::new(),
        files: Vec::new(),
        show_help: false,
        show_version: false,
        no_filename: false,
        with_filename: false,
        files_with_matches: false,
        files_without_matches: false,
    };

    // Whether pattern has already been supplied using `-e`/`-f`/`--regexp`/`--file`.
    let mut have_pat = false;
    let mut operands = Vec::new();
    let mut args: VecDeque<OsString> = args.iter().cloned().collect();

    while let Some(mut option) = args.pop_front() {
        let mut optarg = None;
        let bytes = option.as_encoded_bytes();
        let text = option.to_string_lossy();

        if let Some(split_at) = cluster_split_point(bytes) {
            // Something like `-Fiv`: forward `-F` and parse `-iv` next. Leading digits stay
            // with the first option, e.g. `-25F` is split into `-25` and `-F`.
            let mut rest = OsString::from("-");
            rest.push(ascii_bounded_slice(&option, split_at..bytes.len()));
            let first = ascii_bounded_slice(&option, 0..split_at).to_os_string();
            args.push_front(rest);
            option = first;
        } else if has_attached_argument(&text) {
            // The argument is attached with `--option=argument`.
        } else if takes_separate_argument(bytes, &text) {
            let Some(value) = args.pop_front() else {
                return Err(format!(
                    "{}: {text} option requires an argument",
                    parsed.program_name.to_string_lossy()
                ));
            };
            optarg = Some(value);
        } else if option == "--" {
            break;
        } else if bytes.len() < 2 || bytes[0] != b'-' {
            operands.push(option);
            if environment.posixly_correct {
                break;
            }
            continue;
        }

        let bytes = option.as_encoded_bytes();
        let text = option.to_string_lossy();

        if is_unsupported_option(bytes, &text) {
            return Err(format!(
                "{}: {text}: Option not supported",
                argv0.to_string_lossy()
            ));
        }
        if bytes.starts_with(b"-e")
            || bytes.starts_with(b"-f")
            || text == "--file"
            || text.starts_with("--file=")
            || text.starts_with("--reg")
        {
            have_pat = true;
        } else if is_long_option_abbreviation(&text, "--help", 3) {
            parsed.show_help = true;
            return Ok(parsed);
        } else if text == "-H" || is_long_option_abbreviation(&text, "--with-filename", 4) {
            parsed.with_filename = true;
            continue;
        } else if text == "-l" || text.starts_with("--files-with-") {
            parsed.files_with_matches = true;
            continue;
        } else if text == "-L" || text.starts_with("--files-witho") {
            parsed.files_without_matches = true;
            continue;
        } else if text == "-h" || text.starts_with("--no-f") {
            parsed.no_filename = true;
        } else if text == "-V" || is_long_option_abbreviation(&text, "--version", 3) {
            parsed.show_version = true;
            return Ok(parsed);
        }

        parsed.grep_args.push(option);
        parsed.grep_args.extend(optarg);
    }

    let mut operands = operands.into_iter().chain(args);
    if !have_pat {
        let Some(pattern) = operands.next() else {
            let name = parsed.program_name.to_string_lossy();
            return Err(format!(
                "{name}: Missing pattern; try '{name} --help' for help"
            ));
        };
        parsed.grep_args.push(OsString::from("-e"));
        parsed.grep_args.push(pattern);
    }
    parsed.files = operands.map(PathBuf::from).collect();

    Ok(parsed)
}

/// Return the last path component of `path`.
fn basename(path: &OsStr) -> OsString {
    let p = Path::new(path);
    p.file_name().unwrap_or(path).to_os_string()
}

/// Determine wrapper mode based on the executable name.
///
/// Returns the arguments to pass to the default `grep` and the name of the mode.
fn wrapper_mode_from_argv0(invoked_as: &OsStr) -> (Vec<OsString>, OsString) {
    // Match upstream `xzgrep` behavior: if invoked as xzegrep/xzfgrep,
    // prefer the corresponding grep mode.
    let name = invoked_as.to_string_lossy();
    if name.contains("egrep") {
        return (vec![OsString::from("-E")], OsString::from("xzegrep"));
    }
    if name.contains("fgrep") {
        return (vec![OsString::from("-F")], OsString::from("xzfgrep"));
    }
    (Vec::new(), OsString::from("xzgrep"))
}

/// Returns where to split an argument holding more than one short option of which the first
/// one doesn't take an argument, or `None` if it isn't such an argument.
///
/// The first option extends over the digits that follow its letter.
fn cluster_split_point(bytes: &[u8]) -> Option<usize> {
    let [b'-', first, rest @ ..] = bytes else {
        return None;
    };
    if !CLUSTERABLE_SHORT_OPTIONS.contains(first) || rest.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    Some(2 + digits)
}

/// Returns `true` if `text` is a long option that takes an argument, given with the
/// `--option=argument` syntax.
fn has_attached_argument(text: &str) -> bool {
    text.contains('=') && is_long_option_with_argument(text)
}

/// Returns `true` if the option takes an argument from the next command-line argument.
fn takes_separate_argument(bytes: &[u8], text: &str) -> bool {
    matches!(bytes, [b'-', opt] if SHORT_OPTIONS_WITH_ARGUMENT.contains(opt))
        || text == "--file"
        || is_long_option_with_argument(text)
}

/// Returns `true` if `text` starts like one of the long options `--binary-files`,
/// `--label`, `--max-count` and `--regexp`, or an abbreviation of them.
fn is_long_option_with_argument(text: &str) -> bool {
    LONG_OPTION_WITH_ARGUMENT_PREFIXES
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

/// Returns `true` if upstream `xzgrep` rejects the option.
fn is_unsupported_option(bytes: &[u8], text: &str) -> bool {
    matches!(bytes, [b'-', opt] if UNSUPPORTED_SHORT_OPTIONS.contains(opt))
        || UNSUPPORTED_LONG_OPTION_PREFIXES
            .iter()
            .any(|prefix| text.starts_with(prefix))
}

/// Returns `true` if `text` is `long` or an abbreviation of it at least `min_len` bytes long.
fn is_long_option_abbreviation(text: &str, long: &str, min_len: usize) -> bool {
    text.len() >= min_len && long.starts_with(text)
}

/// Splits `value` into words separated by spaces, tabs and newlines, like the shell splits
/// an unquoted variable expansion with the default `IFS`.
fn split_words(value: &OsStr) -> Vec<OsString> {
    let bytes = value.as_encoded_bytes();
    let mut words = Vec::new();
    let mut start = 0;
    for end in bytes
        .iter()
        .enumerate()
        .filter(|(_, b)| matches!(b, b' ' | b'\t' | b'\n'))
        .map(|(i, _)| i)
        .chain(std::iter::once(bytes.len()))
    {
        if end > start {
            words.push(ascii_bounded_slice(value, start..end).to_os_string());
        }
        start = end + 1;
    }
    words
}

/// Returns the part of `s` in the byte `range` of its encoded bytes.
///
/// Each end of `range` must be an end of `s` or next to an ASCII character.
fn ascii_bounded_slice(s: &OsStr, range: Range<usize>) -> &OsStr {
    let bytes = s.as_encoded_bytes();
    let is_boundary =
        |i: usize| i == 0 || i == bytes.len() || bytes[i - 1].is_ascii() || bytes[i].is_ascii();
    assert!(
        is_boundary(range.start) && is_boundary(range.end),
        "slice of an OsStr must be bounded by ASCII characters"
    );
    // SAFETY: an ASCII byte is always a whole character in the encoding of `OsStr`, so a
    // position next to one or at an end splits `s` immediately before or after a valid
    // non-empty UTF-8 substring, which `from_encoded_bytes_unchecked` permits.
    unsafe { OsStr::from_encoded_bytes_unchecked(&bytes[range]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parses `args` like `xzgrep` invoked without relevant environment variables.
    fn parse(args: &[&str]) -> Result<ParsedArgs, String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        parse_args(OsStr::new("xzgrep"), &args, &Environment::default())
    }

    /// Converts string slices to the `OsString` arguments they stand for.
    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    /// `--` should force treating the next token as pattern.
    #[test]
    fn parse_args_pattern_after_double_dash() {
        let parsed = parse(&["--", "-pat", "f"]).unwrap();
        assert_eq!(parsed.grep_args, os(&["-e", "-pat"]));
        assert_eq!(parsed.files, [PathBuf::from("f")]);
    }

    /// Bare PATTERN must be wrapped with `-e`.
    #[test]
    fn parse_args_inserts_e_for_bare_pattern() {
        let parsed = parse(&["hello", "file.xz"]).unwrap();
        assert_eq!(parsed.grep_args, os(&["-e", "hello"]));
        assert_eq!(parsed.files, [PathBuf::from("file.xz")]);
    }

    /// `-e` should mark pattern as already provided.
    #[test]
    fn parse_args_recognizes_e_pattern() {
        let parsed = parse(&["-n", "-e", "hi", "f.xz"]).unwrap();
        assert_eq!(parsed.grep_args, os(&["-n", "-e", "hi"]));
        assert_eq!(parsed.files, [PathBuf::from("f.xz")]);
    }

    /// Options that take a separate argument must be forwarded with it.
    #[test]
    fn parse_args_forwards_option_arguments() {
        let parsed = parse(&["-A", "1", "--label", "x", "--max-count", "2", "pat", "f"]).unwrap();
        assert_eq!(
            parsed.grep_args,
            os(&["-A", "1", "--label", "x", "--max-count", "2", "-e", "pat"])
        );
        assert_eq!(parsed.files, [PathBuf::from("f")]);

        let parsed = parse(&["--binary-files=text", "--regexp", "p", "f"]).unwrap();
        assert_eq!(
            parsed.grep_args,
            os(&["--binary-files=text", "--regexp", "p"])
        );
        assert_eq!(parsed.files, [PathBuf::from("f")]);

        let parsed = parse(&["--file", "pats", "f"]).unwrap();
        assert_eq!(parsed.grep_args, os(&["--file", "pats"]));
        assert_eq!(parsed.files, [PathBuf::from("f")]);

        let err = parse(&["pat", "-m"]).unwrap_err();
        assert_eq!(err, "xzgrep: -m option requires an argument");
    }

    /// Clustered short options must be split so that `-e` gets its argument and `-H`/`-l`
    /// are seen.
    #[test]
    fn parse_args_splits_clustered_options() {
        let parsed = parse(&["-ie", "pat", "f"]).unwrap();
        assert_eq!(parsed.grep_args, os(&["-i", "-e", "pat"]));
        assert_eq!(parsed.files, [PathBuf::from("f")]);

        let parsed = parse(&["-Hn", "pat"]).unwrap();
        assert!(parsed.with_filename);
        assert_eq!(parsed.grep_args, os(&["-n", "-e", "pat"]));

        let parsed = parse(&["-25Fl", "pat"]).unwrap();
        assert!(parsed.files_with_matches);
        assert_eq!(parsed.grep_args, os(&["-25", "-F", "-e", "pat"]));

        // An attached argument isn't split off.
        let parsed = parse(&["-epat", "-m1", "-25", "f"]).unwrap();
        assert_eq!(parsed.grep_args, os(&["-epat", "-m1", "-25"]));
        assert_eq!(parsed.files, [PathBuf::from("f")]);
    }

    /// Options after operands are still options unless `POSIXLY_CORRECT` is set.
    #[test]
    fn parse_args_permutes_unless_posixly_correct() {
        let parsed = parse(&["pat", "f", "-n"]).unwrap();
        assert_eq!(parsed.grep_args, os(&["-n", "-e", "pat"]));
        assert_eq!(parsed.files, [PathBuf::from("f")]);

        let environment = Environment {
            posixly_correct: true,
            ..Environment::default()
        };
        let parsed =
            parse_args(OsStr::new("xzgrep"), &os(&["pat", "f", "-n"]), &environment).unwrap();
        assert_eq!(parsed.grep_args, os(&["-e", "pat"]));
        assert_eq!(parsed.files, [PathBuf::from("f"), PathBuf::from("-n")]);
    }

    /// A lone operand is the pattern even if it looks like a file name.
    #[test]
    fn parse_args_lone_operand_is_pattern() {
        let parsed = parse(&["dir/file.xz"]).unwrap();
        assert_eq!(parsed.grep_args, os(&["-e", "dir/file.xz"]));
        assert!(parsed.files.is_empty());
    }

    /// Missing pattern should error (unless help/version was requested).
    #[test]
    fn parse_args_missing_pattern_is_error() {
        let err = parse(&["-n"]).unwrap_err();
        assert_eq!(err, "xzgrep: Missing pattern; try 'xzgrep --help' for help");
        assert!(parse(&["--help"]).unwrap().show_help);
        assert!(parse(&["-Vi"]).unwrap().show_version);
    }

    /// Options that upstream doesn't support are rejected, also within a cluster.
    #[test]
    fn parse_args_rejects_unsupported_options() {
        assert_eq!(
            parse(&["-rn", "pat"]).unwrap_err(),
            "xzgrep: -r: Option not supported"
        );
        assert_eq!(
            parse(&["--include=*.xz", "pat"]).unwrap_err(),
            "xzgrep: --include=*.xz: Option not supported"
        );
    }

    /// `-h`/`-H`/`-l`/`-L` should be detected; only `-h` is forwarded.
    #[test]
    fn parse_args_tracks_filename_flags() {
        let parsed = parse(&["-H", "pat", "file"]).unwrap();
        assert!(parsed.with_filename);
        assert!(!parsed.no_filename);
        assert_eq!(parsed.grep_args, os(&["-e", "pat"]));

        let parsed = parse(&["-h", "pat", "file"]).unwrap();
        assert!(parsed.no_filename);
        assert_eq!(parsed.grep_args, os(&["-h", "-e", "pat"]));

        let parsed = parse(&["--files-without-match", "--with-f", "pat"]).unwrap();
        assert!(parsed.files_without_matches);
        assert!(!parsed.files_with_matches);
        assert!(parsed.with_filename);
        assert_eq!(parsed.grep_args, os(&["-e", "pat"]));
    }

    /// Invoking as `xzegrep` should inject `-E` unless `GREP` is set.
    #[test]
    fn parse_args_detects_xzegrep_mode() {
        let args = os(&["p"]);
        let parsed = parse_args(
            OsStr::new("/usr/bin/xzegrep"),
            &args,
            &Environment::default(),
        )
        .unwrap();
        assert_eq!(parsed.invoked_as, OsString::from("xzegrep"));
        assert_eq!(parsed.grep_program, OsString::from("grep"));
        assert_eq!(parsed.grep_base_args, os(&["-E"]));

        let environment = Environment {
            grep: Some(OsString::from(" ggrep\t-i  -w\n")),
            ..Environment::default()
        };
        let parsed = parse_args(OsStr::new("/usr/bin/xzegrep"), &args, &environment).unwrap();
        assert_eq!(parsed.grep_program, OsString::from("ggrep"));
        assert_eq!(parsed.grep_base_args, os(&["-i", "-w"]));
    }
}
