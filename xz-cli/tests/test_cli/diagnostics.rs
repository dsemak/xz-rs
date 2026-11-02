//! Diagnostics about files and I/O, compared with the texts of upstream XZ Utils.
//!
//! Each case is run in a directory of its own, so that file names in the diagnostics are
//! relative. If the upstream binary of the same name is installed in the reference release, it
//! is run the same way and its diagnostics and exit status must be the same.

use std::fs::{self, File};
use std::path::Path;
use std::process::Stdio;

use crate::add_test;
use crate::common::{
    find_upstream_binary, generate_random_data, strip_program_names, BinaryType, SAMPLE_TEXT,
};
use crate::KB;

/// Standard input of a case.
#[derive(Clone, Copy)]
enum Input {
    /// Empty input
    Empty,
    /// The given bytes
    Bytes(&'static [u8]),
    /// The directory `dir` of the case, which cannot be read
    Directory,
}

/// Standard output of a case.
#[derive(Clone, Copy)]
enum Output {
    /// A pipe that is read to the end
    Pipe,
    /// `/dev/null` opened only for reading, so that writing fails with `EBADF`
    ReadOnly,
}

/// A command and the diagnostics that upstream prints for it.
struct Case {
    /// Program to run
    program: &'static str,
    /// Arguments of the program
    args: &'static [&'static str],
    /// Creates the files of the case in its directory
    setup: fn(&Path),
    /// Standard input
    stdin: Input,
    /// Standard output
    stdout: Output,
    /// Expected standard error, which is the same as upstream's apart from the program name
    stderr: &'static str,
    /// Expected exit status
    status: i32,
}

/// A file name that is too long to append a suffix to.
macro_rules! long_name {
    () => {
        "nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn"
    };
}

const _: () = assert!(long_name!().len() == 254);

fn no_files(_dir: &Path) {}

fn text_file(dir: &Path) {
    fs::write(dir.join("b.txt"), SAMPLE_TEXT).unwrap();
}

fn text_file_and_output(dir: &Path) {
    text_file(dir);
    fs::write(dir.join("b.txt.xz"), b"existing").unwrap();
}

fn text_files(dir: &Path) {
    text_file(dir);
    fs::write(dir.join("c.txt"), SAMPLE_TEXT).unwrap();
}

fn compressed_file_and_output(dir: &Path) {
    fs::write(dir.join("b.xz"), compress(SAMPLE_TEXT.as_bytes())).unwrap();
    fs::write(dir.join("b"), b"existing").unwrap();
}

fn compressed_file(dir: &Path) {
    fs::write(dir.join("b.xz"), compress(SAMPLE_TEXT.as_bytes())).unwrap();
}

/// Creates a compressed file whose decompressed data doesn't fit into the buffer of standard
/// output, so that upstream `xzdec` reports failing to write it while decompressing.
fn large_compressed_file(dir: &Path) {
    let data = generate_random_data(256 * KB);
    fs::write(dir.join("big.xz"), compress(&data)).unwrap();
}

fn files_with_suffixes(dir: &Path) {
    for name in ["b.txt.xz", "b.txz", "b.foo", "b.lzma"] {
        fs::write(dir.join(name), SAMPLE_TEXT).unwrap();
    }
}

fn empty_file(dir: &Path) {
    fs::write(dir.join("empty"), b"").unwrap();
}

/// Creates a file that is smaller than a Stream Header and a Stream Footer.
fn small_file(dir: &Path) {
    fs::write(dir.join("small"), b"hello\n").unwrap();
}

fn truncated_compressed_file(dir: &Path) {
    let compressed = compress(SAMPLE_TEXT.as_bytes());
    fs::write(dir.join("b.xz"), &compressed[..compressed.len() - 4]).unwrap();
}

/// Creates a directory in the place of the output file of `b.txt`.
fn text_file_and_output_directory(dir: &Path) {
    text_file(dir);
    fs::create_dir(dir.join("b.txt.xz")).unwrap();
}

