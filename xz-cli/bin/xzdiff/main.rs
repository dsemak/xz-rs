//! XZ-compressed file diff and comparison utility.
//!
//! Compares the uncompressed contents of files without writing them to disk: like `cmp` when
//! the invocation name contains `cmp`, like `diff` otherwise.

use std::env;
use std::ffi::OsString;
use std::process;

use xz_cli::{restore_default_sigpipe, script_write_stdout};

mod compare;
mod opts;

/// Runs `xzdiff`, also when invoked as `xzcmp`, `lzcmp` or `lzdiff`.
pub(crate) fn main() {
    let argv0 = env::args_os().next().unwrap_or_default();
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let parsed = opts::parse_args(&argv0, &args);

    // Die on `SIGPIPE` like the shell. The script traps signals only when it falls back to
    // temporary files for lack of `/dev/fd`, which never happens here on Unix; the children
    // are left running, as in the script.
    restore_default_sigpipe();
    if parsed.show_help {
        process::exit(print_usage(&parsed));
    }
    if parsed.show_version {
        process::exit(print_version(&parsed));
    }

    compare::restore_default_sigchld();
    process::exit(run(&parsed));
}

/// Compares the operands and returns the exit code:
///
/// - `0`: no differences
/// - `1`: differences found
/// - `2`: error (including decompression failures)
/// - `126`: `diff` or `cmp` could not be run
/// - `127`: `diff` or `cmp` was not found
/// - `128` plus the signal number: `diff` or `cmp` was terminated by a signal
fn run(parsed: &opts::ParsedArgs) -> i32 {
    let path = parsed.program_path.to_string_lossy();
    let name = parsed.program_name.to_string_lossy();
    let names = compare::ProgramNames {
        argv0: &parsed.program_path,
        path: &path,
        name: &name,
        #[cfg(not(unix))]
        program: parsed.mode.program(),
    };
    compare::run(
        names,
        &parsed.compare_command,
        &parsed.compare_args,
        &parsed.operands,
    )
}

/// Prints the usage text.
///
/// The `Report bugs to` line is left out on purpose, as in `xz --help`.
///
/// Returns the exit status of [`script_write_stdout`].
fn print_usage(parsed: &opts::ParsedArgs) -> i32 {
    let name = parsed.program_name.to_string_lossy();
    let compare_text = parsed.compare_command.text();
    let compare_display = compare_text.to_string_lossy();
    let usage = format!(
        "Usage: {name} [OPTION]... FILE1 [FILE2]\n\
Compare FILE1 to FILE2, using their uncompressed contents if they are\n\
compressed.  If FILE2 is omitted, then the files compared are FILE1 and\n\
FILE1 from which the compression format suffix has been stripped.\n\n\
Do comparisons like '{compare_display}' does.  \
OPTIONs are the same as for '{compare_display}'.\n\n",
    );
    script_write_stdout(&parsed.program_path, usage.as_bytes())
}

/// Prints the version text.
///
/// Like `xz --version`, it names xz-rs rather than XZ Utils on purpose.
///
/// Returns the exit status of [`script_write_stdout`].
fn print_version(parsed: &opts::ParsedArgs) -> i32 {
    let version = format!(
        "{} (xz-rs) {}\n",
        parsed.mode.program(),
        env!("CARGO_PKG_VERSION")
    );
    script_write_stdout(&parsed.program_path, version.as_bytes())
}
