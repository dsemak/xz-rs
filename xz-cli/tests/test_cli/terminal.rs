//! Tests that compressed data is not written to a terminal or read from one, like upstream xz.

use std::fs::File;
use std::io::Read;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::common::{BinaryType, SAMPLE_TEXT};

/// How long to wait for a process before failing the test.
const TIMEOUT: Duration = Duration::from_secs(60);

/// A pseudo-terminal whose terminal side is given to the child as standard input or output.
struct Pty {
    /// Controller side, kept open so that the terminal stays usable
    _controller: OwnedFd,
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
                _controller: OwnedFd::from_raw_fd(controller),
                terminal: File::from_raw_fd(terminal),
            }
        }
    }

    /// Returns the terminal side for use as standard input or output of a child.
    fn stdio(&self) -> Stdio {
        Stdio::from(self.terminal.try_clone().unwrap())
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
    let mut child = Command::new(BinaryType::cargo(name).get_path())
        .args(args)
        .current_dir(dir)
        .stdin(stdin)
        .stdout(stdout.unwrap_or_else(Stdio::piped))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout_reader = child.stdout.take().map(drain);
    let stderr_reader = drain(child.stderr.take().unwrap());
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            kill(&mut child);
            panic!("{name} {args:?} did not exit");
        }
        std::thread::sleep(Duration::from_millis(10));
    };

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
