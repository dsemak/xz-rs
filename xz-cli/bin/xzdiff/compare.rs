//! Comparison of possibly compressed files, shared by `xzdiff` and `xzcmp`.
//!
//! Compressed files are decompressed by separate processes (`xz`, see [`xz_command`], or the
//! format's own tool) into pipes that `diff` or `cmp` reads, so the files are reported under
//! the same names as by the `xzdiff` script: a single compressed file is read as `-`; with
//! two, the first is `/dev/fd/5` and the second `-`. Compression is decided by name alone.
//!
//! Two deliberate deviations from the script:
//! - With two compressed operands, a second `-` is the decompressed stdin, as with `- FILE`.
//!   The script runs that decompressor with `</dev/null`, comparing against empty input.
//! - With stdout closed, the files are still compared and the failed write of `diff` or `cmp`
//!   gives status 2, except that GNU `cmp` takes the closed stdout for `/dev/null`, writes
//!   nothing and gives status 1. The script fails on `exec 3>&1` first, in a shell-dependent
//!   way.

use std::ffi::{OsStr, OsString};
#[cfg(not(unix))]
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use xz_cli::{
    inherit_ignored_sigpipe, script_spawn_failed, shell_exit_status, xz_command, IoErrorNoCode,
    ScriptCommand,
};

/// Compressor option variables unset so they don't affect the decompressors.
const UNSET_ENV_VARS: &[&str] = &["GZIP", "BZIP", "BZIP2", "LZOP"];

/// Operand that stands for standard input.
const STDIN_OPERAND: &str = "-";

/// Descriptor the comparison program reads the first file from when both are decompressed.
#[cfg(unix)]
const FIRST_FILE_FD: std::os::fd::RawFd = 5;

/// Name by which the comparison program opens [`FIRST_FILE_FD`].
#[cfg(unix)]
const FIRST_FILE_FD_PATH: &str = "/dev/fd/5";

/// Exit status for errors.
const EXIT_ERROR: i32 = 2;

/// Names the program reports itself by.
#[derive(Debug, Clone, Copy)]
pub struct ProgramNames<'a> {
    /// `argv[0]` as given (`$0`), also `$0` of the shell running a `DIFF` or `CMP` command.
    pub argv0: &'a OsStr,
    /// Message prefix: [`argv0`](Self::argv0) converted lossily to UTF-8.
    pub path: &'a str,
    /// Basename of `argv[0]` (`${0##*/}`), used in the `--help` hint.
    pub name: &'a str,
    /// `xzdiff` or `xzcmp` (`$prog`), which names the temporary files used without `/dev/fd`.
    #[cfg(not(unix))]
    pub program: &'a str,
}

/// Restores the default `SIGCHLD` action in case the parent left it ignored.
///
/// With `SIGCHLD` ignored, the kernel reaps children on exit, losing their statuses and
/// freeing their PIDs for reuse. Does nothing on non-Unix platforms.
pub fn restore_default_sigchld() {
    // SAFETY: SIG_DFL is a valid action for SIGCHLD; signal() fails only for an invalid
    // signal number, so its result is not checked.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
    }
}

/// Compares the decompressed operands with `compare_command` (`diff` or `cmp`) and
/// `compare_args`.
///
/// A single operand is compared to its own name without the compression suffix.
///
/// # Returns
///
/// The shell-style exit status of the comparison program, or `2` if an operand is unreadable,
/// the operand count is wrong or decompression fails. Errors are reported to stderr.
pub fn run(
    names: ProgramNames<'_>,
    compare_command: &ScriptCommand,
    compare_args: &[OsString],
    operands: &[PathBuf],
) -> i32 {
    let program_name = names.path;

    // Check that every file is readable before starting anything.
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
            // No `-f` here: the name claims the file is compressed, so unknown data is an
            // error rather than passed through.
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
                // `FILE -` compares to the decompressed stdin (see the module docs).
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

    execute(names, compare_command, compare_args, invocation)
}

/// Checks that `file` can be opened for reading, like `<"$file"` in the shell.
///
/// Opening a FIFO waits for a writer, as in the shell. `O_NOCTTY` keeps a terminal from
/// becoming the controlling terminal.
fn check_readable(file: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.custom_flags(libc::O_NOCTTY);
    }
    options.open(file).map(drop)
}

/// Compares two files that are both decompressed.
///
/// The comparison program reads the first file from `/dev/fd/5` and the second from stdin.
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
    execute(names, compare_command, compare_args, invocation)
}

/// Compares two files that are both decompressed.
///
/// Without `/dev/fd`, the second file is first decompressed into a temporary directory and
/// the comparison program reads the first one from stdin.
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
        names,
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
    /// File decompressed into the comparison program's stdin; `None` inherits stdin.
    stdin: Option<Feed<'a>>,
    /// File decompressed into [`FIRST_FILE_FD`].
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

    /// Compares `files`, where `-` stands for the decompressed `stdin` feed.
    fn piped(files: [OsString; 2], stdin: Feed<'a>) -> Self {
        Self {
            stdin: Some(stdin),
            ..Self::plain(files)
        }
    }
}