/// Creates `b.txt` in the directory `ro`, in which no file can be created.
fn text_file_in_read_only_directory(dir: &Path) {
    let ro = dir.join("ro");
    fs::create_dir(&ro).unwrap();
    text_file(&ro);
    set_mode(&ro, 0o555);
}

/// Sets the permissions of `path` to `mode`.
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn not_compressed_file(dir: &Path) {
    fs::write(dir.join("b.xz"), SAMPLE_TEXT).unwrap();
}

fn long_name_file(dir: &Path) {
    fs::write(dir.join(long_name!()), SAMPLE_TEXT).unwrap();
}

/// Compresses `data` with our `xz`.
fn compress(data: &[u8]) -> Vec<u8> {
    use std::io::Write;

    let mut child = BinaryType::cargo("xz")
        .command()
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let data = data.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&data));
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(output.status.success());
    output.stdout
}

/// The output and exit status of running a case.
struct Outcome {
    stderr: String,
    status: Option<i32>,
}

/// Runs `case` with the binary `binary` in a new directory.
async fn run(case: &Case, binary: &BinaryType) -> Outcome {
    let dir = tempfile::tempdir().unwrap();
    (case.setup)(dir.path());
    fs::create_dir(dir.path().join("dir")).unwrap();

    let mut command = tokio::process::Command::from(binary.command());
    command
        .args(case.args)
        .current_dir(dir.path())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let stdin_bytes = match case.stdin {
        Input::Empty => {
            command.stdin(Stdio::null());
            None
        }
        Input::Bytes(bytes) => {
            command.stdin(Stdio::piped());
            Some(bytes)
        }
        Input::Directory => {
            command.stdin(File::open(dir.path().join("dir")).unwrap());
            None
        }
    };
    match case.stdout {
        Output::Pipe => command.stdout(Stdio::piped()),
        Output::ReadOnly => command.stdout(File::open("/dev/null").unwrap()),
    };

    let mut child = command.spawn().unwrap();
    if let (Some(bytes), Some(mut stdin)) = (stdin_bytes, child.stdin.take()) {
        // The program may exit without reading its input.
        match tokio::io::AsyncWriteExt::write_all(&mut stdin, bytes).await {
            Err(err) if err.kind() != std::io::ErrorKind::BrokenPipe => {
                panic!("failed to write to stdin: {err}")
            }
            _ => {}
        }
    }
    let output = child.wait_with_output().await.unwrap();
    // Let the directories made read-only by the case be removed.
    for entry in fs::read_dir(dir.path()).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            set_mode(&entry.path(), 0o755);
        }
    }
    Outcome {
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        status: output.status.code(),
    }
}

