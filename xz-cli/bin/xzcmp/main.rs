//! XZ-compressed file comparison utility
//!
//! This utility compares XZ-compressed files without explicitly
//! decompressing them to disk. It provides byte-by-byte comparison
//! of the decompressed content, similar to 'cmp' for regular files.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};

use tempfile::NamedTempFile;

use xz_cli::{
    caught_signal, decompress_file, has_compression_extension, inherit_ignored_sigpipe,
    install_signal_handlers, open_input, shell_exit_status, CliConfig, OperationMode,
};

const PROGRAM_NAME: &str = "xzcmp";

mod opts;

fn main() {
    if install_signal_handlers().is_err() {
        eprintln!("{PROGRAM_NAME}: Cannot establish signal handlers");
        process::exit(2);
    }

    // The temporary files have been removed when run() returns.
    let result = run();

    // Like the trap in upstream xzdiff, a signal makes it exit with status 2 once the
    // temporary files have been removed (after waiting for cmp to exit).
    if caught_signal().is_some() {
        process::exit(2);
    }

    match result {
        Ok(code) => process::exit(code),
        Err(err) => {
            eprintln!("{PROGRAM_NAME}: {err}");
            process::exit(2);
        }
    }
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
/// - `128` plus the signal number: `cmp` was terminated by a signal
fn run() -> Result<i32, String> {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let parsed = opts::parse_args(&args);

    if parsed.show_help {
        print_usage(&parsed.cmp_program);
        return Ok(0);
    }

    if parsed.show_version {
        print_version();
        return Ok(0);
    }

    let (file1, file2) = opts::resolve_operands(&parsed.operands)?;

    // Prepare (possibly decompressed) file paths for cmp.
    let config = CliConfig {
        mode: OperationMode::Decompress,
        no_warn: false,
        ..CliConfig::default()
    };

    // Keep tempfiles alive until after cmp has completed.
    let mut temps: Vec<NamedTempFile> = Vec::new();

    let path1 = materialize_for_cmp(&file1, &config, &mut temps)?;
    let path2 = materialize_for_cmp(&file2, &config, &mut temps)?;

    // Don't start cmp if a signal was caught while decompressing.
    if caught_signal().is_some() {
        return Ok(2);
    }

    let status = run_cmp(&parsed.cmp_program, &parsed.cmp_args, &path1, &path2)
        .map_err(|e| e.to_string())?;

    Ok(shell_exit_status(status).unwrap_or(2))
}

/// Print usage text to stdout.
fn print_usage(cmp_program: &OsStr) {
    let cmp_display = cmp_program.to_string_lossy();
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

/// Prepare a path suitable for `cmp`.
///
/// Compressed files and stdin are decompressed into a temporary file (stdin uses
/// `xz -cdf`-style passthrough for uncompressed data). Plain named files are
/// returned unchanged.
fn materialize_for_cmp(
    path: &Path,
    config: &CliConfig,
    temps: &mut Vec<NamedTempFile>,
) -> Result<PathBuf, String> {
    let is_stdin = path == Path::new("-");
    if !is_stdin && !has_compression_extension(path) {
        return Ok(path.to_path_buf());
    }

    let mut input = open_input(path).map_err(|e| e.to_string())?;

    let tmp = NamedTempFile::new().map_err(|e| e.to_string())?;
    {
        // Materialize stdin to a tempfile so `cmp` never races us for the pipe.
        // `stdout` + `force` copies uncompressed stdin unchanged, matching upstream
        // `xz -cdf`.
        let mut decompress_config = config.clone();
        if is_stdin {
            decompress_config.stdout = true;
            decompress_config.force = true;
        }

        let mut out = File::create(tmp.path()).map_err(|e| e.to_string())?;
        decompress_file(&mut input, &mut out, &decompress_config).map_err(|e| e.to_string())?;
    }

    let out_path = tmp.path().to_path_buf();
    temps.push(tmp);
    Ok(out_path)
}

/// Execute `cmp` and return its exit status.
fn run_cmp(
    cmp_program: &OsStr,
    cmp_args: &[OsString],
    file1: &Path,
    file2: &Path,
) -> io::Result<process::ExitStatus> {
    let mut cmd = Command::new(cmp_program);
    cmd.args(cmp_args);
    cmd.arg("--");
    cmd.arg(file1);
    cmd.arg(file2);
    cmd.stdin(Stdio::inherit());
    cmd.stdout(Stdio::inherit());
    cmd.stderr(Stdio::inherit());
    inherit_ignored_sigpipe(&mut cmd);
    cmd.status()
}
