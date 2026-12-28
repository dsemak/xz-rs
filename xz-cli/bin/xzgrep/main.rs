//! XZ-compressed file grep utility.
//!
//! Pipes each file through its decompressor into `grep`, without writing anything to disk.

use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{self, Child, ChildStdout, Command, Stdio};

use xz_cli::{
    inherit_ignored_sigpipe, restore_default_sigpipe, script_spawn_failed,
    script_write_error_status, script_write_failed, script_write_stdout, shell_exit_status,
    terminate_on_sigpipe, write_as_subshell, write_stdout, xz_command, BufferedStdout,
    IoErrorNoCode, ScriptCommand,
};

/// Program name in messages when `argv[0]` is missing or empty.
const PROGRAM_NAME: &str = "xzgrep";

/// Compressor option variables unset so they don't affect the decompressors.
const UNSET_ENV_VARS: &[&str] = &["GZIP", "BZIP", "BZIP2", "LZOP"];

mod opts;

/// Runs `xzgrep`, also when invoked as `xzegrep`, `xzfgrep`, `lzgrep`, `lzegrep` or `lzfgrep`.
///
/// Usage errors exit with 2. For a missing option argument or pattern the upstream script's
/// status depends on the shell (1 in bash, 2 in dash); 2 is used, matching `grep` errors.
pub(crate) fn main() {
    let argv0 = env::args_os().next().unwrap_or_default();
    let args: Vec<OsString> = env::args_os().skip(1).collect();

    let parsed = match opts::parse_args(&argv0, &args, &opts::Environment::from_process()) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("{message}");
            process::exit(2);
        }
    };

    if parsed.show_help || parsed.show_version {
        // Die on `SIGPIPE` if stdout is a closed pipe, as the shell would. No decompressor
        // pipes exist yet, so this is safe.
        restore_default_sigpipe();
    }
    if parsed.show_help {
        process::exit(print_usage(&parsed));
    }
    if parsed.show_version {
        process::exit(print_version(&parsed));
    }

    // Die on `SIGPIPE` like the shell; output that the script writes from subshells or `sed`
    // goes through `write_as_subshell` instead.
    if terminate_on_sigpipe().is_err() {
        eprintln!(
            "{}: Cannot establish signal handlers",
            parsed.program_path.to_string_lossy()
        );
        process::exit(2);
    }

    process::exit(run(&parsed));
}

/// Searches all files and returns the exit code:
///
/// - `0`: at least one match was found and no errors occurred
/// - `1`: no matches were found and no errors occurred
/// - `2` or more: an error occurred with some file; it is unknown if matches were found
/// - `128` plus the signal number: `grep` or a decompressor was terminated by a signal, so
///   the remaining files were not searched
///
/// Closed standard streams deliberately differ from the upstream script, whose behavior there
/// depends on the shell. With stdout closed the files are still searched and the write
/// failure gives status 2 (the script fails on `exec 3>&1` first). With stdin closed and no
/// files the decompressor reports the read error and the status is 2 (the script hangs).
fn run(parsed: &opts::ParsedArgs) -> i32 {
    // `-` may repeat and mix with files; each one reads what is left of stdin.
    let files = if parsed.files.is_empty() {
        vec![PathBuf::from("-")]
    } else {
        parsed.files.clone()
    };

    let output = if parsed.files_with_matches {
        OutputMode::FilesWithMatches
    } else if parsed.files_without_matches {
        OutputMode::FilesWithoutMatch
    } else if !parsed.with_filename && (files.len() == 1 || parsed.no_filename) {
        OutputMode::Plain
    } else if grep_supports_label(&parsed.program_path, &parsed.grep) {
        OutputMode::Label
    } else {
        OutputMode::Prefixed
    };

    let mut res: i32 = 1; // no matches yet
    for file in &files {
        let (mut r, decompressor) = search_file(parsed, file, output);

        // A signal-killed grep stops the search.
        if r >= 128 {
            return r;
        }

        match decompressor {
            DecompressorStatus::Success => {}
            // A failed decompression is an error, but the remaining files are still searched.
            DecompressorStatus::Failed => r = r.max(2),
            DecompressorStatus::Signaled(status) => return status,
        }

        if r >= 2 {
            res = res.max(r);
        } else if r == 0 && res == 1 {
            res = 0;
        }
    }

    res
}

