//! Tests that compressed data is not written to a terminal or read from one, like upstream xz,
//! that xz shows its progress on a terminal like upstream, and that xzmore asks before each
//! next file on a terminal, like the upstream script.

use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::common::{generate_random_data, BinaryType, SAMPLE_TEXT};

/// How long to wait for a process before failing the test.
const TIMEOUT: Duration = Duration::from_secs(60);

/// A pseudo-terminal whose terminal side is given to the child as standard input or output.
struct Pty {
    /// Controller side, which reads what is written to the terminal and writes what is typed
    controller: File,
    /// Terminal side
    terminal: File,
}

impl Pty {
    /// Opens a new pseudo-terminal.
    fn open() -> Self {
        let mut controller: libc::c_int = -1;
        let mut terminal: libc::c_int = -1;
        // SAFETY: The pointers to the descriptors are valid, and the name, termios and window
        // size pointers may be null.
        let ret = unsafe {
            libc::openpty(
                &mut controller,
                &mut terminal,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(ret, 0, "openpty: {}", std::io::Error::last_os_error());
        // SAFETY: openpty() succeeded, so both descriptors are open and owned by nobody else.
        unsafe {
            Self {
                controller: File::from_raw_fd(controller),
                terminal: File::from_raw_fd(terminal),
            }
        }
    }

    /// Returns the terminal side for use as standard input or output of a child.
    fn stdio(&self) -> Stdio {
        Stdio::from(self.terminal.try_clone().unwrap())
    }

    /// Returns the attributes of the terminal.
    fn attributes(&self) -> libc::termios {
        let mut attributes = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: `attributes` is a valid termios to store the attributes in.
        let ret = unsafe { libc::tcgetattr(self.terminal.as_raw_fd(), attributes.as_mut_ptr()) };
        assert_eq!(ret, 0, "tcgetattr: {}", std::io::Error::last_os_error());
        // SAFETY: tcgetattr() initialized the attributes since it succeeded.
        unsafe { attributes.assume_init() }
    }

    /// Reads what is written to the terminal and appends it to `output` until `output` ends
    /// with `expected`.
    ///
    /// # Panics
    ///
    /// Panics if `expected` is not written in time.
    fn read_until(&self, output: &mut Vec<u8>, expected: &[u8]) {
        let deadline = Instant::now() + TIMEOUT;
        while !output.ends_with(expected) {
            assert!(
                Instant::now() < deadline,
                "{:?} does not end with {:?}",
                String::from_utf8_lossy(output),
                String::from_utf8_lossy(expected)
            );
            let mut pollfd = libc::pollfd {
                fd: self.controller.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pollfd` is a valid array of one descriptor.
            if unsafe { libc::poll(&mut pollfd, 1, 10) } > 0 {
                let mut buf = [0u8; 1024];
                let n = (&self.controller).read(&mut buf).unwrap();
                output.extend_from_slice(&buf[..n]);
            }
        }
    }

    /// Types `keys` on the terminal once it is in non-canonical mode without echo.
    ///
    /// # Panics
    ///
    /// Panics if the terminal is not put into that mode in time.
    fn type_keys(&self, keys: &[u8]) {
        let deadline = Instant::now() + TIMEOUT;
        while self.attributes().c_lflag & (libc::ICANON | libc::ECHO) != 0 {
            assert!(Instant::now() < deadline, "terminal mode was not changed");
            std::thread::sleep(Duration::from_millis(10));
        }
        (&self.controller).write_all(keys).unwrap();
    }
}

/// Exit status and output of a finished child.
struct Output {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
}

/// Runs the cargo binary `name` with `args` in `dir`, with standard input and standard output
/// replaced by `stdin` and `stdout` (piped if `None`), and returns its exit status and output.
///
/// Standard input is never left connected to a terminal that nobody writes to without a
/// timeout: the child is killed if it does not exit in time. Piped output is read while
/// waiting, but nothing reads from a pseudo-terminal, so output written to one must fit in
/// its buffer.
fn run(name: &str, args: &[&str], dir: &Path, stdin: Stdio, stdout: Option<Stdio>) -> Output {
    let piped = stdout.is_none();
    let mut child = BinaryType::cargo(name)
        .command()
        .args(args)
        .current_dir(dir)
        .stdin(stdin)
        .stdout(stdout.unwrap_or_else(Stdio::piped))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout_reader = child.stdout.take().map(drain);
    let stderr_reader = drain(child.stderr.take().unwrap());
    let status = wait(&mut child, &format!("{name} {args:?}"));

    assert_eq!(stdout_reader.is_some(), piped);
    Output {
        code: status.code(),
        stdout: stdout_reader.map_or_else(Vec::new, |reader| reader.join().unwrap()),
        stderr: String::from_utf8(stderr_reader.join().unwrap()).unwrap(),
    }
}

/// Reads everything from `pipe` on a new thread, so that the child never blocks on a full pipe.
fn drain(mut pipe: impl Read + Send + 'static) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        pipe.read_to_end(&mut buf).unwrap();
        buf
    })
}

/// Waits for `child`, described by `what`, to exit.
///
/// # Panics
///
/// Panics if the child does not exit in time, after killing it.
fn wait(child: &mut Child, what: &str) -> ExitStatus {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            kill(child);
            panic!("{what} did not exit");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Kills and reaps `child`.
fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Creates `name` with [`SAMPLE_TEXT`] and its compressed copy `name.xz` in `dir`.
fn create_files(dir: &Path, name: &str) {
    std::fs::write(dir.join(name), SAMPLE_TEXT).unwrap();
    let output = run("xz", &["-k", name], dir, Stdio::null(), None);
    assert_eq!(output.code, Some(0), "{}", output.stderr);
}

/// Like upstream, compressing to standard output that is a terminal is refused before any
/// file is processed, also with `--force`, and the hint to try `--help` is suppressed by `-q`.
#[test]
fn compressed_data_is_not_written_to_terminal() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), SAMPLE_TEXT).unwrap();
    let pty = Pty::open();
    let refused = "Compressed data cannot be written to a terminal\n";

    for (name, args) in [
        ("xz", &[][..]),
        ("xz", &["-"][..]),
        ("xz", &["-c"][..]),
        ("xz", &["-c", "-f", "file"][..]),
        ("xz", &["-c", "file", "-"][..]),
        ("xz", &["--format=lzma", "-c"][..]),
        ("xz", &["--files=/dev/null", "-c"][..]),
        ("xz", &["--files=/dev/null", "-"][..]),
        ("lzma", &[][..]),
        ("lzma", &["-c", "file"][..]),
    ] {
        let output = run(name, args, dir.path(), Stdio::null(), Some(pty.stdio()));
        assert_eq!(output.code, Some(1), "{name} {args:?}");
        assert_eq!(
            output.stderr,
            format!("{name}: {refused}{name}: Try '{name} --help' for more information.\n"),
            "{name} {args:?}"
        );
    }

    let output = run(
        "xz",
        &["-q", "-c"],
        dir.path(),
        Stdio::null(),
        Some(pty.stdio()),
    );
    assert_eq!(output.code, Some(1));
    assert_eq!(output.stderr, format!("xz: {refused}"));

    let output = run(
        "xz",
        &["-qq", "-c"],
        dir.path(),
        Stdio::null(),
        Some(pty.stdio()),
    );
    assert_eq!(output.code, Some(1));
    assert_eq!(output.stderr, "");

    let mut entries: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    entries.sort();
    assert_eq!(entries, ["file"]);
}

/// Like upstream, compressing to standard output that is a terminal is refused before any
/// name is read from a list on standard input, which may be the terminal too, but after the
/// list file is opened.
#[test]
fn compressed_output_is_checked_before_reading_file_list() {
    let dir = tempfile::tempdir().unwrap();
    let pty = Pty::open();
    let refused = "Compressed data cannot be written to a terminal\n";

    for args in [&["--files", "-c"][..], &["--files0", "-c"][..]] {
        let output = run("xz", args, dir.path(), pty.stdio(), Some(pty.stdio()));
        assert_eq!(output.code, Some(1), "{args:?}");
        assert_eq!(
            output.stderr,
            format!("xz: {refused}xz: Try 'xz --help' for more information.\n"),
            "{args:?}"
        );
    }

    let output = run(
        "xz",
        &["--files=missing", "-c"],
        dir.path(),
        pty.stdio(),
        Some(pty.stdio()),
    );
    assert_eq!(output.code, Some(1));
    assert_eq!(output.stderr, "xz: missing: No such file or directory\n");
}

/// When standard input is not the only input, a terminal as standard output is refused only
/// when standard input is processed, and the other files are processed.
#[test]
fn compressing_stdin_to_terminal_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), SAMPLE_TEXT).unwrap();
    let pty = Pty::open();

    let output = run(
        "xz",
        &["-k", "-", "file"],
        dir.path(),
        Stdio::null(),
        Some(pty.stdio()),
    );
    assert_eq!(output.code, Some(1));
    assert_eq!(
        output.stderr,
        "xz: Compressed data cannot be written to a terminal\n"
    );
    assert!(dir.path().join("file.xz").exists());
}

/// Like upstream, a terminal as standard output is refused before standard input is refused
/// for being the source of the list of file names.
#[test]
fn compressing_stdin_to_terminal_is_refused_before_file_list_conflict() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), SAMPLE_TEXT).unwrap();
    let pty = Pty::open();

    let output = run(
        "xz",
        &["-k", "-", "file", "--files"],
        dir.path(),
        Stdio::null(),
        Some(pty.stdio()),
    );
    assert_eq!(output.code, Some(1));
    assert_eq!(
        output.stderr,
        "xz: Compressed data cannot be written to a terminal\n"
    );
    assert!(dir.path().join("file.xz").exists());
}

/// Like upstream, decompressing, testing and listing standard input that is a terminal is
/// refused, but other files are processed and output is written to a terminal.
#[test]
fn compressed_data_is_not_read_from_terminal() {
    let dir = tempfile::tempdir().unwrap();
    create_files(dir.path(), "file");
    std::fs::remove_file(dir.path().join("file")).unwrap();
    let pty = Pty::open();
    let refused = "Compressed data cannot be read from a terminal\n";

    for (name, args) in [
        ("xz", &["-d"][..]),
        ("xz", &["-dc", "-"][..]),
        ("xz", &["-dfc"][..]),
        ("xz", &["-t"][..]),
        ("xz", &["-t", "file.xz", "-"][..]),
        ("xz", &["-l"][..]),
        ("xz", &["-l", "-"][..]),
        ("xz", &["-q", "-d"][..]),
        ("unxz", &[][..]),
        ("unxz", &["-c", "-"][..]),
        ("xzcat", &[][..]),
        ("lzma", &["-d"][..]),
        ("unlzma", &[][..]),
        ("lzcat", &[][..]),
    ] {
        let output = run(name, args, dir.path(), pty.stdio(), None);
        assert_eq!(output.code, Some(1), "{name} {args:?}");
        assert_eq!(
            output.stderr,
            format!("{name}: {refused}"),
            "{name} {args:?}"
        );
        assert!(output.stdout.is_empty(), "{name} {args:?}");
    }

    let output = run("xz", &["-qq", "-d"], dir.path(), pty.stdio(), None);
    assert_eq!(output.code, Some(1));
    assert_eq!(output.stderr, "");

    let output = run("xzcat", &["-", "file.xz"], dir.path(), pty.stdio(), None);
    assert_eq!(output.code, Some(1));
    assert_eq!(output.stderr, format!("xzcat: {refused}"));
    assert_eq!(output.stdout, SAMPLE_TEXT.as_bytes());

    let output = run(
        "xz",
        &["-dc", "file.xz"],
        dir.path(),
        pty.stdio(),
        Some(pty.stdio()),
    );
    assert_eq!(output.code, Some(0), "{}", output.stderr);
    assert_eq!(output.stderr, "");

    assert!(!dir.path().join("file").exists());
}

/// Listing standard input that is not a terminal is refused with upstream's message, which
/// names no file.
#[test]
fn listing_stdin_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    for args in [&["-l"][..], &["-l", "-"][..]] {
        let output = run("xz", args, dir.path(), Stdio::null(), None);
        assert_eq!(output.code, Some(1), "{args:?}");
        assert_eq!(
            output.stderr, "xz: --list does not support reading from standard input\n",
            "{args:?}"
        );
    }
}

/// Like upstream, the progress that `SIGUSR1` requests with `--verbose` when standard error
/// is a terminal is shown in the columns of the progress indicator without ending the line,
/// which the final statistics then replace.
#[test]
fn requested_progress_is_replaced_on_terminal() {
    let pty = Pty::open();
    let mut child = BinaryType::cargo("xz")
        .command()
        .args(["-c", "-T1", "-v"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(pty.stdio())
        .spawn()
        .unwrap();

    // Feed data until the progress has been shown, counting the compressed output.
    let mut stdin = child.stdin.take().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let feeding = Arc::clone(&stop);
    let feeder = std::thread::spawn(move || {
        let chunk = generate_random_data(64 * 1024);
        while !feeding.load(Ordering::Relaxed) {
            stdin.write_all(&chunk).unwrap();
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let mut stdout = child.stdout.take().unwrap();
    let produced = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&produced);
    let reader = std::thread::spawn(move || {
        let mut buf = [0; 4096];
        while let Ok(n @ 1..) = stdout.read(&mut buf) {
            counted.fetch_add(n, Ordering::Relaxed);
        }
    });

    // Once output has been produced, xz handles the signal.
    let deadline = Instant::now() + TIMEOUT;
    while produced.load(Ordering::Relaxed) == 0 {
        assert!(Instant::now() < deadline, "xz produced no output");
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid = libc::pid_t::try_from(child.id()).unwrap();
    // SAFETY: kill() has no memory safety requirements.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGUSR1) }, 0);
    let mut output = Vec::new();
    // The empty column of the remaining time ends the progress.
    pty.read_until(&mut output, b"          \r");
    stop.store(true, Ordering::Relaxed);
    feeder.join().unwrap();
    pty.read_until(&mut output, b"\r\n");

    let status = wait(&mut child, "xz -c -T1 -v");
    reader.join().unwrap();
    assert!(status.success(), "{status:?}");
    let output = String::from_utf8(output).unwrap();
    assert!(output.starts_with("\r  --- %"), "{output:?}");
    let last_line = output.rfind("\r  100 %").unwrap();
    assert!(output[..last_line].ends_with('\r'), "{output:?}");
    assert_eq!(output.matches('\n').count(), 1, "{output:?}");
}

/// Returns the number of seconds of the elapsed time `M:SS` or `H:MM:SS` shown in `line` of
/// the progress indicator.
fn elapsed_seconds(line: &str) -> u64 {
    let time = line
        .split_whitespace()
        .find(|field| field.contains(':'))
        .unwrap_or_else(|| panic!("no elapsed time in {line:?}"));
    time.split(':').fold(0, |seconds, part| {
        seconds * 60 + part.parse::<u64>().unwrap()
    })
}

/// Like upstream, with `--verbose` the progress indicator on a terminal is updated every
/// second while a file is processed, without a signal requesting it: first a second after
/// processing has started and then a second after each update, which replaces the previous
/// one without ending the line until the final statistics.
#[test]
fn progress_is_updated_every_second_on_terminal() {
    let pty = Pty::open();
    let mut child = BinaryType::cargo("xz")
        .command()
        .args(["-c", "-T1", "-v"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(pty.stdio())
        .spawn()
        .unwrap();

    // Feed data until the progress has been updated twice.
    let mut stdin = child.stdin.take().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let feeding = Arc::clone(&stop);
    let feeder = std::thread::spawn(move || {
        let chunk = generate_random_data(64 * 1024);
        while !feeding.load(Ordering::Relaxed) {
            stdin.write_all(&chunk).unwrap();
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let reader = drain(child.stdout.take().unwrap());

    // The empty column of the remaining time ends each update.
    let mut first = Vec::new();
    pty.read_until(&mut first, b"          \r");
    let mut second = Vec::new();
    pty.read_until(&mut second, b"          \r");
    stop.store(true, Ordering::Relaxed);
    feeder.join().unwrap();
    let mut last = Vec::new();
    pty.read_until(&mut last, b"\r\n");

    let status = wait(&mut child, "xz -c -T1 -v");
    reader.join().unwrap();
    assert!(status.success(), "{status:?}");
    let (first, second, last) = (
        String::from_utf8(first).unwrap(),
        String::from_utf8(second).unwrap(),
        String::from_utf8(last).unwrap(),
    );
    for update in [&first, &second] {
        assert!(update.starts_with("\r  --- %"), "{update:?}");
        assert!(!update.contains('\n'), "{update:?}");
    }
    assert!(elapsed_seconds(&first) >= 1, "{first:?}");
    assert!(
        elapsed_seconds(&second) > elapsed_seconds(&first),
        "{first:?} {second:?}"
    );
    assert!(last.contains("\r  100 %"), "{last:?}");
    assert_eq!(last.matches('\n').count(), 1, "{last:?}");
}

/// Creates `a.xz`, `b.xz` and `c.xz` in `dir`, holding "A\n", "B\n" and "C\n".
fn create_pager_files(dir: &Path) {
    for name in ["a", "b", "c"] {
        std::fs::write(dir.join(name), format!("{}\n", name.to_uppercase())).unwrap();
        let output = run("xz", &[name], dir, Stdio::null(), None);
        assert_eq!(output.code, Some(0), "{}", output.stderr);
    }
}

/// Returns a command that runs xzmore on `a.xz`, `b.xz` and `c.xz` in `dir` with `cat` as
/// the pager.
fn xzmore_command(dir: &Path) -> Command {
    let mut command = BinaryType::cargo("xzmore").command();
    command
        .args(["a.xz", "b.xz", "c.xz"])
        .current_dir(dir)
        .env("PAGER", "cat")
        .stderr(Stdio::piped());
    command
}

/// Like upstream, xzmore asks on a terminal before each file but the first whether to show
/// it, reading the answer as a single key without echo: `s` skips the file, and `q` ends the
/// program. The terminal mode is restored afterwards.
#[test]
fn xzmore_asks_before_each_next_file() {
    let dir = tempfile::tempdir().unwrap();
    create_pager_files(dir.path());
    let pty = Pty::open();
    let saved = pty.attributes();

    let mut child = xzmore_command(dir.path())
        .stdin(pty.stdio())
        .stdout(pty.stdio())
        .spawn()
        .unwrap();
    let stderr_reader = drain(child.stderr.take().unwrap());

    let mut output = Vec::new();
    pty.read_until(
        &mut output,
        b"------> a.xz <------\r\nA\r\n--More--(Next file: b.xz)",
    );
    pty.type_keys(b"s");
    pty.read_until(&mut output, b" \r\n--More--(Next file: c.xz)");
    pty.type_keys(b"q");
    pty.read_until(&mut output, b" \r\n");
    let status = wait(&mut child, "xzmore");
    let stderr = String::from_utf8(stderr_reader.join().unwrap()).unwrap();

    assert_eq!(status.code(), Some(0), "{stderr}");
    assert_eq!(stderr, "");
    assert_eq!(
        String::from_utf8_lossy(&output),
        "------> a.xz <------\r\nA\r\n\
         --More--(Next file: b.xz) \r\n\
         --More--(Next file: c.xz) \r\n"
    );
    // The kernel may set other flags, such as `PENDIN`, when the mode is changed.
    let restored = pty.attributes();
    let mode = libc::ICANON | libc::ECHO;
    assert_eq!(restored.c_lflag & mode, saved.c_lflag & mode);
    assert_eq!(restored.c_cc, saved.c_cc);
}

/// Like `dd bs=1 count=1` in upstream, xzmore reads nothing from standard input past each
/// answer, so the rest is left to whoever reads it next.
#[test]
fn xzmore_reads_one_byte_per_answer() {
    let dir = tempfile::tempdir().unwrap();
    create_pager_files(dir.path());
    let answers = dir.path().join("answers");
    std::fs::write(&answers, b"sqrest").unwrap();
    let mut stdin = File::open(&answers).unwrap();
    let pty = Pty::open();

    let mut child = xzmore_command(dir.path())
        .stdin(Stdio::from(stdin.try_clone().unwrap()))
        .stdout(pty.stdio())
        .spawn()
        .unwrap();
    let stderr_reader = drain(child.stderr.take().unwrap());
    let status = wait(&mut child, "xzmore");
    let stderr = String::from_utf8(stderr_reader.join().unwrap()).unwrap();

    assert_eq!(status.code(), Some(0), "{stderr}");
    let mut output = Vec::new();
    pty.read_until(&mut output, b"--More--(Next file: c.xz) \r\n");
    assert_eq!(
        String::from_utf8_lossy(&output),
        "------> a.xz <------\r\nA\r\n\
         --More--(Next file: b.xz) \r\n\
         --More--(Next file: c.xz) \r\n"
    );
    // The standard input of xzmore shares the file offset with `stdin`.
    assert_eq!(stdin.stream_position().unwrap(), 2);
}

/// Like upstream, xzmore without files shows how to use it instead of reading standard input
/// that is a terminal, and exits with status 1. Standard input that is not a terminal is
/// shown in the pager.
#[test]
fn xzmore_without_files_on_terminal_prints_usage() {
    let dir = tempfile::tempdir().unwrap();
    let pty = Pty::open();
    let usage = b"Usage: xzmore [OPTION]... [FILE]...\n";

    let output = run("xzmore", &[], dir.path(), pty.stdio(), None);
    assert_eq!(output.code, Some(1), "{}", output.stderr);
    assert!(
        output.stdout.starts_with(usage),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(output.stderr, "");

    let input = dir.path().join("input");
    std::fs::write(&input, b"plain\n").unwrap();
    let output = BinaryType::cargo("xzmore")
        .command()
        .current_dir(dir.path())
        .env("PAGER", "cat")
        .stdin(File::open(&input).unwrap())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"plain\n");
}
