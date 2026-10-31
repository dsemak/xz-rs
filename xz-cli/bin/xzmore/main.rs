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

use xz_cli::{
    caught_signal, exit_if_signaled, exit_if_terminated_by_signal, inherit_ignored_sigpipe,
    install_signal_handlers, restore_default_sigpipe, script_write_stdout, shell_exit_status,
    xz_command, AbortOnSignal, IoErrorNoCode,
};

/// The name in the version line, which like upstream doesn't depend on the name the program
/// was invoked as, and the name of the program in messages if `argv[0]` is missing or empty.
const PROGRAM_NAME: &str = "xzmore";

/// The shell that runs the pager command.
#[cfg(unix)]
const SHELL: &str = "sh";
#[cfg(windows)]
const SHELL: &str = "cmd";

mod opts;

/// Runs `xzmore`, which also runs as `lzmore`, the names that upstream
/// installs as links to it.
pub(crate) fn main() {
    let argv0 = env::args_os().next().unwrap_or_default();
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let parsed = opts::parse_args(&argv0, &args);
    let name = parsed.program_name.to_string_lossy();

    if parsed.show_help || parsed.show_version {
        // Like the shell running the upstream script, which handles these options before
        // it sets its traps, be terminated by `SIGPIPE` if standard output is a closed pipe.
        restore_default_sigpipe();
    }
    if parsed.show_help {
        process::exit(print_usage(&name));
    }
    if parsed.show_version {
        process::exit(print_version());
    }
    if parsed.files.is_empty() && io::stdin().is_terminal() {
        // Like upstream, don't wait for input typed on a terminal, but show how to use it.
        // Upstream exits with status 1 even if `printf` fails, since its trap of `SIGPIPE`
        // turns that signal into an exit too. The usage is printed before the handlers are
        // installed, while the Rust runtime ignores `SIGPIPE`, so that a closed pipe makes
        // the write fail like other errors.
        let _ = print_usage(&name);
        process::exit(1);
    }

    if install_signal_handlers().is_err() {
        eprintln!("{name}: Cannot establish signal handlers");
        process::exit(2);
    }

    match run(&parsed) {
        Ok(code) => {
            // Like upstream, which handles a signal only once the pager has exited, a SIGINT
            // is left to the pager (less ignores it): it ends this process only if it
            // terminated the pager too, and otherwise no further files are shown. A signal
            // that is caught otherwise terminates this process now.
            if caught_signal() != Some(libc::SIGINT) {
                exit_if_signaled();
            }
            process::exit(code);
        }
        Err(err) => {
            exit_if_signaled();
            eprintln!("{name}: {err}");
            process::exit(2);
        }
    }
}

/// Execute the `xzmore` command.
///
/// # Returns
///
/// Returns the exit code to use. This process is terminated by the signal that terminated a
/// pager.
fn run(parsed: &opts::ParsedArgs) -> Result<i32, String> {
    if parsed.files.is_empty() {
        return page(parsed, None);
    }

    page_files(parsed, &parsed.files)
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
/// on the pagers.
fn page_files(parsed: &opts::ParsedArgs, files: &[PathBuf]) -> Result<i32, String> {
    let name = parsed.program_name.to_string_lossy();
    let ask = io::stdout().is_terminal();
    let mut first = true;

    for file in files {
        // Upstream skips the file if the shell cannot open it for reading.
        if let Err(err) = File::open(file) {
            eprintln!("{name}: {}: {}", file.display(), IoErrorNoCode::new(err));
            continue;
        }

        let answer = if first { None } else { ask_next_file(file)? };
        if caught_signal().is_some() {
            return Ok(0);
        }
        match answer {
            Some(b'e' | b'q') => return Ok(0),
            Some(b's') => {}
            _ => {
                write_stdout(&framed(b"------> ", file, b" <------\n"))?;
                if let Err(err) = page(parsed, Some(file)) {
                    eprintln!("{name}: {err}");
                }
                // Like upstream, which handles a signal once the pager has exited, don't
                // show further files.
                if caught_signal().is_some() {
                    return Ok(0);
                }
            }
        }

        if ask {
            first = false;
        }
    }

    Ok(0)
}

/// Shows the decompressed contents of `file`, or of standard input if it is `None`, in the
/// pager.
///
/// Like the `xz -cdfqQ | eval "$PAGER"` pipeline of upstream, the output of [`xz_command`] is
/// piped into the pager, which shows the data as it is decompressed. The pager is run as a
/// shell command (see [`shell_command`]), so that `PAGER` may hold arguments. Like the shell
/// does, the pager is run even if `xz` cannot be started, which is reported, and the exit
/// status of `xz` is ignored. If the shell itself cannot be started, the error is reported
/// with the name of the shell.
///
/// # Returns
///
/// Returns the exit code of the pager like the shell reports it. This process is terminated
/// by the signal that terminated the pager.
fn page(parsed: &opts::ParsedArgs, file: Option<&Path>) -> Result<i32, String> {
    let name = parsed.program_name.to_string_lossy();
    let mut xz = xz_command();
    xz.args(["--format=auto", "-cdfqQ"]);
    if let Some(file) = file {
        xz.arg("--").arg(file);
    }
    xz.stdout(Stdio::piped());
    inherit_ignored_sigpipe(&mut xz);
    let mut xz = match xz.spawn() {
        Ok(child) => Some(child),
        Err(err) => {
            eprintln!(
                "{name}: {}: {}",
                xz.get_program().to_string_lossy(),
                IoErrorNoCode::new(err)
            );
            None
        }
    };

    let input = xz
        .as_mut()
        .and_then(|child| child.stdout.take())
        .map_or_else(Stdio::null, Stdio::from);
    let mut pager = shell_command(&parsed.pager_command);
    pager.stdin(input);
    pager.stdout(Stdio::inherit());
    pager.stderr(Stdio::inherit());
    inherit_ignored_sigpipe(&mut pager);
    let pager_child = pager.spawn();
    // Close the read end of the pipe that `pager` holds, so that `xz` isn't left blocked
    // writing to it if the pager exits early or cannot be started.
    drop(pager);
    let status = pager_child.and_then(|mut child| child.wait());
    if let Some(mut xz) = xz {
        let _ = xz.wait();
    }

    let status = status.map_err(|err| format!("{SHELL}: {}", IoErrorNoCode::new(err)))?;
    // A shell that doesn't exec the last command of PAGER may report a signal that terminated
    // the pager as an exit code; caught_signal() still stops further files then.
    exit_if_terminated_by_signal(status);
    Ok(shell_exit_status(status).unwrap_or(2))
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

/// Print usage text to stdout, with `name` as the name of the program.
///
/// Returns the exit status of [`script_write_stdout`].
fn print_usage(name: &str) -> i32 {
    let usage = format!(
        "Usage: {name} [OPTION]... [FILE]...\n\
Like 'more', but operate on the uncompressed contents of xz compressed FILEs.\n",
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
