//! XZ-compressed file diff and comparison utility
//!
//! This utility compares XZ-compressed files without explicitly
//! decompressing them to disk. Like the upstream `xzdiff` script, which is
//! installed as `xzcmp` too, it compares them like `cmp` when the name it is
//! invoked with contains `cmp`, and like `diff` otherwise.

use std::env;
use std::ffi::OsString;
use std::process;

use xz_cli::{
    caught_signal, install_signal_handlers, restore_default_sigpipe, script_write_stdout,
};

mod compare;
mod opts;

/// Runs `xzdiff`, which also runs as `xzcmp`, `lzcmp` and `lzdiff`, the
/// names that upstream installs as links to it.
pub(crate) fn main() {
    let argv0 = env::args_os().next().unwrap_or_default();
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let parsed = opts::parse_args(&argv0, &args);

    if parsed.show_help || parsed.show_version {
        // Like the shell running the upstream script, which sets its traps only when it
        // compares files, be terminated by `SIGPIPE` if standard output is a closed pipe.
        restore_default_sigpipe();
    }
    if parsed.show_help {
        process::exit(print_usage(&parsed));
    }
    if parsed.show_version {
        process::exit(print_version(&parsed));
    }

    if install_signal_handlers().is_err() {
        eprintln!(
            "{}: Cannot establish signal handlers",
            parsed.program_path.to_string_lossy()
        );
        process::exit(2);
    }
    compare::restore_default_sigchld();

    let code = run(&parsed);

    // A signal makes it exit with status 2 once diff or cmp has exited. Upstream sets a trap
    // that does this only where it decompresses into temporary files (without /dev/fd), and
    // is terminated by the signal otherwise; the status is kept the same everywhere.
    if caught_signal().is_some() {
        process::exit(2);
    }

    process::exit(code);
}

/// Execute the `xzdiff` or `xzcmp` command.
///
/// # Returns
///
/// Returns the exit code to use for the process:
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

/// Print usage text to stdout.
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

/// Print version text to stdout.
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
