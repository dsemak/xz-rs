//! Comparison of possibly compressed files, shared by `xzdiff` and `xzcmp`.
//!
//! Like the upstream `xzdiff` script, which is installed as `xzcmp` too, compressed files are
//! decompressed into pipes that `diff` or `cmp` reads, so that it reports the files by the
//! same names as with upstream: when one file is compressed, it is read from standard input
//! (`-`), and when both are, the first one is read from `/dev/fd/5` and the second one from
//! standard input. Which files are compressed is decided from their names alone.

use std::ffi::{OsStr, OsString};
#[cfg(not(unix))]
use std::fs::File;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::{self, JoinHandle};

use xz_cli::{
    decompress_file, format_diagnostic_for_stderr, inherit_ignored_sigpipe, io_aborted, open_input,
    open_input_file, shell_exit_status, AbortOnSignal, CliConfig, Diagnostic, DiagnosticCause,
    Error, IoErrorNoCode, OperationMode, Severity, DEFAULT_BUFFER_SIZE,
};

/// Environment variables of compressors that upstream unsets so that they don't affect the
/// decompressors it runs.
const UNSET_ENV_VARS: &[&str] = &["GZIP", "BZIP", "BZIP2", "LZOP"];

/// Operand that stands for standard input.
const STDIN_OPERAND: &str = "-";

/// File descriptor from which the comparison program reads the first file when both files
/// are decompressed.
#[cfg(unix)]
const FIRST_FILE_FD: std::os::fd::RawFd = 5;

/// Name by which the comparison program opens [`FIRST_FILE_FD`].
#[cfg(unix)]
const FIRST_FILE_FD_PATH: &str = "/dev/fd/5";

/// Exit status for errors.
const EXIT_ERROR: i32 = 2;

/// How often to check whether the decompression threads have finished once the comparison
/// program has exited or a signal has been caught.
#[cfg(unix)]
const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);

/// Makes writing to a closed pipe fail with a broken pipe error instead of raising `SIGPIPE`,
/// undoing [`xz_cli::install_signal_handlers`] for it.
///
/// The decompressors that write to the pipes run in this process. When the comparison
/// program exits before reading all of their output (e.g. `cmp` at the first difference),
/// upstream `xz` is terminated by `SIGPIPE`, which isn't an error, so it must not abort this
/// process like a signal from outside does. Child processes still get the default action of
/// `SIGPIPE`, unless the parent process has left it ignored.
///
/// A `SIGPIPE` sent to this process from outside is ignored as well.
///
/// Does nothing on non-Unix platforms.
pub fn ignore_sigpipe() {
    // SAFETY: SIG_IGN is a valid action for SIGPIPE. signal() fails only for an invalid
    // signal number.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

/// Restores the default action of `SIGCHLD` if the parent process has left it ignored.
///
/// With `SIGCHLD` ignored, the kernel reaps child processes as soon as they exit, so their
/// exit statuses are lost and their process IDs can be reused while this process still
/// refers to them. A shell, like the one that runs the upstream script, waits for its child
/// processes regardless.
///
/// Does nothing on non-Unix platforms.
pub fn restore_default_sigchld() {
    // SAFETY: SIG_DFL is a valid action for SIGCHLD. signal() fails only for an invalid
    // signal number.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
    }
}

