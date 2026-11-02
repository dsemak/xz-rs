//! XZ-compressed file pager utility.
//!
//! Like the upstream `xzless` script, this utility runs `less` with `xz` as its input
//! preprocessor, so that `less` shows the uncompressed contents of the files as it reads them.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};

use xz_cli::{
    inherit_ignored_sigpipe, restore_default_sigpipe, script_exec_failed, script_spawn_failed,
    script_write_stdout, xz_program,
};

/// The name in the version line, which like upstream doesn't depend on the name the program
/// was invoked as, and the name of the program in messages if `argv[0]` is missing or empty.
const PROGRAM_NAME: &str = "xzless";

/// The pager that is run.
const LESS: &str = "less";

/// Characters that `less` quotes in the file names that it gives to the input preprocessor,
/// set like upstream does unless `LESSMETACHARS` is set, which works around less 394 and
/// earlier mishandling `$%=~`.
const LESS_METACHARS: &str = " \t\n';*?\"()<>[|&^`#\\$%=~";

mod opts;

/// Runs `xzless`, which also runs as `lzless`, the names that upstream
/// installs as links to it.
pub(crate) fn main() {
    let argv0 = env::args_os().next().unwrap_or_default();
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let parsed = opts::parse_args(&argv0, &args);
    let name = parsed.program_name.to_string_lossy();

    if parsed.show_help || parsed.show_version {
        // Like the shell running the upstream script, be terminated by `SIGPIPE` if standard
        // output is a closed pipe.
        restore_default_sigpipe();
    }
    if parsed.show_help {
        process::exit(print_usage(&parsed.program_path, &name));
    }

    if parsed.show_version {
        process::exit(print_version(&parsed.program_path));
    }

    let version = less_version(&parsed.program_path);
    let mut less = Command::new(LESS);
    if env::var_os("LESSMETACHARS").is_none() {
        less.env("LESSMETACHARS", LESS_METACHARS);
    }
    less.env("LESSOPEN", lessopen(version));
    if version.is_some_and(|version| version >= 632) {
        less.arg("--show-preproc-errors");
    }
    less.args(&args);
    inherit_ignored_sigpipe(&mut less);

    // Like the shell that runs the upstream script, report that `less` could not be run like
    // `exec` does, and exit with 127 if it was not found and with 126 otherwise.
    let err = exec(less);
    process::exit(script_exec_failed(
        &parsed.program_path,
        OsStr::new(LESS),
        err,
    ));
}

/// Returns the major version of `less`, like upstream reads it from `less -V`, or `None` if it
/// cannot be determined.
///
/// Like the shell running the upstream script, reports with `program_path` (`$0`) if `less`
/// cannot be run, in bash's words like the other wrappers.
fn less_version(program_path: &OsStr) -> Option<u32> {
    let mut less = Command::new(LESS);
    less.arg("-V").stderr(Stdio::inherit());
    inherit_ignored_sigpipe(&mut less);
    let output = match less.output() {
        Ok(output) => output,
        Err(err) => {
            script_spawn_failed(program_path, OsStr::new(LESS), err);
            return None;
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let version = stdout.lines().next()?.split_whitespace().nth(1)?;
    version.split('.').next()?.parse().ok()
}

/// Returns the `LESSOPEN` that makes `less` of major version `version` decompress its input
/// with `xz -cdfqQ`, like upstream.
///
/// less 451 and later show an empty file if `xz` succeeds without output (`||-`), instead of
/// the raw file, and less 429 and later also run the preprocessor on standard input (`|-`).
fn lessopen(version: Option<u32>) -> OsString {
    let prefix = match version {
        Some(version) if version >= 451 => "||-",
        Some(version) if version >= 429 => "|-",
        _ => "|",
    };

    let mut lessopen = OsString::from(prefix);
    lessopen.push(xz_shell_word());
    lessopen.push(" --format=auto -cdfqQ -- %s");
    lessopen
}

/// Returns how the input preprocessor in `LESSOPEN` runs [`xz_program`] with the shell.
///
/// Like upstream, `xz` is run by its name if it is the `xz` that the shell finds in `PATH`, so
/// that it prefixes its messages with its name. Otherwise it is run by its path, which is
/// quoted for the shell, and in which `%` is doubled since `less` reads `LESSOPEN` as a format
/// in which `%s` is the file name.
fn xz_shell_word() -> OsString {
    let program = xz_program();
    let name = program.file_name().unwrap_or(program.as_os_str());
    if first_in_path(name).is_some_and(|found| same_file(&found, &program)) {
        return OsString::from("xz");
    }
    quote_for_lessopen(program.as_os_str())
}

/// Returns the first file named `name` in the directories of `PATH`.
fn first_in_path(name: &OsStr) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|file| file.is_file())
}