const CASES: &[Case] = &[
    // Read and write errors of the data to compress or decompress
    Case {
        program: "xz",
        args: &["-c", "b.txt"],
        setup: text_file,
        stdin: Input::Empty,
        stdout: Output::ReadOnly,
        stderr: "xz: (stdout): Write error: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "unxz",
        args: &["-c", "b.xz"],
        setup: compressed_file,
        stdin: Input::Empty,
        stdout: Output::ReadOnly,
        stderr: "unxz: (stdout): Write error: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["--filters-help"],
        setup: no_files,
        stdin: Input::Empty,
        stdout: Output::ReadOnly,
        stderr: "xz: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-c"],
        setup: no_files,
        stdin: Input::Directory,
        stdout: Output::Pipe,
        stderr: "xz: (stdin): Read error: Is a directory\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-dc"],
        setup: no_files,
        stdin: Input::Directory,
        stdout: Output::Pipe,
        stderr: "xz: (stdin): Read error: Is a directory\n",
        status: 1,
    },
    Case {
        program: "xzcat",
        args: &[],
        setup: no_files,
        stdin: Input::Directory,
        stdout: Output::Pipe,
        stderr: "xzcat: (stdin): Read error: Is a directory\n",
        status: 1,
    },
    Case {
        program: "xzdec",
        args: &[],
        setup: no_files,
        stdin: Input::Directory,
        stdout: Output::Pipe,
        stderr: "xzdec: (stdin): Error reading input file: Is a directory\n",
        status: 1,
    },
    Case {
        program: "xzdec",
        args: &["big.xz"],
        setup: large_compressed_file,
        stdin: Input::Empty,
        stdout: Output::ReadOnly,
        stderr: "xzdec: Cannot write to standard output: Bad file descriptor\n",
        status: 1,
    },
    // Like upstream, output that fits into the buffer of stdout is written only when exiting.
    Case {
        program: "xzdec",
        args: &["b.xz"],
        setup: compressed_file,
        stdin: Input::Empty,
        stdout: Output::ReadOnly,
        stderr: "xzdec: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "lzmadec",
        args: &[],
        setup: no_files,
        stdin: Input::Directory,
        stdout: Output::Pipe,
        stderr: "lzmadec: (stdin): Error reading input file: Is a directory\n",
        status: 1,
    },
    Case {
        program: "lzmainfo",
        args: &[],
        setup: no_files,
        stdin: Input::Directory,
        stdout: Output::Pipe,
        stderr: "lzmainfo: (stdin): Is a directory\n",
        status: 1,
    },
    // Like upstream `tuklib_exit()`, lzmainfo reports a failure to write at the end, unless it
    // has failed otherwise.
    Case {
        program: "lzmainfo",
        args: &["--help"],
        setup: no_files,
        stdin: Input::Empty,
        stdout: Output::ReadOnly,
        stderr: "lzmainfo: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "lzmainfo",
        args: &[],
        setup: no_files,
        stdin: Input::Bytes(b"\x5d\x00\x00\x80\x00\xff\xff\xff\xff\xff\xff\xff\xff"),
        stdout: Output::ReadOnly,
        stderr: "lzmainfo: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "lzmainfo",
        args: &["-", "missing.lzma"],
        setup: no_files,
        stdin: Input::Bytes(b"\x5d\x00\x00\x80\x00\xff\xff\xff\xff\xff\xff\xff\xff"),
        stdout: Output::ReadOnly,
        stderr: "lzmainfo: missing.lzma: No such file or directory\n",
        status: 1,
    },
    // Creating the output file
    Case {
        program: "xz",
        args: &["b.txt"],
        setup: text_file_and_output,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: b.txt.xz: File exists\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-d", "b.xz"],
        setup: compressed_file_and_output,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: b: File exists\n",
        status: 1,
    },
    Case {
        program: "unxz",
        args: &["b.xz"],
        setup: compressed_file_and_output,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "unxz: b: File exists\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-k", long_name!()],
        setup: long_name_file,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: concat!("xz: ", long_name!(), ".xz: File name too long\n"),
        status: 1,
    },
    // Input files that are skipped
    Case {
        program: "xz",
        args: &["b.txt.xz", "b.txz", "-S", ".foo", "b.foo"],
        setup: files_with_suffixes,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: b.txt.xz: File already has '.xz' suffix, skipping\n\
                 xz: b.txz: File already has '.txz' suffix, skipping\n\
                 xz: b.foo: File already has '.foo' suffix, skipping\n",
        status: 2,
    },
    Case {
        program: "lzma",
        args: &["b.lzma"],
        setup: files_with_suffixes,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "lzma: b.lzma: File already has '.lzma' suffix, skipping\n",
        status: 2,
    },
    // Input files that cannot be processed
    Case {
        program: "xz",
        args: &["-d", "missing.xz"],
        setup: no_files,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: missing.xz: No such file or directory\n",
        status: 1,
    },
    Case {
        program: "xzdec",
        args: &["missing.xz"],
        setup: no_files,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xzdec: missing.xz: No such file or directory\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-d", "b.xz"],
        setup: not_compressed_file,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: b.xz: File format not recognized\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-dc", "-", "-"],
        setup: no_files,
        stdin: Input::Bytes(b"not compressed\n"),
        stdout: Output::Pipe,
        stderr: "xz: (stdin): File format not recognized\n\
                 xz: (stdin): File format not recognized\n",
        status: 1,
    },
    // Files that cannot be listed
    Case {
        program: "xz",
        args: &["-l", "empty"],
        setup: empty_file,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: empty: File is empty\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-l", "small"],
        setup: small_file,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: small: Too small to be a valid .xz file\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-l", "b.txt"],
        setup: text_file,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: b.txt: File format not recognized\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-l", "b.xz"],
        setup: truncated_compressed_file,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: b.xz: Compressed data is corrupt\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-l", "--memlimit=1", "b.xz"],
        setup: compressed_file,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: b.xz: Memory usage limit reached\n\
                 xz: 1 MiB of memory is required. The limit is 1 B.\n",
        status: 1,
    },
    // Lists of input file names that cannot be read
    Case {
        program: "xz",
        args: &["-c", "--files0=dir"],
        setup: no_files,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: dir: Error reading filenames: Is a directory\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-c", "--files"],
        setup: no_files,
        stdin: Input::Directory,
        stdout: Output::Pipe,
        stderr: "xz: (stdin): Error reading filenames: Is a directory\n",
        status: 1,
    },
    // Raw data cannot be written to files without a suffix
    Case {
        program: "xz",
        args: &["--format=raw", "b.txt", "c.txt"],
        setup: text_files,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: With --format=raw, --suffix=.SUF is required unless writing to stdout\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-d", "--format=raw", "--files"],
        setup: text_file,
        stdin: Input::Bytes(b"b.txt\n"),
        stdout: Output::Pipe,
        stderr: "xz: With --format=raw, --suffix=.SUF is required unless writing to stdout\n",
        status: 1,
    },
];