/// Compares the (decompressed) contents of the operands with `compare_program` (`diff` or
/// `cmp`), passing `compare_args` to it.
///
/// With a single operand, it is compared to the file whose name is that of the operand with
/// the compression suffix removed.
///
/// # Returns
///
/// Returns the exit status of the comparison program like a shell reports it, or `2` if an
/// operand cannot be read, the operands are invalid or decompression fails. Errors are
/// reported to stderr, prefixed with `program_name`.
pub fn run(
    program_name: &str,
    compare_program: &OsStr,
    compare_args: &[OsString],
    operands: &[PathBuf],
) -> i32 {
    // Like upstream, check that the files can be read before doing anything else.
    for file in operands {
        if file.as_os_str() == STDIN_OPERAND {
            continue;
        }
        if let Err(err) = check_readable(file) {
            eprintln!(
                "{program_name}: {}: {}",
                file.display(),
                IoErrorNoCode::new(err)
            );
            return EXIT_ERROR;
        }
    }

    let invocation = match operands {
        [file] => {
            let Some(decompressor) = decompressor_for(file.as_os_str()) else {
                eprintln!(
                    "{program_name}: {}: Unknown compressed file name suffix",
                    file.display()
                );
                return EXIT_ERROR;
            };
            // Like upstream, which runs `xz -cd` here, data in an unknown format isn't
            // passed through: the file name claims that it is compressed.
            Invocation::piped(
                [STDIN_OPERAND.into(), uncompressed_name(file.as_os_str())],
                Feed::new(file, decompressor, false),
            )
        }
        [file1, file2] => {
            let feed1 = Feed::for_operand(file1);
            let feed2 = Feed::for_operand(file2);
            match (feed1, feed2) {
                // Standard input can be read only once.
                (Some(feed1), Some(_))
                    if file1.as_os_str() == STDIN_OPERAND && file2.as_os_str() == STDIN_OPERAND =>
                {
                    Invocation::piped([STDIN_OPERAND.into(), STDIN_OPERAND.into()], feed1)
                }
                // Unlike upstream, which runs the decompressor of the second file with
                // `</dev/null`, `FILE -` compares to the decompressed standard input, like
                // `- FILE` and `diff` do, instead of to empty input.
                (Some(feed1), Some(feed2)) => {
                    return compare_both_decompressed(
                        program_name,
                        compare_program,
                        compare_args,
                        feed1,
                        feed2,
                    );
                }
                (Some(feed1), None) => {
                    Invocation::piped([STDIN_OPERAND.into(), file2.into()], feed1)
                }
                (None, Some(feed2)) => {
                    Invocation::piped([file1.into(), STDIN_OPERAND.into()], feed2)
                }
                (None, None) => Invocation::plain([file1.into(), file2.into()]),
            }
        }
        _ => {
            eprintln!(
                "{program_name}: Invalid number of operands; try '{program_name} --help' for help"
            );
            return EXIT_ERROR;
        }
    };

    execute(program_name, compare_program, compare_args, invocation)
}

/// Checks that `file` can be opened for reading, like `<"$file"` in upstream does.
///
/// On Unix, `file` is opened without blocking, so that a FIFO without a writer doesn't keep
/// a signal from stopping the process: like [`OpenOptions::open`], a blocking open
/// would be restarted after the signal handler returns. `O_NOCTTY` keeps a terminal from
/// becoming the controlling terminal.
fn check_readable(file: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    options.open(file).map(drop)
}

/// Compares two files that are both decompressed.
///
/// The comparison program reads the first file from `/dev/fd/5` and the second one from
/// standard input, like upstream does on systems that support `/dev/fd`.
#[cfg(unix)]
fn compare_both_decompressed(
    program_name: &str,
    compare_program: &OsStr,
    compare_args: &[OsString],
    feed1: Feed<'_>,
    feed2: Feed<'_>,
) -> i32 {
    let invocation = Invocation {
        files: [FIRST_FILE_FD_PATH.into(), STDIN_OPERAND.into()],
        stdin: Some(feed2),
        first_file_fd: Some(feed1),
    };
    execute(program_name, compare_program, compare_args, invocation)
}

/// Compares two files that are both decompressed.
///
/// Like upstream does on systems that don't support `/dev/fd`, the second file is
/// decompressed into a temporary directory first, and the comparison program reads the first
/// file from standard input.
#[cfg(not(unix))]
fn compare_both_decompressed(
    program_name: &str,
    compare_program: &OsStr,
    compare_args: &[OsString],
    feed1: Feed<'_>,
    feed2: Feed<'_>,
) -> i32 {
    let dir = match tempfile::Builder::new()
        .prefix(&format!("{program_name}."))
        .tempdir()
    {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("{program_name}: {}", IoErrorNoCode::new(err));
            return EXIT_ERROR;
        }
    };

    let path = dir
        .path()
        .join(temporary_file_name(feed2.file, program_name));
    let output = match File::create(&path) {
        Ok(output) => output,
        Err(err) => {
            eprintln!(
                "{program_name}: {}: {}",
                path.display(),
                IoErrorNoCode::new(err)
            );
            return EXIT_ERROR;
        }
    };
    if feed2.decompress_into(program_name, output) != 0 {
        return EXIT_ERROR;
    }

    let status = execute(
        program_name,
        compare_program,
        compare_args,
        Invocation::piped([STDIN_OPERAND.into(), path.into()], feed1),
    );

    match dir.close() {
        Ok(()) => status,
        Err(err) => {
            eprintln!("{program_name}: {}", IoErrorNoCode::new(err));
            EXIT_ERROR
        }
    }
}

