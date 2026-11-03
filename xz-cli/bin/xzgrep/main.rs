//! XZ-compressed file grep utility
//!
//! This utility searches for patterns in XZ-compressed files without
//! explicitly decompressing them to disk.

use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{self, Child, ChildStdout, Command, Stdio};

use xz_cli::{
    inherit_ignored_sigpipe, restore_default_sigpipe, script_spawn_failed,
    script_write_error_status, script_write_failed, script_write_stdout, shell_exit_status,
    terminate_on_sigpipe, write_as_subshell, write_stdout, xz_command, BufferedStdout,
    IoErrorNoCode, ScriptCommand,
};

const PROGRAM_NAME: &str = "xzgrep";

/// Environment variables of compressors that upstream unsets so that they don't affect the
/// decompressors it runs.
const UNSET_ENV_VARS: &[&str] = &["GZIP", "BZIP", "BZIP2", "LZOP"];

mod opts;

/// Runs `xzgrep`, which also runs as `xzegrep`, `xzfgrep`, `lzgrep`, `lzegrep` and `lzfgrep`,
/// the names that upstream installs as links to it.
///
/// If an option is not supported, the exit status is 2, like with upstream. If an option
/// lacks its argument or the pattern is missing, upstream exits through `${1?message}`, whose
/// status depends on the shell: 1 with bash, 2 with dash. The status 2 of dash, which is that
/// of `grep` for errors, is kept deliberately.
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
        // Like the shell running the upstream script, be terminated by `SIGPIPE` if standard
        // output is a closed pipe. Nothing is decompressed into a pipe in this case.
        restore_default_sigpipe();
    }
    if parsed.show_help {
        process::exit(print_usage(&parsed));
    }
    if parsed.show_version {
        process::exit(print_version(&parsed));
    }

    // Like the shell running the upstream script, be terminated by `SIGPIPE`, while the output
    // that upstream writes in subshells and with `sed` is written with write_as_subshell().
    if terminate_on_sigpipe().is_err() {
        eprintln!(
            "{}: Cannot establish signal handlers",
            parsed.program_path.to_string_lossy()
        );
        process::exit(2);
    }

    process::exit(run(&parsed));
}

