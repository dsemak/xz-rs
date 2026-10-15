//! XZ-compressed file grep utility
//!
//! This utility searches for patterns in XZ-compressed files without
//! explicitly decompressing them to disk.

use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, Stdio};

use xz_cli::{
    decompress_file, format_diagnostic_for_stderr, inherit_ignored_sigpipe, open_input,
    open_input_file, restore_default_sigpipe, shell_exit_status, sigpipe_exit_status, CliConfig,
    Diagnostic, DiagnosticCause, Error, IoErrorNoCode, OperationMode, Severity,
    DEFAULT_BUFFER_SIZE,
};

const PROGRAM_NAME: &str = "xzgrep";

/// Environment variables of compressors that upstream unsets so that they don't affect the
/// decompressors it runs.
const UNSET_ENV_VARS: &[&str] = &["GZIP", "BZIP", "BZIP2", "LZOP"];

mod opts;

fn main() {
    let argv0 = env::args_os()
        .next()
        .unwrap_or_else(|| OsString::from(PROGRAM_NAME));
    let args: Vec<OsString> = env::args_os().skip(1).collect();

    let parsed = match opts::parse_args(&argv0, &args, &opts::Environment::from_process()) {
        Ok(parsed) => parsed,
        Err(message) => {
            // Like upstream for an unsupported option. For a missing option argument or
            // pattern, upstream exits through `${1?}`, whose status depends on the shell (1
            // for bash, 2 for dash), so grep's error status 2 is used too.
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
        process::exit(print_version(&parsed.invoked_as));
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
fn run(parsed: &opts::ParsedArgs) -> i32 {
    let files = if parsed.files.is_empty() {
        vec![PathBuf::from("-")]
    } else {
        parsed.files.clone()
    };

    // stdin cannot be meaningfully consumed more than once.
    let stdin_count = files.iter().filter(|file| *file == Path::new("-")).count();
    if stdin_count > 0 && files.len() > 1 {
        eprintln!("{PROGRAM_NAME}: '-' can only be used as the sole input");
        return 2;
    }

    let output = if parsed.files_with_matches {
        OutputMode::FilesWithMatches
    } else if parsed.files_without_matches {
        OutputMode::FilesWithoutMatch
    } else if !parsed.with_filename && (files.len() == 1 || parsed.no_filename) {
        OutputMode::Plain
    } else if grep_supports_label(&parsed.grep_program, &parsed.grep_base_args) {
        OutputMode::Label
    } else {
        OutputMode::WithFilename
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
/// Returns the exit status of [`write_stdout`].
fn print_usage(parsed: &opts::ParsedArgs) -> i32 {
    let name = parsed.program_name.to_string_lossy();
    let grep_display = std::iter::once(&parsed.grep_program)
        .chain(&parsed.grep_base_args)
        .map(|word| word.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let usage = format!(
        "Usage: {name} [OPTION]... [-e] PATTERN [FILE]...\n\
Look for instances of PATTERN in the input FILEs, using their\n\
uncompressed contents if they are compressed.\n\n\
OPTIONs are the same as for '{grep_display}'.\n\n",
    );
    write_stdout(usage.as_bytes())
}

/// Print version text to stdout.
///
/// Returns the exit status of [`write_stdout`].
fn print_version(invoked_as: &OsStr) -> i32 {
    let version = format!(
        "{} (xz-rs) {}\n",
        invoked_as.to_string_lossy(),
        env!("CARGO_PKG_VERSION")
    );
    write_stdout(version.as_bytes())
}

/// Writes `bytes` to stdout and flushes it, so that the output stays ordered with that of
/// `grep`.
///
/// Returns `0` on success. Like `printf ... || exit 2` in upstream, returns `2` if writing
/// fails, or 128 plus `SIGPIPE` if standard output is a closed pipe and `SIGPIPE` hasn't been
/// left ignored, since upstream's `printf` is then terminated by it.
fn write_stdout(bytes: &[u8]) -> i32 {
    let mut stdout = io::stdout().lock();
    match stdout.write_all(bytes).and_then(|()| stdout.flush()) {
        Ok(()) => 0,
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => sigpipe_exit_status().unwrap_or(2),
        Err(_) => 2,
    }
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
    /// Prefix the matching lines with the name `grep` uses for stdin, because it doesn't
    /// support `--label`.
    WithFilename,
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
    /// Decompress in this process like `xz -cdfqQ --format=auto`, which copies data in an
    /// unknown format unchanged.
    Builtin,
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
        Decompressor::Builtin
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
    let mut grep = Command::new(&parsed.grep_program);
    grep.args(&parsed.grep_base_args);
    grep.args(&parsed.grep_args);
    match output {
        OutputMode::FilesWithMatches | OutputMode::FilesWithoutMatch => {
            grep.arg("-q");
        }
        OutputMode::Plain => {}
        OutputMode::Label if file != Path::new("-") => {
            grep.arg("-H").arg("--label").arg(file);
        }
        // If reading from stdin, let grep use whatever name it prefers for stdin.
        OutputMode::Label | OutputMode::WithFilename => {
            grep.arg("-H");
        }
    }
    grep.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    prepare_child(&mut grep);

    let (grep_status, decompressor) = match decompressor_for(file) {
        Decompressor::Builtin => run_with_builtin_decompressor(&parsed.program_name, grep, file),
        Decompressor::External(program, args) => {
            let mut decompressor = Command::new(program);
            decompressor.args(args).arg("--").arg(file);
            decompressor
                .stdin(Stdio::inherit())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit());
            prepare_child(&mut decompressor);
            run_with_external_decompressor(&parsed.program_name, grep, decompressor)
        }
    };

    let r = match output {
        OutputMode::FilesWithMatches if grep_status == 0 => write_file_name(file),
        OutputMode::FilesWithoutMatch if grep_status == 1 => match write_file_name(file) {
            0 => 1,
            status => status,
        },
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

/// Writes the name of `file` followed by a newline to stdout.
///
/// Returns the exit status of [`write_stdout`].
fn write_file_name(file: &Path) -> i32 {
    let mut line = file.as_os_str().as_encoded_bytes().to_vec();
    line.push(b'\n');
    write_stdout(&line)
}

/// Runs `grep` and decompresses `file` into its stdin in this process.
///
/// Returns the exit status of `grep` and the outcome of decompression.
fn run_with_builtin_decompressor(
    program_name: &OsStr,
    mut grep: Command,
    file: &Path,
) -> (i32, DecompressorStatus) {
    grep.stdin(Stdio::piped());
    let mut child = match spawn(program_name, &mut grep) {
        Ok(child) => child,
        Err(status) => return (status, DecompressorStatus::Success),
    };

    let decompressor = match child.stdin.take() {
        Some(stdin) => decompress_builtin(file, stdin),
        None => DecompressorStatus::Success,
    };

    (wait(program_name, &mut child), decompressor)
}

/// Runs `decompressor` with its output piped into `grep`.
///
/// Returns the exit status of `grep` and the outcome of decompression.
fn run_with_external_decompressor(
    program_name: &OsStr,
    mut grep: Command,
    mut decompressor: Command,
) -> (i32, DecompressorStatus) {
    let mut decompressor = spawn(program_name, &mut decompressor).ok();

    let grep_input = decompressor
        .as_mut()
        .and_then(|child| child.stdout.take())
        .map_or_else(Stdio::null, Stdio::from);
    grep.stdin(grep_input);
    let grep_child = spawn(program_name, &mut grep);
    // Close the copy of the read end of the pipe that `grep` holds, so that the
    // decompressor isn't left blocked writing to it if grep exits early or couldn't be
    // started.
    drop(grep);
    let grep_status = match grep_child {
        Ok(mut child) => wait(program_name, &mut child),
        Err(status) => status,
    };

    let decompressor_status = match decompressor {
        Some(mut child) => match wait(program_name, &mut child) {
            0 => DecompressorStatus::Success,
            status if is_sigpipe_status(status) => DecompressorStatus::Success,
            status if status >= 128 => DecompressorStatus::Signaled(status),
            _ => DecompressorStatus::Failed,
        },
        None => DecompressorStatus::Failed,
    };
    (grep_status, decompressor_status)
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

/// Starts `command`, reporting failure like a shell does.
///
/// # Errors
///
/// Returns the exit status a shell uses when it cannot run a command: `127` if the program
/// was not found and `126` otherwise.
fn spawn(program_name: &OsStr, command: &mut Command) -> Result<Child, i32> {
    command.spawn().map_err(|err| {
        let status = if err.kind() == io::ErrorKind::NotFound {
            127
        } else {
            126
        };
        eprintln!(
            "{}: {}: {}",
            program_name.to_string_lossy(),
            command.get_program().to_string_lossy(),
            IoErrorNoCode::new(err)
        );
        status
    })
}

/// Waits for `child` to exit and returns its exit status like a shell reports it.
fn wait(program_name: &OsStr, child: &mut Child) -> i32 {
    match child.wait() {
        Ok(status) => shell_exit_status(status).unwrap_or(2),
        Err(err) => {
            eprintln!(
                "{}: {}",
                program_name.to_string_lossy(),
                IoErrorNoCode::new(err)
            );
            2
        }
    }
}

/// Decompresses `file` (`-` for stdin) into `output` like `xz -cdfqQ --format=auto` does,
/// reporting errors like it.
///
/// Unlike the `xz` that upstream runs, this doesn't read options from `XZ_OPT`, which the
/// `xz` of this project doesn't support either. It is called only once `grep` has been
/// started, so if that fails, `file` isn't opened and errors with it aren't reported, but the
/// exit status is the same.
fn decompress_builtin(file: &Path, output: impl Write) -> DecompressorStatus {
    // Like `xz -cdfqQ` that upstream runs, there is no memory usage limit. `--stdout` with
    // `--force` copies data in an unknown format unchanged, and `-qQ` hides warnings and
    // keeps them from affecting the exit status.
    let config = CliConfig {
        mode: OperationMode::Decompress,
        stdout: true,
        force: true,
        quiet: 1,
        no_warn: true,
        ..CliConfig::default()
    };

    let is_stdin = file == Path::new("-");
    let input = if is_stdin {
        open_input(file)
    } else {
        open_input_file(file, &config).map(|input| {
            Box::new(io::BufReader::with_capacity(DEFAULT_BUFFER_SIZE, input)) as Box<dyn io::Read>
        })
    };
    let result = input.and_then(|input| decompress_file(input, output, &config));

    let cause = match result {
        Ok(_) => return DecompressorStatus::Success,
        // grep may exit early (e.g. `-q`), which closes its stdin.
        Err(cause) if is_broken_pipe(&cause) => return DecompressorStatus::Success,
        Err(cause) => cause,
    };
    let severity = cause.severity();
    let diagnostic = Diagnostic::new(cause, "xz", (!is_stdin).then_some(file));
    if let Some(message) = format_diagnostic_for_stderr(config.quiet, &diagnostic) {
        eprintln!("{message}");
    }
    if severity == Severity::Warning && config.no_warn {
        DecompressorStatus::Success
    } else {
        DecompressorStatus::Failed
    }
}

/// Returns `true` if writing the decompressed data failed because `grep` closed its stdin.
fn is_broken_pipe(cause: &DiagnosticCause) -> bool {
    matches!(
        cause.as_error(),
        Some(Error::WriteCodedOutput { source }) if source.kind() == io::ErrorKind::BrokenPipe
    )
}

/// Checks whether the `grep` implementation supports `-H --label` (GNU and *BSDs), which
/// lets it prefix lines read from stdin with the name of the file.
fn grep_supports_label(grep_program: &OsStr, grep_base_args: &[OsString]) -> bool {
    let mut command = Command::new(grep_program);
    command
        .args(grep_base_args)
        .args(["-H", "--label=f", "x"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    prepare_child(&mut command);

    let output = command.spawn().and_then(|mut child| {
        if let Some(mut stdin) = child.stdin.take() {
            // grep may exit without reading its input, so a failed write is not an error.
            let _ = stdin.write_all(b"x\n");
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
                Decompressor::Builtin,
                "{name}"
            );
        }
    }
}
