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

    let mut child = std::process::Command::new(BinaryType::cargo("xz").get_path())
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

/// Runs `case` with the binary `path` in a new directory.
async fn run(case: &Case, path: &str) -> Outcome {
    let dir = tempfile::tempdir().unwrap();
    (case.setup)(dir.path());
    fs::create_dir(dir.path().join("dir")).unwrap();

    let mut command = tokio::process::Command::new(path);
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
    let upstream = run(case, &upstream_path).await;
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
        let ours = run(case, &BinaryType::cargo(case.program).get_path()).await;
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

    let ours = run(&case, &BinaryType::cargo(case.program).get_path()).await;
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

    let ours = run(&case, &BinaryType::cargo(case.program).get_path()).await;
    assert_eq!(
        (ours.stderr.as_str(), ours.status),
        (case.stderr, Some(case.status))
    );
    assert_same_as_upstream(&case, &ours).await;
});