/// Checks that upstream's diagnostics and exit status for `case` are `ours`, if the upstream
/// binary is installed in the reference release.
async fn assert_same_as_upstream(case: &Case, ours: &Outcome) {
    let Some(upstream_path) = find_upstream_binary(case.program) else {
        return;
    };
    let upstream = run(case, &BinaryType::system(case.program)).await;
    let programs = [case.program, upstream_path.as_str()];
    assert_eq!(
        (strip_program_names(&ours.stderr, &programs), ours.status),
        (
            strip_program_names(&upstream.stderr, &programs),
            upstream.status
        ),
        "{} {:?} differs from upstream",
        case.program,
        case.args
    );
}

// Test that diagnostics about files and I/O are the same as upstream's.
add_test!(file_and_io_diagnostics_match_upstream, async {
    for case in CASES {
        let ours = run(case, &BinaryType::cargo(case.program)).await;
        assert_eq!(
            (ours.stderr.as_str(), ours.status),
            (case.stderr, Some(case.status)),
            "{} {:?}",
            case.program,
            case.args
        );
        assert_same_as_upstream(case, &ours).await;
    }
});

// Test that failing to remove the existing output file for --force names only that file. The
// reason depends on the platform (EPERM on macOS, EISDIR on Linux), so only the beginning of
// the diagnostic is checked unless upstream is installed.
add_test!(cannot_remove_output_names_only_output, async {
    let case = Case {
        program: "xz",
        args: &["-f", "b.txt"],
        setup: text_file_and_output_directory,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: b.txt.xz: Cannot remove: ",
        status: 1,
    };

    let ours = run(&case, &BinaryType::cargo(case.program)).await;
    assert!(
        ours.stderr.starts_with(case.stderr) && ours.stderr.lines().count() == 1,
        "{}",
        ours.stderr
    );
    assert_eq!(ours.status, Some(case.status));
    assert_same_as_upstream(&case, &ours).await;
});

