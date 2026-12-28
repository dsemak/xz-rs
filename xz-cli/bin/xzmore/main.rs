//! XZ-compressed file pager utility.
//!
//! Shows each file in a pager (`more` by default), decompressing it on the fly.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, IsTerminal, Read};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(windows)]
use std::os::windows::io::AsHandle;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};

use xz_cli::{
    caught_signal, inherit_ignored_sigpipe, print_script_write_error, restore_default_sigpipe,
    script_write_stdout, shell_exit_status, trap_signals, write_stdout, xz_command, AbortOnSignal,
    IoErrorNoCode,
};

/// Name in the version line (independent of `argv[0]`), and in messages when `argv[0]` is
/// missing or empty.
const PROGRAM_NAME: &str = "xzmore";

/// The shell that runs the pager command.
#[cfg(unix)]
const SHELL: &str = "sh";
#[cfg(windows)]
const SHELL: &str = "cmd";

/// Signals trapped by number, as the upstream script does with `trap ... 0 2 3 5 10 13 15`:
/// `SIGINT`, `SIGQUIT`, `SIGTRAP`, `SIGBUS` (`SIGUSR1` on Linux), `SIGPIPE` and `SIGTERM`.
const TRAPPED_SIGNALS: [libc::c_int; 6] = [2, 3, 5, 10, 13, 15];

mod opts;

/// Runs `xzmore`, also when invoked as `lzmore`.
pub(crate) fn main() {
    let argv0 = env::args_os().next().unwrap_or_default();
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let parsed = opts::parse_args(&argv0, &args);
    let path = parsed.program_path.to_string_lossy();

    if parsed.show_help || parsed.show_version {
        // These options are handled before any traps are set, so a closed stdout pipe kills
        // the process with `SIGPIPE`.
        restore_default_sigpipe();
    }
    if parsed.show_help {
        process::exit(print_usage(&parsed));
    }
    if parsed.show_version {
        process::exit(print_version(&parsed));
    }
    if parsed.files.is_empty() && io::stdin().is_terminal() {
        // Don't wait for input typed on a terminal; print the usage and exit with 1. The
        // script traps `SIGPIPE`, so a closed pipe is just a failed `printf`; here `SIGPIPE`
        // is still ignored by the Rust runtime, which gives the same reported write error.
        if let Err(err) = write_stdout(usage(&parsed).as_bytes()) {
            print_script_write_error(&parsed.program_path, "printf", err);
        }
        process::exit(1);
    }

    // Saved like `stty -g` to be restored if a trapped signal ends the program.
    let terminal = TerminalSettings::save();
    if trap_signals(&TRAPPED_SIGNALS).is_err() {
        eprintln!("{path}: Cannot establish signal handlers");
        process::exit(2);
    }

    let result = run(&parsed);
    // A trapped signal is handled once the pager exits, so no further files were shown. The
    // exit status is that of restoring the terminal (as `stty` in the trap), which fails if
    // stdin is not a terminal. Untrapped signals terminate the process at once.
    if caught_signal().is_some() {
        process::exit(if terminal.restore() { 0 } else { 1 });
    }
    match result {
        Ok(code) => process::exit(code),
        Err(err) => {
            eprintln!("{path}: {err}");
            process::exit(2);
        }
    }
}

/// Pages the files, or stdin if there are none.
///
/// # Returns
///
/// The exit code, which is ignored if a signal has been caught.
fn run(parsed: &opts::ParsedArgs) -> Result<i32, String> {
    if parsed.files.is_empty() {
        return page(parsed, None);
    }

    page_files(parsed, &parsed.files)
}

