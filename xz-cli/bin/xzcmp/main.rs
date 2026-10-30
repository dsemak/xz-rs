//! XZ-compressed file comparison utility
//!
//! This utility compares XZ-compressed files without explicitly
//! decompressing them to disk. It provides byte-by-byte comparison
//! of the decompressed content, similar to 'cmp' for regular files.

use std::env;
use std::ffi::OsString;
use std::process;

use xz_cli::{caught_signal, install_signal_handlers, ScriptCommand};

const PROGRAM_NAME: &str = "xzcmp";

#[path = "../xzdiff/compare.rs"]
mod compare;
mod opts;

/// Runs `xzcmp`, which also runs as `lzcmp`, the names that upstream
/// installs as links to it.
pub(crate) fn main() {
    if install_signal_handlers().is_err() {
        eprintln!("{PROGRAM_NAME}: Cannot establish signal handlers");
        process::exit(2);
    }
    compare::restore_default_sigchld();

    let code = run();

    // A signal makes it exit with status 2 once cmp has exited. Upstream sets a trap that
    // does this only where it decompresses into temporary files (without /dev/fd), and
    // is terminated by the signal otherwise; the status is kept the same everywhere.
    if caught_signal().is_some() {
        process::exit(2);
    }

    process::exit(code);
}

/// Execute the `xzcmp` command.
///
/// # Returns
///
/// Returns the exit code to use for the process:
///
/// - `0`: no differences
/// - `1`: differences found
/// - `2`: error (including decompression failures)
/// - `126`: `cmp` could not be run
/// - `127`: `cmp` was not found
/// - `128` plus the signal number: `cmp` was terminated by a signal
fn run() -> i32 {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let parsed = opts::parse_args(&args);

    if parsed.show_help {
        print_usage(&parsed.cmp_command);
        return 0;
    }

    if parsed.show_version {
        print_version();
        return 0;
    }

    compare::run(
        PROGRAM_NAME,
        &parsed.cmp_command,
        &parsed.cmp_args,
        &parsed.operands,
    )
}

/// Print usage text to stdout.
fn print_usage(cmp_command: &ScriptCommand) {
    let cmp_text = cmp_command.text();
    let cmp_display = cmp_text.to_string_lossy();
    println!(
        "Usage: xzcmp [OPTION]... FILE1 [FILE2]\n\
Compare FILE1 to FILE2, using their uncompressed contents if they are\n\
compressed. If FILE2 is omitted, then the files compared are FILE1 and\n\
FILE1 from which the compression format suffix has been stripped.\n\n\
Do comparisons like '{cmp_display}' does. OPTIONs are the same as for '{cmp_display}'.\n",
    );
}

/// Print version text to stdout.
fn print_version() {
    println!("{PROGRAM_NAME} (xz-rs) {}", env!("CARGO_PKG_VERSION"));
}
