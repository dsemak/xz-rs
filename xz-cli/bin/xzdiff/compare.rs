//! Comparison of possibly compressed files, shared by `xzdiff` and `xzcmp`.
//!
//! Like the upstream `xzdiff` script, which is installed as `xzcmp` too, compressed files are
//! decompressed into pipes that `diff` or `cmp` reads, so that it reports the files by the
//! same names as with upstream: when one file is compressed, it is read from standard input
//! (`-`), and when both are, the first one is read from `/dev/fd/5` and the second one from
//! standard input. Which files are compressed is decided from their names alone. Like
//! upstream, the decompressors are separate processes, `xz` (see [`xz_command`]) for the
//! formats that it supports.

use std::ffi::{OsStr, OsString};
#[cfg(not(unix))]
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use xz_cli::{
    inherit_ignored_sigpipe, shell_exit_status, xz_command, IoErrorNoCode, ScriptCommand,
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

/// Names by which the program reports itself, like the upstream script.
#[derive(Debug, Clone, Copy)]
pub struct ProgramNames<'a> {
    /// Prefix of the messages: `argv[0]` as it is given, like `$0`.
    pub path: &'a str,
    /// Name in the hint to run `--help`: the basename of `argv[0]`, like `${0##*/}`.
    pub name: &'a str,
    /// `xzdiff` or `xzcmp`, like `$prog`, which names the temporary files that are used
    /// where `/dev/fd` cannot be.
    #[cfg(not(unix))]
    pub program: &'a str,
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

/// Compares the (decompressed) contents of the operands with `compare_command` (`diff` or
/// `cmp`), passing `compare_args` to it.
///
/// With a single operand, it is compared to the file whose name is that of the operand with
/// the compression suffix removed.
///
/// # Returns
///
/// Returns the exit status of the comparison program like a shell reports it, or `2` if an
/// operand cannot be read, the operands are invalid or decompression fails. Errors are
/// reported to stderr, prefixed with the path in `names`.
pub fn run(
    names: ProgramNames<'_>,
    compare_command: &ScriptCommand,
    compare_args: &[OsString],
    operands: &[PathBuf],
) -> i32 {
    let program_name = names.path;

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
                        names,
                        compare_command,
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
                "{program_name}: Invalid number of operands; try '{} --help' for help",
                names.name
            );
            return EXIT_ERROR;
        }
    };

    execute(program_name, compare_command, compare_args, invocation)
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
    names: ProgramNames<'_>,
    compare_command: &ScriptCommand,
    compare_args: &[OsString],
    feed1: Feed<'_>,
    feed2: Feed<'_>,
) -> i32 {
    let invocation = Invocation {
        files: [FIRST_FILE_FD_PATH.into(), STDIN_OPERAND.into()],
        stdin: Some(feed2),
        first_file_fd: Some(feed1),
    };
    execute(names.path, compare_command, compare_args, invocation)
}

/// Compares two files that are both decompressed.
///
/// Like upstream does on systems that don't support `/dev/fd`, the second file is
/// decompressed into a temporary directory first, and the comparison program reads the first
/// file from standard input.
#[cfg(not(unix))]
fn compare_both_decompressed(
    names: ProgramNames<'_>,
    compare_command: &ScriptCommand,
    compare_args: &[OsString],
    feed1: Feed<'_>,
    feed2: Feed<'_>,
) -> i32 {
    let program_name = names.path;
    let dir = match tempfile::Builder::new()
        .prefix(&format!("{}.", names.program))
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
        .join(temporary_file_name(feed2.file, names.program));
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
        compare_command,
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
    compare_command: &ScriptCommand,
    compare_args: &[OsString],
    invocation: Invocation<'_>,
) -> i32 {
    let mut command = compare_command.command();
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
/// A signal that is caught right before the wait starts doesn't end it.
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
/// comparison program `child` and the decompressors.
#[cfg(unix)]
fn abandon(sig: i32, child: Option<&Child>, feeders: &[Feeder]) {
    let decompressors = feeders.iter().filter_map(|feeder| match feeder {
        Feeder::Child(child) => Some(child),
        Feeder::Failed(_) => None,
    });
    for child in child.into_iter().chain(decompressors) {
        if let Ok(pid) = libc::pid_t::try_from(child.id()) {
            // SAFETY: kill() has no memory safety requirements. The child hasn't been reaped
            // yet, so its process ID cannot have been reused: `SIGCHLD` isn't ignored (see
            // [`restore_default_sigchld`]), so the kernel doesn't reap it automatically.
            unsafe { libc::kill(pid, sig) };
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
    /// Run `xz --format=auto -qQ` (see [`xz_command`]). Like upstream, it reads its options
    /// from `XZ_DEFAULTS` and `XZ_OPT` too, which may set e.g. a memory usage limit.
    Xz,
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
        Some(Decompressor::Xz)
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
            Decompressor::Xz
        } else {
            decompressor_for(file.as_os_str())?
        };
        Some(Self::new(file, decompressor, true))
    }

    /// Returns the decompression options (`-cd` or `-cdf`) of the decompressor.
    fn options(&self) -> &'static str {
        if self.force {
            "-cdf"
        } else {
            "-cd"
        }
    }

    /// Returns the command that runs the decompressor, writing to stdout.
    fn command(&self) -> Command {
        let mut command = match self.decompressor {
            Decompressor::Xz => {
                let mut xz = xz_command();
                xz.args(["--format=auto", "-qQ"]);
                xz
            }
            Decompressor::External(argv) => {
                let mut command = Command::new(argv[0]);
                command.args(&argv[1..]);
                command
            }
        };
        command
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
    /// Returns the read end of the pipe and the decompressor that writes to it.
    ///
    /// # Errors
    ///
    /// Returns exit status `2` if no pipe can be created; the error has been reported.
    fn start(self, program_name: &str) -> Result<(io::PipeReader, Feeder), i32> {
        let (reader, writer) = pipe(program_name)?;
        let mut command = self.command();
        command.stdout(writer);
        let feeder = match spawn(program_name, &mut command) {
            Ok(child) => Feeder::Child(child),
            // Like a shell, compare with empty input from the decompressor that could not be
            // run.
            Err(status) => Feeder::Failed(status),
        };
        // Close the write end of the pipe in this process, so that the comparison program
        // sees the end of the output once the decompressor exits.
        drop(command);
        Ok((reader, feeder))
    }

    /// Decompresses the file into `output`.
    ///
    /// Returns the exit status of the decompressor like a shell reports it.
    #[cfg(not(unix))]
    fn decompress_into(self, program_name: &str, output: File) -> i32 {
        let mut command = self.command();
        command.stdout(output);
        match spawn(program_name, &mut command) {
            Ok(mut child) => wait(program_name, &mut child),
            Err(status) => status,
        }
    }
}

/// What decompresses a file into a pipe.
enum Feeder {
    /// A decompressor that is running.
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
            Feeder::Child(child) => wait_for_exit(child),
            Feeder::Failed(_) => {}
        }
    }

    /// Waits for decompression to finish and returns its exit status like a shell reports
    /// it.
    fn wait(self, program_name: &str) -> i32 {
        match self {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Files are dispatched to the decompressors by name like upstream does.
    #[test]
    fn decompressor_for_matches_upstream_patterns() {
        let cases: &[(Option<Decompressor>, &[&str])] = &[
            (
                Some(Decompressor::Xz),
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
        assert_eq!(decompressor_for(name), Some(Decompressor::Xz));
    }
}
