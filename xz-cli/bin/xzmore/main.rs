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
    caught_signal, decompress_like_xz_cdfqq, exit_if_signaled, exit_if_terminated_by_signal,
    inherit_ignored_sigpipe, install_signal_handlers, AbortOnSignal, IoErrorNoCode,
};

const PROGRAM_NAME: &str = "xzmore";

/// The shell that runs the pager command.
#[cfg(unix)]
const SHELL: &str = "sh";
#[cfg(windows)]
const SHELL: &str = "cmd";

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
        print_usage();
        return Ok(Some(0));
    }

    if parsed.show_version {
        print_version();
        return Ok(Some(0));
    }

    if parsed.files.is_empty() {
        return page(&parsed, Path::new("-"));
    }

    page_files(&parsed, &parsed.files)
}

/// Shows each of `files` in a pager of its own like the upstream script.
///
/// A file that cannot be opened is reported and skipped. Each other file is shown after a
/// `------> FILE <------` header. If standard output is a terminal, the user is asked before
/// each file but the first whether to show it: `s` skips the file, and `e` or `q` ends the
/// program. If a file cannot be shown, e.g. because the pager cannot be started, this is
/// reported and the next file is shown.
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
                match page(parsed, file) {
                    Ok(Some(_)) => {}
                    Ok(None) => return Ok(None),
                    Err(err) => eprintln!("{PROGRAM_NAME}: {err}"),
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
/// Like the `xz -cdfqQ | eval "$PAGER"` pipeline of upstream, the file is decompressed (see
/// [`decompress_like_xz_cdfqq`]) into a temporary file that the pager reads as its standard
/// input, and the pager is run as a shell command (see [`shell_command`]), so that `PAGER`
/// may hold arguments. If the shell itself cannot be started, the error is reported with the
/// name of the shell.
///
/// # Returns
///
/// Returns the exit code of the pager, or `None` if a signal was caught before it was
/// started. This process is terminated by the signal that terminated the pager, once the
/// temporary file has been removed.
fn page(parsed: &opts::ParsedArgs, file: &Path) -> Result<Option<i32>, String> {
    let tmp = NamedTempFile::new().map_err(|err| err.to_string())?;
    // Like upstream, which doesn't check the exit status of `xz`, show whatever has been
    // decompressed even if decompression fails.
    let _ = decompress_like_xz_cdfqq(file, tmp.as_file());

    // Don't start the pager if a signal was caught while decompressing.
    if caught_signal().is_some() {
        return Ok(None);
    }

    let input = tmp.reopen().map_err(|err| err.to_string())?;
    let mut cmd = shell_command(&parsed.pager_command);
    cmd.stdin(Stdio::from(input));
    cmd.stdout(Stdio::inherit());
    cmd.stderr(Stdio::inherit());
    inherit_ignored_sigpipe(&mut cmd);

    let status = cmd
        .status()
        .map_err(|err| format!("{SHELL}: {}", IoErrorNoCode::new(err)))?;
    drop(tmp);
    // A shell that doesn't exec the last command of PAGER may report a signal that terminated
    // the pager as an exit code; caught_signal() still stops further files then.
    exit_if_terminated_by_signal(status);
    Ok(status.code())
}

/// Returns a command that runs `command` with the shell, like `eval` in upstream.
fn shell_command(command: &OsStr) -> Command {
    let mut cmd = Command::new(SHELL);
    #[cfg(unix)]
    cmd.arg("-c").arg(command);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // cmd.exe parses the rest of its command line itself, so it is passed unquoted.
        cmd.arg("/C").raw_arg(command);
    }
    cmd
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
fn print_usage() {
    println!(
        "Usage: xzmore [OPTION]... [FILE]...\n\
Like 'more', but operate on the uncompressed contents of xz compressed FILEs.",
    );
}

/// Print version text to stdout.
fn print_version() {
    println!("{PROGRAM_NAME} (xz-rs) {}", env!("CARGO_PKG_VERSION"));
}
