//! XZ-compressed file pager utility.
//!
//! Runs `less` with `xz` as its input preprocessor, so `less` shows the uncompressed contents.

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

/// Name in the version line (independent of `argv[0]`), and in messages when `argv[0]` is
/// missing or empty.
const PROGRAM_NAME: &str = "xzless";

/// The pager to run.
const LESS: &str = "less";

/// Characters `less` quotes in file names passed to the preprocessor, used unless
/// `LESSMETACHARS` is already set. Works around less 394 and older mishandling `$%=~`.
const LESS_METACHARS: &str = " \t\n';*?\"()<>[|&^`#\\$%=~";

mod opts;

/// Runs `xzless`, also when invoked as `lzless`.
pub(crate) fn main() {
    let argv0 = env::args_os().next().unwrap_or_default();
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let parsed = opts::parse_args(&argv0, &args);
    let name = parsed.program_name.to_string_lossy();

    if parsed.show_help || parsed.show_version {
        // Die on `SIGPIPE` if stdout is a closed pipe, as the shell running the script would.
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

    // Report a failed exec the way the shell does: 127 if `less` is not found, 126 otherwise.
    let err = exec(less);
    process::exit(script_exec_failed(
        &parsed.program_path,
        OsStr::new(LESS),
        err,
    ));
}

/// Returns the major version of `less` from `less -V`, or `None` if it cannot be determined.
///
/// A failure to run `less` is reported with `program_path` (`$0`) in bash's words.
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

/// Returns the `LESSOPEN` value that makes `less` of major `version` decompress with `xz`.
///
/// less 429+ also runs the preprocessor on stdin (`|-`); less 451+ shows an empty file rather
/// than the raw one when `xz` succeeds with no output (`||-`).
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

/// Returns the shell word that runs [`xz_program`] from `LESSOPEN`.
///
/// Plain `xz` when that is what `PATH` finds, so its messages say `xz`; otherwise the quoted
/// path with `%` doubled, since `less` treats `LESSOPEN` as a format string.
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

/// Replaces this process with `less`; returns only if `less` cannot be run.
///
/// Without `exec`, `less` runs as a child and this process exits with its code.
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

/// Prints the usage for `name`; a write failure is reported with `program_path`.
///
/// The `Report bugs to` line is left out on purpose, as in `xz --help`.
///
/// Returns the exit status of [`script_write_stdout`].
fn print_usage(program_path: &OsStr, name: &str) -> i32 {
    let usage = format!(
        "Usage: {name} [OPTION]... [FILE]...\n\
Like '{LESS}', but operate on the uncompressed contents of xz compressed FILEs.\n\n\
Options are the same as for '{LESS}'.\n\n",
    );
    script_write_stdout(program_path, usage.as_bytes())
}

/// Prints the version; a write failure is reported with `program_path`.
///
/// Like `xz --version`, it names xz-rs rather than XZ Utils on purpose.
///
/// Returns the exit status of [`script_write_stdout`].
fn print_version(program_path: &OsStr) -> i32 {
    let version = format!("{PROGRAM_NAME} (xz-rs) {}\n", env!("CARGO_PKG_VERSION"));
    script_write_stdout(program_path, version.as_bytes())
}
