//! XZ-compressed file pager utility.
//!
//! This utility displays compressed files by transparently decompressing them
//! and forwarding the resulting paths to a pager (by default `less`).

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};

use tempfile::NamedTempFile;

use xz_cli::{
    caught_signal, decompress_like_xz_cdfqq, exit_if_signaled, exit_if_terminated_by_signal,
    has_compression_extension, inherit_ignored_sigpipe, install_signal_handlers,
};

const PROGRAM_NAME: &str = "xzless";

mod opts;

fn main() {
    if install_signal_handlers().is_err() {
        eprintln!("{PROGRAM_NAME}: Cannot establish signal handlers");
        process::exit(2);
    }

    // The temporary files have been removed when run() returns.
    match run() {
        Ok(code) => {
            // Upstream executes the pager in place of itself, so a SIGINT is left to the pager
            // (less ignores it): it ends this process only if it terminated the pager too. A
            // signal that is caught otherwise terminates this process now.
            if code.is_none() || caught_signal() != Some(libc::SIGINT) {
                exit_if_signaled();
            }
            process::exit(code.unwrap_or(2));
        }
        Err(err) => {
            exit_if_signaled();
            eprintln!("{PROGRAM_NAME}: {err}");
            process::exit(2);
        }
    }
}

/// Execute the `xzless` command.
///
/// # Returns
///
/// Returns the exit code from the selected pager, or `None` if a signal was caught before it
/// was started. Like upstream, which executes the pager in place of itself, this process is
/// terminated by the signal that terminated the pager, once the temporary files have been
/// removed.
fn run() -> Result<Option<i32>, String> {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let parsed = opts::parse_args(&args);

    if parsed.show_help {
        print_usage(&parsed.pager_program);
        return Ok(Some(0));
    }

    if parsed.show_version {
        print_version();
        return Ok(Some(0));
    }

    // Like `less`, read standard input if there are no files, unless an option lacks its
    // value, which the pager reports.
    let files = if parsed.files.is_empty() && !parsed.missing_option_value {
        vec![PathBuf::from("-")]
    } else {
        parsed.files.clone()
    };

    // stdin cannot be meaningfully consumed more than once.
    let stdin_count = files.iter().filter(|file| *file == Path::new("-")).count();
    if stdin_count > 0 && files.len() > 1 {
        return Err("'-' can only be used as the sole input".to_string());
    }

    // Keep tempfiles alive while pager is running.
    let mut temps: Vec<NamedTempFile> = Vec::new();
    let mut pager_inputs: Vec<PathBuf> = Vec::new();

    for file in &files {
        let path = prepare_input_for_pager(file, &mut temps)?;
        // Don't start the pager if a signal was caught while decompressing.
        if caught_signal().is_some() {
            return Ok(None);
        }
        pager_inputs.push(path);
    }

    let mut cmd = Command::new(&parsed.pager_program);
    cmd.args(&parsed.pager_args);
    cmd.args(&pager_inputs);
    cmd.stdin(Stdio::inherit());
    cmd.stdout(Stdio::inherit());
    cmd.stderr(Stdio::inherit());
    inherit_ignored_sigpipe(&mut cmd);

    let status = cmd.status().map_err(|err| err.to_string())?;
    drop(temps);
    exit_if_terminated_by_signal(status);
    Ok(status.code())
}

/// Print usage text to stdout.
fn print_usage(pager_program: &OsStr) {
    let pager = pager_program.to_string_lossy();
    println!(
        "Usage: xzless [OPTION]... [FILE]...\n\
Display FILEs in a pager, using their uncompressed contents if they are\n\
compressed. If no FILE is specified, read from standard input.\n\n\
OPTIONs are the same as for '{pager}'.\n",
    );
}

/// Print version text to stdout.
fn print_version() {
    println!("{PROGRAM_NAME} (xz-rs) {}", env!("CARGO_PKG_VERSION"));
}

/// Prepare an input path suitable for the pager.
///
/// Compressed files and stdin are decompressed into a temporary file like the `xz -cdfqQ`
/// that upstream sets as the input preprocessor of `less` (`LESSOPEN`): data in an unknown
/// format is copied unchanged, and if decompression fails, the error is reported and the data
/// decompressed before it is shown. Like `less` does when its preprocessor fails without
/// output, a named file of which nothing could be decompressed is shown as it is, so that the
/// pager reports a file that cannot be opened. Plain named files are returned unchanged.
fn prepare_input_for_pager(file: &Path, temps: &mut Vec<NamedTempFile>) -> Result<PathBuf, String> {
    let is_stdin = file == Path::new("-");
    if !is_stdin && !has_compression_extension(file) {
        return Ok(file.to_path_buf());
    }

    let tmp = NamedTempFile::new().map_err(|err| err.to_string())?;
    if !decompress_like_xz_cdfqq(file, tmp.as_file()) && !is_stdin {
        let decompressed = tmp
            .as_file()
            .metadata()
            .map_err(|err| err.to_string())?
            .len();
        if decompressed == 0 {
            return Ok(file.to_path_buf());
        }
    }

    let out_path = tmp.path().to_path_buf();
    temps.push(tmp);
    Ok(out_path)
}