/// Returns `true` if `a` and `b` name the same file.
fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Quotes `word` for the shell that `less` runs the input preprocessor with, and doubles `%`
/// in it for the format of `LESSOPEN`.
#[cfg(unix)]
fn quote_for_lessopen(word: &OsStr) -> OsString {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let mut quoted = vec![b'\''];
    for &byte in word.as_bytes() {
        match byte {
            b'\'' => quoted.extend_from_slice(b"'\\''"),
            b'%' => quoted.extend_from_slice(b"%%"),
            _ => quoted.push(byte),
        }
    }
    quoted.push(b'\'');
    OsString::from_vec(quoted)
}

/// Quotes `word` for the shell that `less` runs the input preprocessor with, and doubles `%`
/// in it for the format of `LESSOPEN`.
#[cfg(windows)]
fn quote_for_lessopen(word: &OsStr) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    // File names on Windows cannot contain double quotes.
    let (quote, percent) = (u16::from(b'"'), u16::from(b'%'));
    let mut quoted = vec![quote];
    for unit in word.encode_wide() {
        quoted.push(unit);
        if unit == percent {
            quoted.push(percent);
        }
    }
    quoted.push(quote);
    OsString::from_wide(&quoted)
}

/// Runs `less` in place of this process, like upstream does with `exec`.
///
/// Returns only if `less` cannot be run. On non-Unix platforms, `less` is run as a child
/// process instead, and this process exits with its exit code.
fn exec(mut less: Command) -> io::Error {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        less.exec()
    }
    #[cfg(not(unix))]
    match less.status() {
        Ok(status) => process::exit(status.code().unwrap_or(1)),
        Err(err) => err,
    }
}

/// Print usage text to stdout, with `name` as the name of the program and `program_path` in
/// the message if it fails.
///
/// Unlike that of upstream, the usage doesn't end with the line `Report bugs to
/// <xz@tukaani.org>.`, which is left out deliberately, like the addresses that `xz --help`
/// leaves out.
///
/// Returns the exit status of [`script_write_stdout`].
fn print_usage(program_path: &OsStr, name: &str) -> i32 {
    let usage = format!(
        "Usage: {name} [OPTION]... [FILE]...\n\
Display FILEs in a pager, using their uncompressed contents if they are\n\
compressed. If no FILE is specified, read from standard input.\n\n\
OPTIONs are the same as for '{LESS}'.\n\n",
    );
    script_write_stdout(program_path, usage.as_bytes())
}

/// Print version text to stdout, with `program_path` in the message if it fails.
///
/// Like `xz --version`, the version deliberately names this implementation and its version
/// number, where upstream prints `(XZ Utils) 5.8.4` after the name.
///
/// Returns the exit status of [`script_write_stdout`].
fn print_version(program_path: &OsStr) -> i32 {
    let version = format!("{PROGRAM_NAME} (xz-rs) {}\n", env!("CARGO_PKG_VERSION"));
    script_write_stdout(program_path, version.as_bytes())
}