/// Shows each of `files` in its own pager, after a `------> FILE <------` header.
///
/// Unreadable files and pager failures are reported and skipped. When stdout is a terminal,
/// the user is asked before every file but the first: `s` skips it, `e` or `q` quits.
///
/// # Returns
///
/// Always `0`: the exit status depends neither on the files nor on the pagers. Returns early
/// once a signal has been caught.
fn page_files(parsed: &opts::ParsedArgs, files: &[PathBuf]) -> Result<i32, String> {
    let path = parsed.program_path.to_string_lossy();
    let ask = io::stdout().is_terminal();
    let mut first = true;

    for file in files {
        // Skip files that cannot be opened for reading.
        if let Err(err) = File::open(file) {
            eprintln!("{path}: {}: {}", file.display(), IoErrorNoCode::new(err));
            continue;
        }

        let answer = if first {
            None
        } else {
            ask_next_file(&parsed.program_path, file)
        };
        if caught_signal().is_some() {
            return Ok(0);
        }
        match answer {
            Some(b'e' | b'q') => return Ok(0),
            Some(b's') => {}
            _ => {
                write_shell_output(
                    &parsed.program_path,
                    "printf",
                    &framed(b"------> ", file, b" <------\n"),
                );
                if caught_signal().is_some() {
                    return Ok(0);
                }
                if let Err(err) = page(parsed, Some(file)) {
                    eprintln!("{path}: {err}");
                }
                // A signal caught while paging stops before the next file.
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

/// Pages the decompressed `file`, or stdin if `None`: `xz -cdfqQ | eval "$PAGER"`.
///
/// The pager runs through the shell (see [`shell_command`]) so `PAGER` may hold arguments.
/// As in a shell pipeline, the pager runs even if `xz` fails to start, and the exit status
/// of `xz` is ignored. Errors are prefixed with the program path (`$0`).
///
/// # Returns
///
/// The pager's exit code as the shell reports it, including death by a signal.
///
/// # Errors
///
/// Returns a message if the shell cannot be started or waited for.
fn page(parsed: &opts::ParsedArgs, file: Option<&Path>) -> Result<i32, String> {
    let path = parsed.program_path.to_string_lossy();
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
                "{path}: {}: {}",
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
    let mut pager = shell_command(&parsed.pager_command, &parsed.program_path);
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
        // Only reap `xz`: its status is ignored, as in a shell pipeline.
        let _ = xz.wait();
    }

    let status = status.map_err(|err| format!("{SHELL}: {}", IoErrorNoCode::new(err)))?;
    Ok(shell_exit_status(status).unwrap_or(2))
}

/// Returns a command that runs `command` through the shell, like `eval`.
///
/// On Unix, `script_path` becomes the shell's `$0`, so its messages read like those of the
/// script, e.g. `/usr/bin/xzmore: nopager: command not found`.
#[cfg_attr(windows, allow(unused_variables))]
fn shell_command(command: &OsStr, script_path: &OsStr) -> Command {
    let mut cmd = Command::new(SHELL);
    #[cfg(unix)]
    cmd.arg("-c").arg(command).arg(script_path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // cmd.exe parses the rest of its command line itself, so it is passed unquoted.
        cmd.arg("/C").raw_arg(command);
    }
    cmd
}

/// Prompts whether to show `file` next and reads a single keypress from stdin.
///
/// A terminal on stdin is switched to non-canonical, no-echo mode while reading. Nothing more
/// is done once a signal has been caught. Write errors are reported with `program_path`.
///
/// # Returns
///
/// The byte read, or `None` at end of input or after a signal.
fn ask_next_file(program_path: &OsStr, file: &Path) -> Option<u8> {
    write_shell_output(
        program_path,
        "printf",
        &framed(b"--More--(Next file: ", file, b")"),
    );
    if caught_signal().is_some() {
        return None;
    }
    let answer = {
        let _mode = KeypressMode::new();
        read_byte_from_stdin()
    };
    if caught_signal().is_none() {
        write_shell_output(program_path, "echo", b" \n");
    }
    answer
}

/// Reads exactly one byte from stdin, like `dd bs=1 count=1`.
///
/// Bypasses the buffered [`io::stdin`] so that type-ahead or the rest of piped input is left
/// for later prompts.
///
/// # Returns
///
/// The byte read, or `None` at end of input, on error or after a signal.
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

/// Writes `bytes` to stdout unbuffered so they appear before the pager starts.
///
/// A failure is reported as the shell builtin `command` (`printf` or `echo`) would report it,
/// with `program_path` as `$0`. `SIGPIPE` is trapped or ignored, so this covers closed pipes.
fn write_shell_output(program_path: &OsStr, command: &str, bytes: &[u8]) {
    if let Err(err) = write_stdout(bytes) {
        print_script_write_error(program_path, command, err);
    }
}

/// Terminal settings of stdin, saved for restoring like `stty -g`.
struct TerminalSettings {
    /// The saved settings, if standard input is a terminal
    #[cfg(unix)]
    saved: Option<libc::termios>,
}

impl TerminalSettings {
    /// Saves the settings of the terminal on standard input, if it is one.
    fn save() -> Self {
        #[cfg(unix)]
        {
            let mut saved = std::mem::MaybeUninit::<libc::termios>::uninit();
            // SAFETY: `saved` is a valid termios to store the attributes in.
            let got = unsafe { libc::tcgetattr(libc::STDIN_FILENO, saved.as_mut_ptr()) } == 0;
            Self {
                // SAFETY: tcgetattr() initialized the attributes if it succeeded.
                saved: got.then(|| unsafe { saved.assume_init() }),
            }
        }
        #[cfg(not(unix))]
        Self {}
    }

    /// Restores the saved settings immediately.
    ///
    /// Returns `false` if stdin is not a terminal, restoring fails, or on non-Unix platforms.
    fn restore(&self) -> bool {
        #[cfg(unix)]
        {
            self.saved.as_ref().is_some_and(|saved| {
                // SAFETY: `saved` holds the valid attributes returned by tcgetattr().
                unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, saved) == 0 }
            })
        }
        #[cfg(not(unix))]
        false
    }
}

/// Keeps the stdin terminal in non-canonical, no-echo mode (`stty cbreak -echo`) until dropped.
///
/// Does nothing if stdin is not a terminal, or on non-Unix platforms.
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

/// Returns the usage text.
///
/// The `Report bugs to` line is left out on purpose, as in `xz --help`.
fn usage(parsed: &opts::ParsedArgs) -> String {
    let name = parsed.program_name.to_string_lossy();
    format!(
        "Usage: {name} [OPTION]... [FILE]...\n\
Like 'more', but operate on the uncompressed contents of xz compressed FILEs.\n\n",
    )
}

/// Prints the usage text.
///
/// Returns the exit status of [`script_write_stdout`].
fn print_usage(parsed: &opts::ParsedArgs) -> i32 {
    script_write_stdout(&parsed.program_path, usage(parsed).as_bytes())
}

/// Prints the version text.
///
/// Like `xz --version`, it names xz-rs rather than XZ Utils on purpose.
///
/// Returns the exit status of [`script_write_stdout`].
fn print_version(parsed: &opts::ParsedArgs) -> i32 {
    let version = format!("{PROGRAM_NAME} (xz-rs) {}\n", env!("CARGO_PKG_VERSION"));
    script_write_stdout(&parsed.program_path, version.as_bytes())
}