/// How the comparison program is run.
struct Invocation<'a> {
    /// File operands of the comparison program.
    files: [OsString; 2],
    /// File whose decompressed contents are piped to standard input of the comparison
    /// program. If `None`, it inherits standard input.
    stdin: Option<Feed<'a>>,
    /// File whose decompressed contents the comparison program reads from
    /// [`FIRST_FILE_FD`].
    #[cfg(unix)]
    first_file_fd: Option<Feed<'a>>,
}

impl<'a> Invocation<'a> {
    /// Compares `files` without decompressing anything.
    fn plain(files: [OsString; 2]) -> Self {
        Self {
            files,
            stdin: None,
            #[cfg(unix)]
            first_file_fd: None,
        }
    }

    /// Compares `files`, one of which is `-`, which stands for the decompressed contents of
    /// `stdin`.
    fn piped(files: [OsString; 2], stdin: Feed<'a>) -> Self {
        Self {
            stdin: Some(stdin),
            ..Self::plain(files)
        }
    }
}

/// Runs the comparison program as described by `invocation`, decompressing the files that
/// it reads from pipes at the same time.
///
/// Once a signal has been caught, the comparison program and the decompressors are stopped
/// (see [`abandon`]).
///
/// Returns the exit status of the comparison program like a shell reports it, or `2` if
/// decompression failed.
fn execute(
    program_name: &str,
    compare_program: &OsStr,
    compare_args: &[OsString],
    invocation: Invocation<'_>,
) -> i32 {
    let mut command = Command::new(compare_program);
    command
        .args(compare_args)
        .arg("--")
        .args(&invocation.files)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    prepare_child(&mut command);

    let mut feeders = Vec::with_capacity(2);
    let mut child = start(program_name, command, invocation, &mut feeders);

    #[cfg(unix)]
    {
        if let Ok(child) = &child {
            wait_for_exit(child);
        }
        for feeder in &feeders {
            feeder.wait_for_exit();
        }
        if let Some(sig) = xz_cli::caught_signal() {
            abandon(sig, child.as_ref().ok(), &feeders);
        }
    }

    let status = match &mut child {
        Ok(child) => wait(program_name, child),
        Err(status) => *status,
    };

    // Wait for all decompressors, not only until the first one that failed, also if the
    // comparison program could not be started.
    let statuses: Vec<i32> = feeders
        .into_iter()
        .map(|feeder| feeder.wait(program_name))
        .collect();

    if statuses.into_iter().all(is_success_or_sigpipe) {
        status
    } else {
        EXIT_ERROR
    }
}

/// Starts decompressing the files of `invocation` into pipes, and then the comparison program
/// of `command`, which reads from them.
///
/// The decompressors that have been started are added to `feeders`, also if starting another
/// one or the comparison program fails.
///
/// # Errors
///
/// Returns the exit status that a shell reports if the comparison program cannot be run, or
/// `2` if a decompressor cannot be started. The error has been reported.
fn start(
    program_name: &str,
    mut command: Command,
    invocation: Invocation<'_>,
    feeders: &mut Vec<Feeder>,
) -> Result<Child, i32> {
    // Start decompressing the first file first, like upstream.
    #[cfg(unix)]
    let first_file_fd = match invocation.first_file_fd {
        Some(feed) => {
            let (reader, feeder) = feed.start(program_name)?;
            feeders.push(feeder);
            let fd = std::os::fd::OwnedFd::from(reader);
            pass_as_first_file_fd(&mut command, &fd);
            Some(fd)
        }
        None => None,
    };

    match invocation.stdin {
        Some(feed) => {
            let (reader, feeder) = feed.start(program_name)?;
            feeders.push(feeder);
            command.stdin(reader);
        }
        None => {
            command.stdin(Stdio::inherit());
        }
    }

    let child = spawn(program_name, &mut command);
    // Close the read ends of the pipes in this process (which the early returns above do as
    // well), so that the decompressors aren't left blocked writing to them if the comparison
    // program exits early or couldn't be started.
    drop(command);
    #[cfg(unix)]
    drop(first_file_fd);
    child
}

/// Waits until `child` has exited, without reaping it, or until a signal has been caught.
///
/// Like with [`AbortOnSignal`], a signal that is caught right before the wait starts doesn't
/// end it. A signal that a decompression thread catches ends it once that thread has
/// finished (see [`Waiter`]).
#[cfg(unix)]
fn wait_for_exit(child: &Child) {
    let pid = libc::id_t::from(child.id());
    while xz_cli::caught_signal().is_none() {
        // SAFETY: an all-zero siginfo_t is a valid value to be overwritten.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid siginfo_t to store the result in. WNOWAIT leaves the child
        // to be reaped by `Child::wait()`.
        let waited =
            unsafe { libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT) }
                == 0;
        // The signal handlers don't use SA_RESTART, so a caught signal interrupts the wait.
        if waited || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return;
        }
    }
}