// Test that failing to create the output file in a directory without write permission names
// only the output file.
add_test!(unwritable_output_directory_names_only_output, async {
    // Permissions don't stop a privileged user from creating the file.
    let probe = tempfile::tempdir().unwrap();
    set_mode(probe.path(), 0o555);
    let privileged = File::create(probe.path().join("probe")).is_ok();
    set_mode(probe.path(), 0o755);
    if privileged {
        return;
    }

    let case = Case {
        program: "xz",
        args: &["ro/b.txt"],
        setup: text_file_in_read_only_directory,
        stdin: Input::Empty,
        stdout: Output::Pipe,
        stderr: "xz: ro/b.txt.xz: Permission denied\n",
        status: 1,
    };

    let ours = run(&case, &BinaryType::cargo(case.program)).await;
    assert_eq!(
        (ours.stderr.as_str(), ours.status),
        (case.stderr, Some(case.status))
    );
    assert_same_as_upstream(&case, &ours).await;
});

/// A command whose diagnostics contain names or option values with non-printable
/// characters, and the diagnostics that upstream prints for it in the C locale and in a
/// UTF-8 locale.
struct MaskCase {
    /// Program to run
    program: &'static str,
    /// Arguments of the program, which need not be valid UTF-8
    args: &'static [&'static [u8]],
    /// Creates the files of the case in its directory
    setup: fn(&Path),
    /// Expected standard error in the C locale, apart from the program name
    c_stderr: &'static str,
    /// Expected standard error in a UTF-8 locale, apart from the program name
    utf8_stderr: &'static str,
    /// Expected exit status
    status: i32,
}

fn empty_unicode_file(dir: &Path) {
    File::create(dir.join("\u{e9}.xz")).unwrap();
}

fn file_with_unicode_suffix(dir: &Path) {
    fs::write(dir.join("x.\u{e9}"), SAMPLE_TEXT).unwrap();
}

const MASK_CASES: &[MaskCase] = &[
    MaskCase {
        program: "xz",
        args: &[
            b"-t",
            b"n\no",
            b"t\x1b[31mr.xz",
            b"\xc3\xa9",
            b"\xff\xfe",
            b"a\xe2\x82",
        ],
        setup: no_files,
        c_stderr: "xz: n?o: No such file or directory\n\
                   xz: t?[31mr.xz: No such file or directory\n\
                   xz: ??: No such file or directory\n\
                   xz: ??: No such file or directory\n\
                   xz: a??: No such file or directory\n",
        utf8_stderr: "xz: n?o: No such file or directory\n\
                      xz: t?[31mr.xz: No such file or directory\n\
                      xz: \u{e9}: No such file or directory\n\
                      xz: ??: No such file or directory\n\
                      xz: a?: No such file or directory\n",
        status: 1,
    },
    MaskCase {
        program: "xzdec",
        args: &[b"\xc3\xa9\x7f"],
        setup: no_files,
        c_stderr: "xzdec: ???: No such file or directory\n",
        utf8_stderr: "xzdec: \u{e9}?: No such file or directory\n",
        status: 1,
    },
    MaskCase {
        program: "xz",
        args: &[b"-l", b"\xc3\xa9.xz"],
        setup: empty_unicode_file,
        c_stderr: "xz: ??.xz: File is empty\n",
        utf8_stderr: "xz: \u{e9}.xz: File is empty\n",
        status: 1,
    },
    MaskCase {
        program: "xz",
        args: &[b"-k", b"-S", b"\xc3\xa9", b"x.\xc3\xa9"],
        setup: file_with_unicode_suffix,
        c_stderr: "xz: x.??: File already has '??' suffix, skipping\n",
        utf8_stderr: "xz: x.\u{e9}: File already has '\u{e9}' suffix, skipping\n",
        status: 2,
    },
    // Like upstream, the bytes of a suffix are used as they are, even if they aren't valid
    // UTF-8, and only when it names a file.
    MaskCase {
        program: "xz",
        args: &[b"-k", b"-S", b"\xa9", b"x.\xc3\xa9"],
        setup: file_with_unicode_suffix,
        c_stderr: "xz: x.??: File already has '?' suffix, skipping\n",
        utf8_stderr: "xz: x.\u{e9}: File already has '?' suffix, skipping\n",
        status: 2,
    },
    MaskCase {
        program: "xz",
        args: &[b"-dk", b"-S", b"\xa9", b"x.\xc3\xa9"],
        setup: file_with_unicode_suffix,
        c_stderr: "xz: x.??: File format not recognized\n",
        utf8_stderr: "xz: x.\u{e9}: File format not recognized\n",
        status: 1,
    },
    MaskCase {
        program: "xz",
        args: &[b"-S", b"\xff\x01/", b"x.\xc3\xa9"],
        setup: file_with_unicode_suffix,
        c_stderr: "xz: ??/: Invalid filename suffix\n",
        utf8_stderr: "xz: ??/: Invalid filename suffix\n",
        status: 1,
    },
    MaskCase {
        program: "xz",
        args: &[b"--files=l\x01\xc3\xa9"],
        setup: no_files,
        c_stderr: "xz: l???: No such file or directory\n",
        utf8_stderr: "xz: l?\u{e9}: No such file or directory\n",
        status: 1,
    },
    MaskCase {
        program: "xz",
        args: &[b"-F", b"\xc3\xa9\x01"],
        setup: no_files,
        c_stderr: "xz: ???: Unknown file format type\n",
        utf8_stderr: "xz: \u{e9}?: Unknown file format type\n",
        status: 1,
    },
    MaskCase {
        program: "xz",
        args: &[b"--lzma2=mf=\xc3\xa9\xc2\x85"],
        setup: no_files,
        c_stderr: "xz: ????: Invalid option value\n",
        utf8_stderr: "xz: \u{e9}?: Invalid option value\n",
        status: 1,
    },
];