/// Prints the usage text.
///
/// The `Report bugs to` line is left out on purpose, as in `xz --help`.
///
/// Returns the exit status of [`script_write_stdout`].
fn print_usage(parsed: &opts::ParsedArgs) -> i32 {
    let name = parsed.program_name.to_string_lossy();
    let grep_text = parsed.grep.text();
    let grep_display = grep_text.to_string_lossy();
    let usage = format!(
        "Usage: {name} [OPTION]... [-e] PATTERN [FILE]...\n\
Look for instances of PATTERN in the input FILEs, using their\n\
uncompressed contents if they are compressed.\n\n\
OPTIONs are the same as for '{grep_display}'.\n\n",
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
        parsed.invoked_as.to_string_lossy(),
        env!("CARGO_PKG_VERSION")
    );
    script_write_stdout(&parsed.program_path, version.as_bytes())
}

/// How the matches in each file are reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputMode {
    /// `-l`: print the names of the files that match.
    FilesWithMatches,
    /// `-L`: print the names of the files that don't match.
    FilesWithoutMatch,
    /// Print the matching lines as `grep` does.
    Plain,
    /// Prefix the matching lines with the file name using `grep -H --label`.
    Label,
    /// Prefix each output line with the file name here (as the script does with `sed`), for a
    /// `grep` without `--label`.
    Prefixed,
}

/// Outcome of decompressing a file for `grep`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecompressorStatus {
    /// The data was decompressed, or `grep` stopped reading it early.
    Success,
    /// Decompression failed; the error has been reported.
    Failed,
    /// The decompressor was terminated by a signal other than `SIGPIPE`. Holds its exit
    /// status as a shell reports it (128 plus the signal number).
    Signaled(i32),
}

