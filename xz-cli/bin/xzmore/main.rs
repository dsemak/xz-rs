//! XZ-compressed file pager utility.
//!
//! Like the upstream `xzmore` script, this utility shows each file in a pager (by default
//! `more`), using its uncompressed contents if it is compressed.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(windows)]
use std::os::windows::io::AsHandle;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};

use tempfile::NamedTempFile;

use xz_cli::{
    caught_signal, decompress_file, exit_if_signaled, exit_if_terminated_by_signal,
    format_diagnostic_for_stderr, inherit_ignored_sigpipe, install_signal_handlers, io_aborted,
    open_input, open_input_file, AbortOnSignal, CliConfig, Diagnostic, IoErrorNoCode,
    OperationMode, DEFAULT_BUFFER_SIZE,
};

const PROGRAM_NAME: &str = "xzmore";

mod opts;

fn main() {
    if install_signal_handlers().is_err() {
        eprintln!("{PROGRAM_NAME}: Cannot establish signal handlers");
        process::exit(2);
    }

    // The temporary files have been removed when run() returns.
    match run() {
        Ok(code) => {
            // Like upstream, which handles a signal only once the pager has exited, a SIGINT
            // is left to the pager (less ignores it): it ends this process only if it
            // terminated the pager too, and otherwise no further files are shown. A signal
            // that is caught otherwise terminates this process now.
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

/// Execute the `xzmore` command.
///
/// # Returns
///
/// Returns the exit code to use, or `None` if a signal was caught before a pager was started.
/// This process is terminated by the signal that terminated a pager, once the temporary file
/// has been removed.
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

    if parsed.files.is_empty() {
        return page(&parsed, Path::new("-"));
    }

    // stdin cannot be meaningfully consumed more than once.
    let stdin_count = parsed
        .files
        .iter()
        .filter(|file| *file == Path::new("-"))
        .count();
    if stdin_count > 0 && parsed.files.len() > 1 {
        return Err("'-' can only be used as the sole input".to_string());
    }
    if stdin_count > 0 {
        return page(&parsed, Path::new("-"));
    }

    page_files(&parsed, &parsed.files)
}

/// Shows each of `files` in a pager of its own like the upstream script.
///
/// A file that cannot be opened is reported and skipped. Each other file is shown after a
/// `------> FILE <------` header. If standard output is a terminal, the user is asked before
/// each file but the first whether to show it: `s` skips the file, and `e` or `q` ends the
/// program.
///
/// # Returns
///
/// Returns the exit code `0` like upstream, whose exit status depends neither on the files nor
/// on the pagers, or `None` if a signal was caught before a pager was started.
fn page_files(parsed: &opts::ParsedArgs, files: &[PathBuf]) -> Result<Option<i32>, String> {
    let ask = io::stdout().is_terminal();
    let mut first = true;

    for file in files {
        // Upstream skips the file if the shell cannot open it for reading.
        if let Err(err) = File::open(file) {
            eprintln!(
                "{PROGRAM_NAME}: {}: {}",
                file.display(),
                IoErrorNoCode::new(err)
            );
            continue;
        }

        let answer = if first { None } else { ask_next_file(file)? };
        if caught_signal().is_some() {
            return Ok(Some(0));
        }
        match answer {
            Some(b'e' | b'q') => return Ok(Some(0)),
            Some(b's') => {}
            _ => {
                write_stdout(&framed(b"------> ", file, b" <------\n"))?;
                if page(parsed, file)?.is_none() {
                    return Ok(None);
                }
                // Like upstream, which handles a signal once the pager has exited, don't
                // show further files.
                if caught_signal().is_some() {
                    return Ok(Some(0));
                }
            }
        }

        if ask {
            first = false;
        }
    }

    Ok(Some(0))
}

/// Shows `file` (`-` for stdin) in the pager.
///
/// Like the `xz -cdfqQ | $PAGER` pipeline of upstream, the file is decompressed (see
/// [`decompress_builtin`]) into a temporary file that the pager reads as its standard input.
///
/// # Returns
///
/// Returns the exit code of the pager, or `None` if a signal was caught before it was
/// started. This process is terminated by the signal that terminated the pager, once the
/// temporary file has been removed.
fn page(parsed: &opts::ParsedArgs, file: &Path) -> Result<Option<i32>, String> {
    let tmp = NamedTempFile::new().map_err(|err| err.to_string())?;
    decompress_builtin(file, tmp.as_file());

    // Don't start the pager if a signal was caught while decompressing.
    if caught_signal().is_some() {
        return Ok(None);
    }

    let input = tmp.reopen().map_err(|err| err.to_string())?;
    let mut cmd = Command::new(&parsed.pager_program);
    cmd.args(&parsed.pager_args);
    cmd.stdin(Stdio::from(input));
    cmd.stdout(Stdio::inherit());
    cmd.stderr(Stdio::inherit());
    inherit_ignored_sigpipe(&mut cmd);

    let status = cmd.status().map_err(|err| err.to_string())?;
    drop(tmp);
    exit_if_terminated_by_signal(status);
    Ok(status.code())
}

/// Asks whether to show `file` next, like upstream between files.
///
/// The prompt is written to standard output, and a single byte is read from standard input,
/// which is put into non-canonical mode without echo meanwhile if it is a terminal. Like
/// upstream, which exits once the pager has exited if a signal was caught, the line is not
/// ended if a signal was caught while waiting for the answer.
///
/// # Returns
///
/// Returns the byte that was read, or `None` if none could be read, e.g. at end of input or
/// because a signal was caught.
fn ask_next_file(file: &Path) -> Result<Option<u8>, String> {
    write_stdout(&framed(b"--More--(Next file: ", file, b")"))?;
    let answer = {
        let _mode = KeypressMode::new();
        read_byte_from_stdin()
    };
    if caught_signal().is_none() {
        write_stdout(b" \n")?;
    }
    Ok(answer)
}

/// Reads a single byte from standard input like `dd bs=1 count=1` in upstream.
///
/// Unlike the buffered [`io::stdin`], nothing past the byte is read from the descriptor, so
/// keys typed ahead or the rest of piped input are left for later prompts.
///
/// # Returns
///
/// Returns the byte that was read, or `None` if none could be read, e.g. at end of input or
/// because a signal was caught.
fn read_byte_from_stdin() -> Option<u8> {
    #[cfg(unix)]
    let stdin = io::stdin().as_fd().try_clone_to_owned();
    #[cfg(windows)]
    let stdin = io::stdin().as_handle().try_clone_to_owned();

    let mut byte = [0u8];
    match AbortOnSignal::new(File::from(stdin.ok()?)).read(&mut byte) {
        Ok(1) => Some(byte[0]),
        _ => None,
    }
}

/// Returns the name of `file` between `prefix` and `suffix`.
fn framed(prefix: &[u8], file: &Path, suffix: &[u8]) -> Vec<u8> {
    let mut text = prefix.to_vec();
    text.extend_from_slice(file.as_os_str().as_encoded_bytes());
    text.extend_from_slice(suffix);
    text
}

/// Writes `bytes` to stdout and flushes it, so that it is shown before the pager starts.
fn write_stdout(bytes: &[u8]) -> Result<(), String> {
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(bytes)
        .and_then(|()| stdout.flush())
        .map_err(|err| IoErrorNoCode::new(err).to_string())
}

/// Keeps the terminal on standard input in non-canonical mode without echo, like `stty cbreak
/// -echo` in upstream, until it is dropped.
///
/// Nothing is changed if standard input is not a terminal, or on non-Unix platforms.
struct KeypressMode {
    /// The terminal attributes to restore, if they were changed
    #[cfg(unix)]
    saved: Option<libc::termios>,
}

impl KeypressMode {
    /// Puts the terminal into non-canonical mode without echo.
    fn new() -> Self {
        #[cfg(unix)]
        {
            let mut saved = std::mem::MaybeUninit::<libc::termios>::uninit();
            // SAFETY: `saved` is a valid termios to store the attributes in.
            if unsafe { libc::tcgetattr(libc::STDIN_FILENO, saved.as_mut_ptr()) } != 0 {
                return Self { saved: None };
            }
            // SAFETY: tcgetattr() initialized the attributes since it succeeded.
            let saved = unsafe { saved.assume_init() };

            let mut keypress = saved;
            keypress.c_lflag &= !(libc::ICANON | libc::ECHO);
            keypress.c_cc[libc::VMIN] = 1;
            keypress.c_cc[libc::VTIME] = 0;
            // SAFETY: `keypress` is a valid termios.
            let changed =
                unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &keypress) } == 0;
            Self {
                saved: changed.then_some(saved),
            }
        }
        #[cfg(not(unix))]
        Self {}
    }
}