/// Returns the name of a UTF-8 locale that exists, if any.
fn utf8_locale() -> Option<&'static str> {
    existing_locale(&[c"C.UTF-8", c"en_US.UTF-8"])
}

/// Returns the first of the locales `names` that exists, if any.
fn existing_locale(names: &[&'static std::ffi::CStr]) -> Option<&'static str> {
    names.iter().find_map(|name| {
        // SAFETY: the name is a valid C string, and the locale is freed only if it exists.
        let locale =
            unsafe { libc::newlocale(libc::LC_CTYPE_MASK, name.as_ptr(), std::ptr::null_mut()) };
        if locale.is_null() {
            return None;
        }
        // SAFETY: the locale exists and isn't used after it is freed.
        unsafe { libc::freelocale(locale) };
        name.to_str().ok()
    })
}

/// Runs `case` with the binary `binary` in the locale `locale` in a new directory and returns
/// its standard error and exit status.
async fn run_masked(case: &MaskCase, binary: &BinaryType, locale: &str) -> Outcome {
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::tempdir().unwrap();
    (case.setup)(dir.path());

    let mut command = tokio::process::Command::from(binary.command());
    let output = command
        .args(case.args.iter().map(|arg| std::ffi::OsStr::from_bytes(arg)))
        .env("LC_ALL", locale)
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    Outcome {
        stderr: String::from_utf8(output.stderr).unwrap(),
        status: output.status.code(),
    }
}

// Test that in a locale whose character set is neither ASCII nor UTF-8, such as ISO-8859-1,
// every byte that isn't a printable ASCII character is masked like in the C locale, so that
// the messages stay valid UTF-8. This deliberately differs from upstream, which prints the
// bytes that are printable characters in that character set as they are. The test is skipped
// if no such locale is installed, but a unit test of `nonprint` pins the masking anyway.
add_test!(non_utf8_locale_is_masked_like_c_locale, async {
    let Some(locale) = existing_locale(&[
        c"en_US.ISO8859-1",
        c"en_US.ISO-8859-1",
        c"en_US.iso88591",
        c"de_DE.ISO8859-1",
    ]) else {
        return;
    };
    for case in MASK_CASES {
        let ours = run_masked(case, &BinaryType::cargo(case.program), locale).await;
        assert_eq!(
            (ours.stderr.as_str(), ours.status),
            (case.c_stderr, Some(case.status)),
            "{} {:?} in {locale}",
            case.program,
            case.args
        );
    }
});

// Test that non-printable characters in names and option values are masked in diagnostics
// like upstream does in the C locale, where so are all bytes of non-ASCII characters, and in
// a UTF-8 locale, if there is one.
add_test!(nonprintable_characters_are_masked_like_upstream, async {
    let locales = std::iter::once(("C", false)).chain(utf8_locale().map(|name| (name, true)));
    for (locale, utf8) in locales {
        for case in MASK_CASES {
            let ours = run_masked(case, &BinaryType::cargo(case.program), locale).await;
            let expected = if utf8 {
                case.utf8_stderr
            } else {
                case.c_stderr
            };
            assert_eq!(
                (ours.stderr.as_str(), ours.status),
                (expected, Some(case.status)),
                "{} {:?} in {locale}",
                case.program,
                case.args
            );

            let Some(upstream_path) = find_upstream_binary(case.program) else {
                continue;
            };
            let upstream = run_masked(case, &BinaryType::system(case.program), locale).await;
            let programs = [case.program, upstream_path.as_str()];
            assert_eq!(
                (strip_program_names(&ours.stderr, &programs), ours.status),
                (
                    strip_program_names(&upstream.stderr, &programs),
                    upstream.status
                ),
                "{} {:?} in {locale} differs from upstream",
                case.program,
                case.args
            );
        }
    }
});

/// Runs `xz` as `binary` in `dir` with the suffix `.\xff` and the arguments `args` and
/// returns its standard error without the program name and its exit status.
async fn run_with_non_utf8_suffix(binary: &BinaryType, dir: &Path, args: &[&[u8]]) -> Outcome {
    use std::os::unix::ffi::OsStrExt;

    let output = tokio::process::Command::from(binary.command())
        .arg("-S")
        .arg(std::ffi::OsStr::from_bytes(b".\xff"))
        .args(args.iter().map(|arg| std::ffi::OsStr::from_bytes(arg)))
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    Outcome {
        stderr: strip_program_names(&stderr, &["xz", binary.get_path().as_str()]),
        status: output.status.code(),
    }
}

// Test that, like upstream, a suffix that isn't valid UTF-8 is appended to the name of the
// compressed file as it is, and removed from it when decompressing. Filesystems that refuse
// such a name, like APFS, make creating the file fail as they do for upstream.
add_test!(non_utf8_suffix_names_the_output_file, async {
    let binaries = std::iter::once(BinaryType::cargo("xz"))
        .chain(find_upstream_binary("xz").map(|_| BinaryType::system("xz")));
    let mut outcomes = Vec::new();
    for binary in binaries {
        let dir = tempfile::tempdir().unwrap();
        text_file(dir.path());

        let compressed = run_with_non_utf8_suffix(&binary, dir.path(), &[b"b.txt"]).await;
        if compressed.status == Some(0) {
            assert!(!dir.path().join("b.txt").exists());
            let decompressed =
                run_with_non_utf8_suffix(&binary, dir.path(), &[b"-d", b"b.txt.\xff"]).await;
            assert_eq!(
                (decompressed.stderr.as_str(), decompressed.status),
                ("", Some(0))
            );
            assert_eq!(
                fs::read(dir.path().join("b.txt")).unwrap(),
                SAMPLE_TEXT.as_bytes()
            );
        } else {
            assert_eq!(
                (compressed.stderr.as_str(), compressed.status),
                ("b.txt.?: Illegal byte sequence", Some(1))
            );
            assert!(dir.path().join("b.txt").exists());
        }
        outcomes.push((compressed.stderr, compressed.status));
    }
    if let [ours, upstream] = outcomes.as_slice() {
        assert_eq!(ours, upstream, "differs from upstream");
    }
});
