//! XZ-compressed file diff utility
//!
//! This utility compares XZ-compressed files without explicitly
//! decompressing them to disk.

use std::env;
use std::ffi::OsString;
use std::process;

use xz_cli::{
    caught_signal, install_signal_handlers, restore_default_sigpipe, script_write_stdout,
    ScriptCommand,
};

const PROGRAM_NAME: &str = "xzdiff";

mod compare;
mod opts;

/// Runs `xzdiff`, which also runs as `lzdiff`, the names that upstream
/// installs as links to it.
pub(crate) fn main() {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let parsed = opts::parse_args(&args);

    if parsed.show_help || parsed.show_version {
        // Like the shell running the upstream script, which sets its traps only when it
        // compares files, be terminated by `SIGPIPE` if standard output is a closed pipe.
        restore_default_sigpipe();
    }
    if parsed.show_help {
        process::exit(print_usage(&parsed.diff_command));
    }
    if parsed.show_version {
        process::exit(print_version());
    }

    if install_signal_handlers().is_err() {
        eprintln!("{PROGRAM_NAME}: Cannot establish signal handlers");
        process::exit(2);
    }
    compare::restore_default_sigchld();

    let code = run(&parsed);

    // A signal makes it exit with status 2 once diff has exited. Upstream sets a trap that
    // does this only where it decompresses into temporary files (without /dev/fd), and
    // is terminated by the signal otherwise; the status is kept the same everywhere.
    if caught_signal().is_some() {
        process::exit(2);
    }

    process::exit(code);
}

/// Execute the `xzdiff` command.
///
/// # Returns
///
/// Returns the exit code to use for the process:
///
/// - `0`: no differences
/// - `1`: differences found
/// - `2`: error (including decompression failures)
/// - `126`: `diff` could not be run
/// - `127`: `diff` was not found
/// - `128` plus the signal number: `diff` was terminated by a signal
fn run(parsed: &opts::ParsedArgs) -> i32 {
    compare::run(
        PROGRAM_NAME,
        &parsed.diff_command,
        &parsed.diff_args,
        &parsed.operands,
    )
}

/// Print usage text to stdout.
///
/// Returns the exit status of [`script_write_stdout`].
fn print_usage(diff_command: &ScriptCommand) -> i32 {
    let diff_text = diff_command.text();
    let diff_display = diff_text.to_string_lossy();
    let usage = format!(
        "Usage: xzdiff [OPTION]... FILE1 [FILE2]\n\
Compare FILE1 to FILE2, using their uncompressed contents if they are\n\
compressed. If FILE2 is omitted, then the files compared are FILE1 and\n\
FILE1 from which the compression format suffix has been stripped.\n\n\
Do comparisons like '{diff_display}' does. OPTIONs are the same as for '{diff_display}'.\n\n",
    );
    script_write_stdout(usage.as_bytes())
}

/// Print version text to stdout.
///
/// Returns the exit status of [`script_write_stdout`].
fn print_version() -> i32 {
    let version = format!("{PROGRAM_NAME} (xz-rs) {}\n", env!("CARGO_PKG_VERSION"));
    script_write_stdout(version.as_bytes())
}