/// Stops comparing once the signal `sig` has been caught: like the signal does when it is
/// sent to the process group of the upstream script (e.g. by Ctrl-C), it terminates the
/// comparison program `child` and the external decompressors, and the decompression threads
/// give up.
///
/// A signal that one thread catches doesn't interrupt the reads and writes that the others
/// are blocked in, e.g. reading standard input from a terminal. So `sig` is sent to each
/// decompression thread, whose blocked read or write then fails because the handlers don't
/// use `SA_RESTART`, and [`AbortOnSignal`] gives up instead of retrying it. This is repeated
/// until the threads have finished, in case a thread wasn't blocked yet when it got the
/// signal.
#[cfg(unix)]
fn abandon(sig: i32, child: Option<&Child>, feeders: &[Feeder]) {
    use std::os::unix::thread::JoinHandleExt;

    let external = feeders.iter().filter_map(|feeder| match feeder {
        Feeder::Child(child) => Some(child),
        _ => None,
    });
    for child in child.into_iter().chain(external) {
        if let Ok(pid) = libc::pid_t::try_from(child.id()) {
            // SAFETY: kill() has no memory safety requirements. The child hasn't been reaped
            // yet, so its process ID cannot have been reused: `SIGCHLD` isn't ignored (see
            // [`restore_default_sigchld`]), so the kernel doesn't reap it automatically.
            unsafe { libc::kill(pid, sig) };
        }
    }

    loop {
        let mut running = false;
        for feeder in feeders {
            if let Feeder::Thread(handle) = feeder {
                if !handle.is_finished() {
                    running = true;
                    // SAFETY: the thread hasn't been joined, so its pthread_t is valid. A
                    // handler is installed for `sig`, since it has been caught.
                    unsafe { libc::pthread_kill(handle.as_pthread_t(), sig) };
                }
            }
        }
        if !running {
            break;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// The thread that runs [`execute`], which waits for the comparison program.
///
/// A signal that is sent to the process may be caught by a decompression thread instead of
/// that thread, which then stays blocked in [`wait_for_exit`]. If the comparison program is
/// itself waiting for the other decompression thread (e.g. one that reads standard input),
/// nothing would end that wait. So a decompression thread that finishes once a signal has
/// been caught sends it to this thread as well.
#[cfg(unix)]
struct Waiter(libc::pthread_t);

// SAFETY: a pthread_t identifies a thread of the process and can be used from any thread.
#[cfg(unix)]
unsafe impl Send for Waiter {}

#[cfg(unix)]
impl Waiter {
    /// Returns the calling thread, which must run [`execute`].
    fn current() -> Self {
        // SAFETY: pthread_self() has no requirements and cannot fail.
        Self(unsafe { libc::pthread_self() })
    }

    /// Sends the caught signal, if any, to the waiting thread, interrupting its wait.
    fn wake_if_signaled(&self) {
        if let Some(sig) = xz_cli::caught_signal() {
            // SAFETY: the waiting thread joins the decompression threads before it returns
            // from `execute`, so it is still running and its pthread_t is valid. A handler is
            // installed for `sig`, since it has been caught.
            unsafe { libc::pthread_kill(self.0, sig) };
        }
    }
}

/// Makes the child process of `command` read from `fd` as [`FIRST_FILE_FD`].
#[cfg(unix)]
fn pass_as_first_file_fd(command: &mut Command, fd: &std::os::fd::OwnedFd) {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;

    let fd = fd.as_raw_fd();
    // SAFETY: the closure only calls dup2() and fcntl(), which are async-signal-safe, so it
    // can be run in the child process between fork() and exec(). `fd` stays open in this
    // process until the child has been spawned.
    unsafe {
        command.pre_exec(move || {
            if fd == FIRST_FILE_FD {
                // dup2() would leave the close-on-exec flag set.
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags == -1 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1 {
                    return Err(io::Error::last_os_error());
                }
            } else if libc::dup2(fd, FIRST_FILE_FD) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Program that decompresses a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decompressor {
    /// Decompress in this process like `xz --format=auto -qQ`.
    Builtin,
    /// Run an external decompressor: its program and the arguments that precede the
    /// decompression options.
    External(&'static [&'static str]),
}

/// Selects the decompressor for the file `name` like upstream does, or returns `None` if
/// the name doesn't have a compression suffix that upstream recognizes.
///
/// Like the shell patterns of upstream, the suffixes are case-sensitive and may be preceded
/// by `-` instead of `.`.
fn decompressor_for(name: &OsStr) -> Option<Decompressor> {
    let name = name.as_encoded_bytes();
    let has_suffix = |suffix: &[u8]| ends_with_separated(name, suffix);

    if has_suffix(b"xz")
        || has_suffix(b"lzma")
        || has_suffix(b"lz")
        || name.ends_with(b".tlz")
        || name.ends_with(b".txz")
    {
        Some(Decompressor::Builtin)
    } else if has_suffix(b"bz2") || name.ends_with(b".tbz") || name.ends_with(b".tbz2") {
        Some(Decompressor::External(&["bzip2"]))
    } else if has_suffix(b"z")
        || has_suffix(b"Z")
        || name.ends_with(b"_z")
        || has_suffix(b"gz")
        || name.ends_with(b".taz")
        || name.ends_with(b".tgz")
    {
        Some(Decompressor::External(&["gzip"]))
    } else if has_suffix(b"lzo") || name.ends_with(b".tzo") {
        Some(Decompressor::External(&["lzop"]))
    } else if has_suffix(b"zst") || name.ends_with(b".tzst") {
        // zstd needs -q.
        Some(Decompressor::External(&["zstd", "-q"]))
    } else if has_suffix(b"lz4") {
        Some(Decompressor::External(&["lz4"]))
    } else {
        None
    }
}

/// Returns `true` if `name` ends with `suffix` preceded by `.` or `-`, like the shell
/// pattern `*[-.]suffix`.
fn ends_with_separated(name: &[u8], suffix: &[u8]) -> bool {
    name.len() > suffix.len()
        && name.ends_with(suffix)
        && matches!(name[name.len() - suffix.len() - 1], b'.' | b'-')
}

/// Returns the name of the file that a single compressed operand `name` is compared to.
///
/// Like upstream, the compression suffix is removed, and `.t*z` style suffixes are replaced
/// with `.tar`. If upstream cannot remove the suffix (e.g. from `foo_z`), the name is empty,
/// so the comparison program reports that the file doesn't exist.
fn uncompressed_name(name: &OsStr) -> OsString {
    let bytes = name.as_encoded_bytes();
    let len = bytes.len();

    let tar_stem_len = if len >= 4
        && bytes[len - 4..len - 2] == *b".t"
        && b"abglx".contains(&bytes[len - 2])
        && bytes[len - 1] == b'z'
    {
        Some(len - 2)
    } else if bytes.ends_with(b".tbz2") || bytes.ends_with(b".tzst") {
        Some(len - 3)
    } else if bytes.ends_with(b".tzo") {
        Some(len - 2)
    } else {
        None
    };

    if let Some(stem_len) = tar_stem_len {
        let mut tar = prefix_before_ascii(name, stem_len).to_os_string();
        tar.push("ar");
        return tar;
    }

    // Like `expr "X$1" : 'X\(.*\)[-.][abglmostxzZ24]*$'`: since the characters after the
    // separator cannot include another separator, only the last one can match.
    match bytes.iter().rposition(|&b| matches!(b, b'.' | b'-')) {
        Some(sep)
            if bytes[sep + 1..]
                .iter()
                .all(|b| b"abglmostxzZ24".contains(b)) =>
        {
            prefix_before_ascii(name, sep).to_os_string()
        }
        _ => OsString::new(),
    }
}

/// Returns the name of the temporary file into which the second of two compressed operands,
/// `name`, is decompressed when `/dev/fd` cannot be used.
///
/// Like upstream, this is the last component of `name` without the compression suffix, or
/// `program_name` if that is empty.
#[cfg(not(unix))]
fn temporary_file_name(name: &Path, program_name: &str) -> OsString {
    // Like `expr "/$2" : '.*/\(.*\)[-.][ablmotxz2]*$'`.
    let base = name.file_name().unwrap_or_default();
    let bytes = base.as_encoded_bytes();
    match bytes.iter().rposition(|&b| matches!(b, b'.' | b'-')) {
        Some(sep)
            if sep > 0
                && bytes[sep + 1..].iter().all(|b| b"ablmotxz2".contains(b))
                // expr fails for an empty result and for `0`.
                && &bytes[..sep] != b"0" =>
        {
            prefix_before_ascii(base, sep).to_os_string()
        }
        _ => OsString::from(program_name),
    }
}

/// Returns the first `len` bytes of `name`, which must be followed by an ASCII character.
///
/// # Panics
///
/// Panics if the byte at `len` is not an ASCII character.
fn prefix_before_ascii(name: &OsStr, len: usize) -> &OsStr {
    let bytes = name.as_encoded_bytes();
    assert!(bytes.get(len).is_some_and(u8::is_ascii));
    // SAFETY: the bytes come from `as_encoded_bytes()` and are split immediately before an
    // ASCII character, which is valid UTF-8.
    unsafe { OsStr::from_encoded_bytes_unchecked(&bytes[..len]) }
}

/// A file that is decompressed for the comparison program.
struct Feed<'a> {
    /// The file to decompress, `-` for standard input.
    file: &'a Path,
    /// The program that decompresses it.
    decompressor: Decompressor,
    /// Whether data in an unknown format is copied unchanged (`-f`).
    force: bool,
}

impl<'a> Feed<'a> {
    fn new(file: &'a Path, decompressor: Decompressor, force: bool) -> Self {
        Self {
            file,
            decompressor,
            force,
        }
    }

    /// Returns how `file`, one of two operands, is decompressed, or `None` if it is compared
    /// as is.
    ///
    /// Like upstream, standard input and files whose names have a compression suffix are
    /// decompressed, and data in an unknown format is copied unchanged.
    fn for_operand(file: &'a Path) -> Option<Self> {
        let decompressor = if file.as_os_str() == STDIN_OPERAND {
            Decompressor::Builtin
        } else {
            decompressor_for(file.as_os_str())?
        };
        Some(Self::new(file, decompressor, true))
    }

    /// Returns the decompression options for an external decompressor.
    fn options(&self) -> &'static str {
        if self.force {
            "-cdf"
        } else {
            "-cd"
        }
    }

    /// Returns the command that runs an external decompressor `argv`, writing to stdout.
    fn external_command(&self, argv: &[&str]) -> Command {
        let mut command = Command::new(argv[0]);
        command
            .args(&argv[1..])
            .arg(self.options())
            .arg("--")
            .arg(self.file)
            .stdin(Stdio::inherit())
            .stderr(Stdio::inherit());
        prepare_child(&mut command);
        command
    }

    /// Starts decompressing the file into a pipe.
    ///
    /// Returns the read end of the pipe and what writes to it.
    ///
    /// # Errors
    ///
    /// Returns exit status `2` if no pipe or thread can be created; the error has been
    /// reported.
    fn start(self, program_name: &str) -> Result<(io::PipeReader, Feeder), i32> {
        match self.decompressor {
            Decompressor::Builtin => {
                let (reader, writer) = pipe(program_name)?;
                let file = self.file.to_path_buf();
                let force = self.force;
                #[cfg(unix)]
                let waiter = Waiter::current();
                thread::Builder::new()
                    .spawn(move || {
                        let status = decompress_builtin(&file, writer, force);
                        #[cfg(unix)]
                        waiter.wake_if_signaled();
                        status
                    })
                    .map(|handle| (reader, Feeder::Thread(handle)))
                    .map_err(|err| {
                        eprintln!("{program_name}: {}", IoErrorNoCode::new(err));
                        EXIT_ERROR
                    })
            }
            Decompressor::External(argv) => {
                let (reader, writer) = pipe(program_name)?;
                let mut command = self.external_command(argv);
                command.stdout(writer);
                let feeder = match spawn(program_name, &mut command) {
                    Ok(child) => Feeder::Child(child),
                    // Like a shell, compare with empty input from the decompressor that
                    // could not be run.
                    Err(status) => Feeder::Failed(status),
                };
                // Close the write end of the pipe in this process, so that the comparison
                // program sees the end of the output once the decompressor exits.
                drop(command);
                Ok((reader, feeder))
            }
        }
    }

    /// Decompresses the file into `output`.
    ///
    /// Returns the exit status of the decompressor like a shell reports it.
    #[cfg(not(unix))]
    fn decompress_into(self, program_name: &str, output: File) -> i32 {
        match self.decompressor {
            Decompressor::Builtin => decompress_builtin(self.file, output, self.force),
            Decompressor::External(argv) => {
                let mut command = self.external_command(argv);
                command.stdout(output);
                match spawn(program_name, &mut command) {
                    Ok(mut child) => wait(program_name, &mut child),
                    Err(status) => status,
                }
            }
        }
    }
}

/// What decompresses a file into a pipe.
enum Feeder {
    /// A thread of this process, which returns the exit status of decompression.
    Thread(JoinHandle<i32>),
    /// An external decompressor.
    Child(Child),
    /// An external decompressor that could not be run, with the exit status that a shell
    /// reports for it.
    Failed(i32),
}

impl Feeder {
    /// Waits until decompression has finished, without collecting its exit status, or until
    /// a signal has been caught.
    #[cfg(unix)]
    fn wait_for_exit(&self) {
        match self {
            Feeder::Thread(handle) => {
                while !handle.is_finished() && xz_cli::caught_signal().is_none() {
                    thread::sleep(POLL_INTERVAL);
                }
            }
            Feeder::Child(child) => wait_for_exit(child),
            Feeder::Failed(_) => {}
        }
    }

    /// Waits for decompression to finish and returns its exit status like a shell reports
    /// it.
    fn wait(self, program_name: &str) -> i32 {
        match self {
            Feeder::Thread(handle) => handle
                .join()
                .unwrap_or_else(|payload| std::panic::resume_unwind(payload)),
            Feeder::Child(mut child) => wait(program_name, &mut child),
            Feeder::Failed(status) => status,
        }
    }
}

/// Creates a pipe, reporting failure.
///
/// # Errors
///
/// Returns exit status `2` if the pipe cannot be created; the error has been reported.
fn pipe(program_name: &str) -> Result<(io::PipeReader, io::PipeWriter), i32> {
    io::pipe().map_err(|err| {
        eprintln!("{program_name}: {}", IoErrorNoCode::new(err));
        EXIT_ERROR
    })
}

/// Prepares `command` to run like a command of the upstream script.
fn prepare_child(command: &mut Command) {
    for var in UNSET_ENV_VARS {
        command.env_remove(var);
    }
    inherit_ignored_sigpipe(command);
}

/// Starts `command`, reporting failure like a shell does.
///
/// # Errors
///
/// Returns the exit status a shell uses when it cannot run a command: `127` if the program
/// was not found and `126` otherwise.
fn spawn(program_name: &str, command: &mut Command) -> Result<Child, i32> {
    command.spawn().map_err(|err| {
        let program = command.get_program();
        let not_found = err.kind() == io::ErrorKind::NotFound;
        // Like a shell, report a program that isn't found in PATH differently from a path
        // that doesn't exist.
        if not_found && !program.as_encoded_bytes().contains(&b'/') {
            eprintln!(
                "{program_name}: {}: command not found",
                program.to_string_lossy()
            );
        } else {
            eprintln!(
                "{program_name}: {}: {}",
                program.to_string_lossy(),
                IoErrorNoCode::new(err)
            );
        }
        if not_found {
            127
        } else {
            126
        }
    })
}

/// Waits for `child` to exit and returns its exit status like a shell reports it.
fn wait(program_name: &str, child: &mut Child) -> i32 {
    match child.wait() {
        Ok(status) => shell_exit_status(status).unwrap_or(EXIT_ERROR),
        Err(err) => {
            eprintln!("{program_name}: {}", IoErrorNoCode::new(err));
            EXIT_ERROR
        }
    }
}

/// Returns `true` if a decompressor with exit status `status` succeeded, or was terminated
/// by `SIGPIPE` because the comparison program exited before reading all of its output.
fn is_success_or_sigpipe(status: i32) -> bool {
    #[cfg(unix)]
    {
        status == 0 || status == 128 + libc::SIGPIPE
    }
    #[cfg(not(unix))]
    {
        status == 0
    }
}

/// Decompresses `file` (`-` for stdin) into `output` like `xz --format=auto -cdqQ` does
/// (`-cdfqQ` with `force`), reporting errors like it.
///
/// Reading and writing give up once a signal has been caught.
///
/// Returns the exit status of `xz`: `0` on success, including when the comparison program
/// stopped reading the output early, and `1` on error.
fn decompress_builtin(file: &Path, output: impl Write, force: bool) -> i32 {
    // Like `xz -cdqQ` that upstream runs, there is no memory usage limit. `--stdout` with
    // `--force` copies data in an unknown format unchanged, and `-qQ` hides warnings and
    // keeps them from affecting the exit status.
    let config = CliConfig {
        mode: OperationMode::Decompress,
        stdout: true,
        force,
        quiet: 1,
        no_warn: true,
        ..CliConfig::default()
    };

    let is_stdin = file.as_os_str() == STDIN_OPERAND;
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
        Ok(_) => return 0,
        // The comparison program exits early when it finds a difference (e.g. `cmp`), which
        // closes the pipe. Upstream `xz` is then terminated by `SIGPIPE`, which is not an
        // error.
        Err(cause) if is_broken_pipe(&cause) => return 0,
        // Reading or writing has given up because a signal has been caught. Like upstream
        // `xz`, which is terminated by the signal, don't report the error that this causes.
        // The process exits with status 2 anyway.
        Err(_) if io_aborted() => return 1,
        Err(cause) => cause,
    };
    let severity = cause.severity();
    let diagnostic = Diagnostic::new(cause, "xz", (!is_stdin).then_some(file));
    if let Some(message) = format_diagnostic_for_stderr(config.quiet, &diagnostic) {
        eprintln!("{message}");
    }
    if severity == Severity::Warning && config.no_warn {
        0
    } else {
        1
    }
}

/// Returns `true` if writing the decompressed data failed because the comparison program
/// closed the pipe.
fn is_broken_pipe(cause: &DiagnosticCause) -> bool {
    matches!(
        cause.as_error(),
        Some(Error::WriteCodedOutput { source }) if source.kind() == io::ErrorKind::BrokenPipe
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files are dispatched to the decompressors by name like upstream does.
    #[test]
    fn decompressor_for_matches_upstream_patterns() {
        let cases: &[(Option<Decompressor>, &[&str])] = &[
            (
                Some(Decompressor::Builtin),
                &[
                    "a.xz",
                    "a-xz",
                    ".xz",
                    "a.lzma",
                    "a-lzma",
                    "a.lz",
                    "a-lz",
                    "a.txz",
                    "a.tlz",
                    "d.gz/a.xz",
                ],
            ),
            (
                Some(Decompressor::External(&["gzip"])),
                &[
                    "a.gz", "a-gz", "a.z", "a.Z", "a-z", "a_z", "_z", "a.tgz", "a.taz",
                ],
            ),
            (
                Some(Decompressor::External(&["bzip2"])),
                &["a.bz2", "a-bz2", "a.tbz", "a.tbz2"],
            ),
            (
                Some(Decompressor::External(&["lzop"])),
                &["a.lzo", "a-lzo", "a.tzo"],
            ),
            (
                Some(Decompressor::External(&["zstd", "-q"])),
                &["a.zst", "a-zst", "a.tzst"],
            ),
            (Some(Decompressor::External(&["lz4"])), &["a.lz4", "a-lz4"]),
            (
                None,
                &[
                    "a", "a.txt", "xz", "-", "a.XZ", "a.Lzma", "a.TXZ", "a-txz", "a-tbz", "a-tzo",
                    "a-tzst", "a.xz/b", "€€", "a.€xz",
                ],
            ),
        ];
        for (expected, names) in cases {
            for name in *names {
                assert_eq!(decompressor_for(OsStr::new(name)), *expected, "{name}");
            }
        }
    }

    /// The single operand is compared to the file named like upstream does.
    #[test]
    fn uncompressed_name_matches_upstream() {
        for (name, expected) in [
            ("foo.txt.xz", "foo.txt"),
            ("foo-xz", "foo"),
            ("foo.lzma", "foo"),
            ("foo.lz", "foo"),
            ("foo.gz", "foo"),
            ("foo.Z", "foo"),
            ("foo.bz2", "foo"),
            ("foo.lzo", "foo"),
            ("foo.zst", "foo"),
            ("foo.lz4", "foo"),
            ("dir.d/foo.xz", "dir.d/foo"),
            ("€.xz", "€"),
            ("foo.txz", "foo.tar"),
            ("foo.tlz", "foo.tar"),
            ("foo.tgz", "foo.tar"),
            ("foo.taz", "foo.tar"),
            ("foo.tbz", "foo.tar"),
            ("foo.tbz2", "foo.tar"),
            ("foo.tzo", "foo.tar"),
            ("foo.tzst", "foo.tar"),
            // Upstream cannot remove these suffixes.
            ("foo_z", ""),
            ("a.b_z", ""),
        ] {
            assert_eq!(
                uncompressed_name(OsStr::new(name)),
                OsString::from(expected),
                "{name}"
            );
        }
    }

    /// Non-UTF-8 names are handled byte by byte.
    #[cfg(unix)]
    #[test]
    fn uncompressed_name_keeps_non_utf8_bytes() {
        use std::os::unix::ffi::OsStrExt;

        let name = OsStr::from_bytes(b"\xff\xfe.xz");
        assert_eq!(
            uncompressed_name(name),
            OsStr::from_bytes(b"\xff\xfe").to_os_string()
        );
        assert_eq!(decompressor_for(name), Some(Decompressor::Builtin));
    }
}