/// Program that decompresses a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decompressor {
    /// `xz --format=auto -cdfqQ` (see [`xz_command`]), which passes unknown data through.
    /// `XZ_DEFAULTS` and `XZ_OPT` still apply, e.g. for a memory usage limit.
    Xz,
    /// An external decompressor: program and the arguments before `-- FILE`.
    External(&'static str, &'static [&'static str]),
}

/// Selects the decompressor for `file` by its name.
///
/// Formats `xz` can't read use their own tools; everything else goes through `xz`.
fn decompressor_for(file: &Path) -> Decompressor {
    let name = file.as_os_str().as_encoded_bytes();
    let has_suffix = |suffix: &[u8]| ends_with_separated(name, suffix);

    if has_suffix(b"z")
        || has_suffix(b"Z")
        || name.ends_with(b"_z")
        || has_suffix(b"gz")
        || name.ends_with(b".taz")
        || name.ends_with(b".tgz")
    {
        Decompressor::External("gzip", &["-cdf"])
    } else if has_suffix(b"bz2") || has_suffix(b"tbz") || name.ends_with(b".tbz2") {
        Decompressor::External("bzip2", &["-cdf"])
    } else if has_suffix(b"lzo") || has_suffix(b"tzo") {
        Decompressor::External("lzop", &["-cdf"])
    } else if has_suffix(b"zst") || has_suffix(b"tzst") {
        // zstd needs -q.
        Decompressor::External("zstd", &["-cdfq"])
    } else if has_suffix(b"lz4") {
        Decompressor::External("lz4", &["-cdf"])
    } else {
        Decompressor::Xz
    }
}

/// Returns `true` if `name` ends with `suffix` preceded by `.` or `-`, like the shell
/// pattern `*[-.]suffix`.
fn ends_with_separated(name: &[u8], suffix: &[u8]) -> bool {
    name.len() > suffix.len()
        && name.ends_with(suffix)
        && matches!(name[name.len() - suffix.len() - 1], b'.' | b'-')
}

/// Searches the decompressed contents of `file` (`-` for stdin).
///
/// Returns the shell-style exit status of `grep` (adjusted for `-l`/`-L`) and the outcome of
/// decompression.
fn search_file(
    parsed: &opts::ParsedArgs,
    file: &Path,
    output: OutputMode,
) -> (i32, DecompressorStatus) {
    let mut grep = parsed.grep.command(&parsed.program_path);
    grep.args(&parsed.grep_args);
    match output {
        OutputMode::FilesWithMatches | OutputMode::FilesWithoutMatch => {
            grep.arg("-q");
        }
        OutputMode::Plain | OutputMode::Prefixed => {}
        OutputMode::Label if file != Path::new("-") => {
            grep.arg("-H").arg("--label").arg(file);
        }
        // If reading from stdin, let grep use whatever name it prefers for stdin.
        OutputMode::Label => {
            grep.arg("-H");
        }
    }
    grep.stderr(Stdio::inherit());
    prepare_child(&mut grep);

    let mut decompressor = match decompressor_for(file) {
        Decompressor::Xz => {
            let mut xz = xz_command();
            xz.args(["--format=auto", "-cdfqQ"]);
            xz
        }
        Decompressor::External(program, args) => {
            let mut command = Command::new(program);
            command.args(args);
            command
        }
    };
    decompressor
        .arg("--")
        .arg(file)
        .stdin(Stdio::inherit())
        .stderr(Stdio::inherit());
    prepare_child(&mut decompressor);

    let prefix = (output == OutputMode::Prefixed).then(|| {
        let mut prefix = file.as_os_str().as_encoded_bytes().to_vec();
        prefix.push(b':');
        prefix
    });
    let (grep_status, decompressor) =
        run_pipeline(&parsed.program_path, grep, decompressor, prefix.as_deref());

    let r = match output {
        OutputMode::FilesWithMatches if grep_status == 0 => {
            write_file_name(&parsed.program_path, file)
        }
        OutputMode::FilesWithoutMatch if grep_status == 1 => {
            match write_file_name(&parsed.program_path, file) {
                0 => 1,
                status => status,
            }
        }
        _ => grep_status,
    };
    (r, decompressor)
}

/// Sets up the environment and `SIGPIPE` disposition of a child the way the script's shell
/// would.
fn prepare_child(command: &mut Command) {
    for var in UNSET_ENV_VARS {
        command.env_remove(var);
    }
    inherit_ignored_sigpipe(command);
}

/// Writes `file` and a newline to stdout unbuffered, keeping order with `grep`'s output.
///
/// Behaves like `printf` in a subshell (see [`write_as_subshell`]); a failure is reported
/// with `program_path`.
///
/// Returns `0`, or the exit status of [`script_write_failed`].
fn write_file_name(program_path: &OsStr, file: &Path) -> i32 {
    let mut line = file.as_os_str().as_encoded_bytes().to_vec();
    line.push(b'\n');
    match write_as_subshell(|| write_stdout(&line)) {
        Ok(()) => 0,
        Err(err) => script_write_failed(program_path, "printf", err),
    }
}

/// Runs `decompressor` with its output piped into `grep`.
///
/// If `prefix` is given, the output of `grep` is copied to stdout with `prefix` before each
/// line (see [`OutputMode::Prefixed`]). Otherwise `grep` writes to stdout itself.
///
/// Without `SIGPIPE`, what `grep` leaves unread is read here, since a broken pipe would look
/// like a decompression error.
///
/// Returns the exit status of `grep` (or of copying its output, if larger) and the outcome of
/// decompression.
fn run_pipeline(
    program_path: &OsStr,
    mut grep: Command,
    mut decompressor: Command,
    prefix: Option<&[u8]>,
) -> (i32, DecompressorStatus) {
    let (reader, writer) = match io::pipe() {
        Ok(pipe) => pipe,
        Err(err) => return (report_error(program_path, err), DecompressorStatus::Failed),
    };
    #[cfg(not(unix))]
    let mut unread = match reader.try_clone() {
        Ok(unread) => unread,
        Err(err) => return (report_error(program_path, err), DecompressorStatus::Failed),
    };

    decompressor.stdout(writer);
    let decompressor_child = spawn(program_path, &mut decompressor).ok();
    // Drop our copy of the pipe's write end so grep sees the end of the data, which is empty
    // if the decompressor can't run.
    drop(decompressor);

    grep.stdin(reader);
    grep.stdout(if prefix.is_some() {
        Stdio::piped()
    } else {
        Stdio::inherit()
    });
    let grep_child = spawn(program_path, &mut grep);
    // Drop our copy of the pipe's read end so the decompressor can't block on it if grep
    // exits early or failed to start.
    drop(grep);
    let grep_status = match grep_child {
        Ok(mut child) => {
            // A copy failure makes the status at least 2, like a failing `sed`. Dropping the
            // pipe afterwards makes further `grep` writes fail, as when `sed` exits.
            let copy_status = match (prefix, child.stdout.take()) {
                (Some(prefix), Some(output)) => copy_with_prefix(output, prefix),
                _ => 0,
            };
            let status = wait(program_path, &mut child);
            if copy_status == 0 {
                status
            } else {
                status.max(copy_status.max(2))
            }
        }
        Err(status) => status,
    };

    // If reading fails, the decompressor fails to write and reports that itself.
    #[cfg(not(unix))]
    let _ = io::copy(&mut unread, &mut io::sink());
    #[cfg(not(unix))]
    drop(unread);

    let decompressor_status = match decompressor_child {
        Some(mut child) => match wait(program_path, &mut child) {
            0 => DecompressorStatus::Success,
            status if is_sigpipe_status(status) => DecompressorStatus::Success,
            status if status >= 128 => DecompressorStatus::Signaled(status),
            _ => DecompressorStatus::Failed,
        },
        None => DecompressorStatus::Failed,
    };
    (grep_status, decompressor_status)
}

/// Copies `grep` output to stdout with `prefix` before each line, as `sed "s|^|$i|"` does,
/// including an unterminated last line.
///
/// Like `sed`, it writes as a child process would (see [`write_as_subshell`]) and buffers
/// like C `stdout` (see [`BufferedStdout`]).
///
/// Returns `0`, [`script_write_error_status`] if writing fails, or `2` if reading fails.
fn copy_with_prefix(output: ChildStdout, prefix: &[u8]) -> i32 {
    let mut input = BufReader::new(output);
    let mut stdout = BufferedStdout::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => return 2,
        }
        if let Err(err) = write_as_subshell(|| {
            stdout
                .write_all(prefix)
                .and_then(|()| stdout.write_all(&line))
        }) {
            return script_write_error_status(&err);
        }
    }
    match write_as_subshell(|| stdout.finish()) {
        Ok(()) => 0,
        Err(err) => script_write_error_status(&err),
    }
}