/// Execute the `xzgrep` command.
///
/// # Returns
///
/// Returns the exit code to use for the process:
///
/// - `0`: at least one match was found and no errors occurred
/// - `1`: no matches were found and no errors occurred
/// - `2` or more: an error occurred with some file; it is unknown if matches were found
/// - `128` plus the signal number: `grep` or a decompressor was terminated by a signal, so
///   the remaining files were not searched
///
/// Two cases deliberately don't follow upstream, whose behaviour there depends on the shell or
/// isn't useful. If standard output is closed, upstream fails on `exec 3>&1` before searching,
/// with status 1 and a message of the shell in bash. Here the files are still searched, and
/// failing to write the output is reported like any other write error, with status 2. If
/// standard input is closed and no file is given, the upstream pipeline waits forever, while
/// here the decompressor reports the read error and the status is 2.
fn run(parsed: &opts::ParsedArgs) -> i32 {
    // Like upstream, `-` may be given with other files and more than once: each one is
    // decompressed from what is left of standard input.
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

    let mut res: i32 = 1; // 1: no matches yet
    for file in &files {
        let (mut r, decompressor) = search_file(parsed, file, output);

        // If grep failed due to a signal, exit immediately and ignore remaining files.
        if r >= 128 {
            return r;
        }

        match decompressor {
            DecompressorStatus::Success => {}
            // Decompression failed but continue with the remaining files anyway.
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

/// Print usage text to stdout.
///
/// The line `Report bugs to <xz@tukaani.org>.` that ends the usage of upstream is left
/// out deliberately, like the addresses that `xz --help` leaves out.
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

/// Print version text to stdout.
///
/// Like `xz --version`, the version deliberately names this implementation and its version
/// number, where upstream prints `(XZ Utils) 5.8.4` after the name.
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
    /// Prefix each line of the output of `grep` with the file name in this process, because
    /// `grep` doesn't support `--label`, like upstream does with `sed`.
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
    /// Run `xz --format=auto -cdfqQ` (see [`xz_command`]), which copies data in an unknown
    /// format unchanged. Like upstream, it reads its options from `XZ_DEFAULTS` and `XZ_OPT`
    /// too, which may set e.g. a memory usage limit.
    Xz,
    /// Run an external decompressor: its program and the arguments that precede `--` and
    /// the file name.
    External(&'static str, &'static [&'static str]),
}

/// Selects the decompressor for `file` from its name, like upstream does.
///
/// Files in formats that `xz` doesn't support are decompressed with their own tools;
/// everything else goes through `xz`, which also passes uncompressed data through.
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
/// Returns the exit status of the search like the shell reports it (that of `grep`, adjusted
/// for `-l`/`-L`) and the outcome of decompression.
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
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    prepare_child(&mut decompressor);

    // Upstream appends a colon to the file name, which `sed` then prefixes to each line.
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

/// Prepares `command` to run like a command of the upstream script.
fn prepare_child(command: &mut Command) {
    for var in UNSET_ENV_VARS {
        command.env_remove(var);
    }
    inherit_ignored_sigpipe(command);
}

/// Writes the name of `file` followed by a newline to stdout, unbuffered, so that the output
/// stays ordered with that of `grep`, like `printf` in the subshell of upstream (see
/// [`write_as_subshell`]). A failure is reported with `program_path` like the shell does.
///
/// Returns the exit status of [`script_write_failed`], or `0` on success.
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
/// Returns the exit status of `grep`, which is that of copying its output instead if that is
/// larger, and the outcome of decompression.
fn run_pipeline(
    program_path: &OsStr,
    mut grep: Command,
    mut decompressor: Command,
    prefix: Option<&[u8]>,
) -> (i32, DecompressorStatus) {
    let mut decompressor = spawn(program_path, &mut decompressor).ok();

    let grep_input = decompressor
        .as_mut()
        .and_then(|child| child.stdout.take())
        .map_or_else(Stdio::null, Stdio::from);
    grep.stdin(grep_input);
    grep.stdout(if prefix.is_some() {
        Stdio::piped()
    } else {
        Stdio::inherit()
    });
    let grep_child = spawn(program_path, &mut grep);
    // Close the copy of the read end of the pipe that `grep` holds, so that the
    // decompressor isn't left blocked writing to it if grep exits early or couldn't be
    // started.
    drop(grep);
    let grep_status = match grep_child {
        Ok(mut child) => {
            // Like the status of `sed` in upstream, a failure to copy the output makes the
            // status at least 2. Dropping the output once copying has stopped makes `grep`
            // fail to write any more of it, like it does when `sed` exits.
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

    let decompressor_status = match decompressor {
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

/// Copies the output of `grep` to stdout with `prefix` before each line, like the `sed
/// "s|^|$i|"` of upstream, which prefixes an incomplete last line too. Like `sed`, which is a
/// child process, it writes with [`write_as_subshell`].
///
/// Like `sed`, the output is buffered like the `stdout` of the C library (see
/// [`BufferedStdout`]), and what is still buffered is written once all of it has been read.
///
/// Returns `0` on success and otherwise the exit status of `sed` failing like this: that of
/// [`script_write_error_status`] if writing fails, or `2` if reading fails.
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

/// Returns `true` if `status` is that of a process terminated by `SIGPIPE`, which happens
/// when `grep` exits before reading all of its input (e.g. with `-q`).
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

/// Starts `command`, reporting failure like a shell does (see [`script_spawn_failed`]).
///
/// # Errors
///
/// Returns the exit status a shell uses when it cannot run a command: `127` if the program
/// was not found and `126` otherwise.
fn spawn(program_path: &OsStr, command: &mut Command) -> Result<Child, i32> {
    command
        .spawn()
        .map_err(|err| script_spawn_failed(program_path, command.get_program(), err))
}

/// Waits for `child` to exit and returns its exit status like a shell reports it.
fn wait(program_path: &OsStr, child: &mut Child) -> i32 {
    match child.wait() {
        Ok(status) => shell_exit_status(status).unwrap_or(2),
        Err(err) => {
            eprintln!(
                "{}: {}",
                program_path.to_string_lossy(),
                IoErrorNoCode::new(err)
            );
            2
        }
    }
}

/// Checks whether the `grep` implementation supports `-H --label` (GNU and *BSDs), which
/// lets it prefix lines read from stdin with the name of the file.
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
            // grep may exit without reading its input, so a failed write is not an error. Like
            // `echo` in the pipeline of upstream, it writes as a subshell.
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

    /// Files are dispatched to the decompressors by name like upstream does.
    #[test]
    fn decompressor_for_matches_upstream_patterns() {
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