/// Runs the comparison program for `invocation`, with the decompressors feeding its pipes.
///
/// Returns its shell-style exit status, or `2` if decompression failed.
fn execute(
    names: ProgramNames<'_>,
    compare_command: &ScriptCommand,
    compare_args: &[OsString],
    invocation: Invocation<'_>,
) -> i32 {
    let program_name = names.path;
    let mut command = compare_command.command(names.argv0);
    command
        .args(compare_args)
        .arg("--")
        .args(&invocation.files)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    prepare_child(&mut command);

    let mut feeders = Vec::with_capacity(2);
    let mut child = start(program_name, command, invocation, &mut feeders);

    let status = match &mut child {
        Ok(child) => wait(program_name, child),
        Err(status) => *status,
    };

    // Reap every decompressor, even after a failure or if the comparison program never ran.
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

/// Starts the decompressors of `invocation`, then the comparison program reading from them.
///
/// Started decompressors are pushed to `feeders` even if a later start fails, so the caller
/// can reap them.
///
/// # Errors
///
/// The shell-style status if the comparison program cannot run, or `2` if a pipe cannot be
/// created. The error has already been reported.
fn start(
    program_name: &str,
    mut command: Command,
    invocation: Invocation<'_>,
    feeders: &mut Vec<Feeder>,
) -> Result<Child, i32> {
    // Same start order as the script: first file first.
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
    // Drop our copies of the read ends so the decompressors can't block on them if the
    // comparison program exits early or failed to start.
    drop(command);
    #[cfg(unix)]
    drop(first_file_fd);
    child
}

/// Makes the child process of `command` read from `fd` as [`FIRST_FILE_FD`].
#[cfg(unix)]
fn pass_as_first_file_fd(command: &mut Command, fd: &std::os::fd::OwnedFd) {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;

    let fd = fd.as_raw_fd();
    // SAFETY: the closure calls only async-signal-safe dup2() and fcntl(), so it may run
    // between fork() and exec(). `fd` stays open here until the child is spawned.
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
    /// `xz --format=auto -qQ` (see [`xz_command`]). `XZ_DEFAULTS` and `XZ_OPT` still apply,
    /// e.g. for a memory usage limit.
    Xz,
    /// An external decompressor: program and the arguments before the decompression options.
    External(&'static [&'static str]),
}

/// Selects the decompressor for the file `name`, or `None` without a known suffix.
///
/// Suffixes are case-sensitive and may follow `-` instead of `.`, as in the script's patterns.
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
/// The compression suffix is removed and `.t*z`-style suffixes become `.tar`. A suffix the
/// script's `expr` cannot strip (e.g. `foo_z`) gives an empty name, which the comparison
/// program reports as missing.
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

/// Returns the temporary file name for the second compressed operand `name` without
/// `/dev/fd`: its last component minus the suffix, or `program_name` if that is empty.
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

    /// Returns how `file`, one of two operands, is decompressed, or `None` to compare it as is.
    ///
    /// Stdin and files with a compression suffix are decompressed; unknown data passes through.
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
        #[cfg(not(unix))]
        let unread = reader.try_clone().map_err(|err| {
            eprintln!("{program_name}: {}", IoErrorNoCode::new(err));
            EXIT_ERROR
        })?;
        let mut command = self.command();
        command.stdout(writer);
        let feeder = match spawn(program_name, &mut command) {
            Ok(process) => Feeder::Child {
                process,
                #[cfg(not(unix))]
                unread,
            },
            // Like a shell, compare against empty input when the decompressor can't run.
            Err(status) => Feeder::Failed(status),
        };
        // Drop our write end so the reader sees EOF once the decompressor exits.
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
    Child {
        /// The decompressor
        process: Child,
        /// Read end of its pipe, for the output that the comparison program leaves unread
        #[cfg(not(unix))]
        unread: io::PipeReader,
    },
    /// An external decompressor that could not be run, with the exit status that a shell
    /// reports for it.
    Failed(i32),
}

impl Feeder {
    /// Waits for decompression to finish and returns its exit status like a shell reports
    /// it.
    ///
    /// Call this only after the comparison program has exited: without `SIGPIPE`, the rest of
    /// the output is read here, since a broken pipe would look like a decompression error.
    fn wait(self, program_name: &str) -> i32 {
        match self {
            Feeder::Child {
                mut process,
                #[cfg(not(unix))]
                mut unread,
            } => {
                // If reading fails, the decompressor fails to write and reports that itself.
                #[cfg(not(unix))]
                let _ = io::copy(&mut unread, &mut io::sink());
                #[cfg(not(unix))]
                drop(unread);
                wait(program_name, &mut process)
            }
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

/// Sets up the environment and `SIGPIPE` disposition of a child the way the script's shell
/// would.
fn prepare_child(command: &mut Command) {
    for var in UNSET_ENV_VARS {
        command.env_remove(var);
    }
    inherit_ignored_sigpipe(command);
}

/// Starts `command`, reporting a failure like a shell (see [`script_spawn_failed`]).
///
/// # Errors
///
/// The shell's status for an unrunnable command: `127` if not found, `126` otherwise.
fn spawn(program_name: &str, command: &mut Command) -> Result<Child, i32> {
    command
        .spawn()
        .map_err(|err| script_spawn_failed(OsStr::new(program_name), command.get_program(), err))
}

/// Waits for `child` and returns its exit status as a shell reports it.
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

    /// Files are dispatched to the decompressors by their name suffix.
    #[test]
    fn decompressor_for_matches_suffix_patterns() {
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

    /// A single operand is compared to its name with the compression suffix stripped.
    #[test]
    fn uncompressed_name_strips_suffix() {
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
            // The script's `expr` cannot strip these suffixes.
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