/// Returns `true` if `status` means death by `SIGPIPE`, as when `grep -q` stops reading early.
fn is_sigpipe_status(status: i32) -> bool {
    #[cfg(unix)]
    {
        status == 128 + libc::SIGPIPE
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        false
    }
}

/// Starts `command`, reporting a failure like a shell (see [`script_spawn_failed`]).
///
/// # Errors
///
/// The shell's status for an unrunnable command: `127` if not found, `126` otherwise.
fn spawn(program_path: &OsStr, command: &mut Command) -> Result<Child, i32> {
    command
        .spawn()
        .map_err(|err| script_spawn_failed(program_path, command.get_program(), err))
}

/// Waits for `child` and returns its exit status as a shell reports it.
fn wait(program_path: &OsStr, child: &mut Child) -> i32 {
    match child.wait() {
        Ok(status) => shell_exit_status(status).unwrap_or(2),
        Err(err) => report_error(program_path, err),
    }
}

/// Reports `err` and returns exit status `2`.
fn report_error(program_path: &OsStr, err: io::Error) -> i32 {
    eprintln!(
        "{}: {}",
        program_path.to_string_lossy(),
        IoErrorNoCode::new(err)
    );
    2
}

/// Returns `true` if `grep` supports `-H --label` (GNU and the BSDs) to name stdin.
fn grep_supports_label(program_path: &OsStr, grep: &ScriptCommand) -> bool {
    let mut command = grep.command(program_path);
    command
        .args(["-H", "--label=f", "x"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    prepare_child(&mut command);

    let output = command.spawn().and_then(|mut child| {
        if let Some(mut stdin) = child.stdin.take() {
            // grep may exit without reading its input, so a failed write is expected.
            let _ = write_as_subshell(|| stdin.write_all(b"x\n"));
        }
        child.wait_with_output()
    });

    // Like `test f:x = "$(...)"`, which strips trailing newlines and ignores the status.
    output.is_ok_and(|out| out.stdout.strip_suffix(b"\n") == Some(b"f:x"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files are dispatched to the decompressors by their name suffix.
    #[test]
    fn decompressor_for_matches_suffix_patterns() {
        let gzip = Decompressor::External("gzip", &["-cdf"]);
        for name in [
            "a.gz", "a-gz", "a.z", "a.Z", "a-z", "a_z", "a.tgz", "a.taz", "d.x/a.gz",
        ] {
            assert_eq!(decompressor_for(Path::new(name)), gzip, "{name}");
        }
        let bzip2 = Decompressor::External("bzip2", &["-cdf"]);
        for name in ["a.bz2", "a-tbz", "a.tbz2"] {
            assert_eq!(decompressor_for(Path::new(name)), bzip2, "{name}");
        }
        assert_eq!(
            decompressor_for(Path::new("a.tzo")),
            Decompressor::External("lzop", &["-cdf"])
        );
        assert_eq!(
            decompressor_for(Path::new("a.tzst")),
            Decompressor::External("zstd", &["-cdfq"])
        );
        assert_eq!(
            decompressor_for(Path::new("a.lz4")),
            Decompressor::External("lz4", &["-cdf"])
        );
        for name in [
            "a.xz", "a.lzma", "a.lz", "a.txt", "a", "gz", "az", "a.GZ", "-", "a-tbz2",
        ] {
            assert_eq!(
                decompressor_for(Path::new(name)),
                Decompressor::Xz,
                "{name}"
            );
        }
    }
}