impl Drop for KeypressMode {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(saved) = &self.saved {
            // SAFETY: `saved` holds the valid attributes returned by tcgetattr().
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, saved) };
        }
    }
}

/// Print usage text to stdout.
fn print_usage(pager_program: &OsStr) {
    let pager = pager_program.to_string_lossy();
    println!(
        "Usage: xzmore [OPTION]... [FILE]...\n\
Display FILEs in a pager, using their uncompressed contents if they are\n\
compressed. If no FILE is specified, read from standard input.\n\n\
OPTIONs are the same as for '{pager}'.\n",
    );
}

/// Print version text to stdout.
fn print_version() {
    println!("{PROGRAM_NAME} (xz-rs) {}", env!("CARGO_PKG_VERSION"));
}

/// Decompresses `file` (`-` for stdin) into `output` like `xz --format=auto -cdfqQ` does,
/// reporting errors like it.
///
/// Data in an unknown format is copied unchanged, and if decompression fails, the data
/// decompressed before the error has been written. Reading and writing give up once a signal
/// has been caught.
fn decompress_builtin(file: &Path, output: impl Write) {
    // Like `xz -cdfqQ` that upstream runs, there is no memory usage limit. `--stdout` with
    // `--force` copies data in an unknown format unchanged, and `-qQ` hides warnings.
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
            Box::new(io::BufReader::with_capacity(
                DEFAULT_BUFFER_SIZE,
                AbortOnSignal::new(input),
            )) as Box<dyn io::Read>
        })
    };
    let result =
        input.and_then(|input| decompress_file(input, AbortOnSignal::new(output), &config));

    let cause = match result {
        Ok(_) => return,
        // Reading or writing has given up because a signal has been caught. Like upstream
        // `xz`, which is terminated by the signal, don't report the error that this causes.
        Err(_) if io_aborted() => return,
        Err(cause) => cause,
    };
    let diagnostic = Diagnostic::new(cause, "xz", (!is_stdin).then_some(file));
    if let Some(message) = format_diagnostic_for_stderr(config.quiet, &diagnostic) {
        eprintln!("{message}");
    }
}
