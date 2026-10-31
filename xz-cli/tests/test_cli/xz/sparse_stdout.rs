//! Tests of the sparse output written to standard output that is a regular file.
//!
//! Like upstream `xz`, decompressed data is written to such a standard output by seeking over
//! blocks of zeros, also when the file is opened for appending, but not when writing doesn't
//! start at the end of the file. If the upstream binary of the reference release is installed,
//! it is run the same way, and it must write the same output, sparsely if ours does. Whether
//! the output is sparse is checked only if the file system creates holes.

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

use crate::common::{find_upstream_binary, BinaryType, SAMPLE_TEXT};
use crate::MB;

/// How a binary is run.
struct Run<'a> {
    /// Name of the binary
    name: &'static str,
    /// Arguments of the binary
    args: &'a [&'a str],
    /// File in the directory of the test that standard input is read from, if any
    stdin: Option<&'a str>,
}

impl Run<'_> {
    /// Runs our binary or, if `upstream` is the path of the upstream one, that binary in
    /// `dir`, writing its standard output to `stdout`.
    fn output(&self, upstream: Option<&str>, dir: &Path, stdout: &File) -> Output {
        let mut command = match upstream {
            None => BinaryType::cargo(self.name).command(),
            Some(path) => Command::new(path),
        };
        let stdin = match self.stdin {
            Some(name) => Stdio::from(File::open(dir.join(name)).unwrap()),
            None => Stdio::null(),
        };
        command
            .args(self.args)
            .current_dir(dir)
            .stdin(stdin)
            .stdout(stdout.try_clone().unwrap())
            .stderr(Stdio::piped())
            .output()
            .unwrap()
    }
}

/// What a binary has written to its output file.
#[derive(PartialEq)]
struct Written {
    contents: Vec<u8>,
    /// Whether much less space than the data takes up has been allocated for the file, if
    /// the file system creates holes
    sparse: Option<bool>,
}

/// The length of the runs of zeros in the data, which is long enough for APFS to create holes
/// for them.
const ZEROS: usize = 32 * MB;

/// Returns data with a long run of zeros between some text, which is written sparsely.
fn sparse_data() -> Vec<u8> {
    let mut data = SAMPLE_TEXT.as_bytes().to_vec();
    data.resize(data.len() + ZEROS, 0);
    data.extend_from_slice(SAMPLE_TEXT.as_bytes());
    data
}

/// Creates the compressed file `data.xz` with `data` in a new directory.
fn compressed_file(data: &[u8]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    fs::write(&path, data).unwrap();
    let status = BinaryType::cargo("xz")
        .command()
        .args(["-T1", "-k"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    dir
}

/// Returns the number of bytes allocated for the file `path`.
fn allocated(path: &Path) -> u64 {
    fs::metadata(path).unwrap().blocks() * 512
}

/// Returns whether the file system of `dir` creates holes when a file is written sparsely.
fn supports_holes(dir: &Path) -> bool {
    let path = dir.join("probe");
    let mut file = File::create(&path).unwrap();
    file.write_all(SAMPLE_TEXT.as_bytes()).unwrap();
    file.seek(SeekFrom::Current(ZEROS as i64)).unwrap();
    file.write_all(SAMPLE_TEXT.as_bytes()).unwrap();
    drop(file);
    let holes = allocated(&path) < MB as u64;
    fs::remove_file(&path).unwrap();
    holes
}

/// Performs `run` with our binary and, if it is installed, the upstream one in `dir`, writing
/// the standard output to the file `out` that `open` opens, and returns what our binary has
/// written after checking that upstream has written the same. The file is removed after each
/// run.
///
/// `check` checks the output of each run and the file it has written to, which is still
/// open.
fn run_compared(
    run: &Run<'_>,
    dir: &Path,
    open: impl Fn(&Path) -> File,
    check: impl Fn(&Output, &File),
) -> Written {
    let holes = supports_holes(dir);
    let path = dir.join("out");
    let upstream = find_upstream_binary(run.name);
    let mut ours = None;
    for binary in [Some(None), upstream.as_deref().map(Some)]
        .into_iter()
        .flatten()
    {
        let stdout = open(&path);
        let output = run.output(binary, dir, &stdout);
        check(&output, &stdout);
        drop(stdout);
        let written = Written {
            contents: fs::read(&path).unwrap(),
            sparse: holes.then(|| allocated(&path) < MB as u64),
        };
        fs::remove_file(&path).unwrap();
        match &ours {
            None => ours = Some(written),
            Some(ours) => assert!(
                *ours == written,
                "{} {:?}: upstream has written {} bytes (sparse: {:?}) instead of {} ({:?})",
                run.name,
                run.args,
                written.contents.len(),
                written.sparse,
                ours.contents.len(),
                ours.sparse,
            ),
        }
    }
    ours.unwrap()
}

/// Checks that the run has succeeded without messages.
fn succeeded(output: &Output) {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

/// Returns the status flags of `file`.
fn status_flags(file: &File) -> libc::c_int {
    // SAFETY: fcntl() with F_GETFL has no memory safety requirements.
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    assert_ne!(flags, -1);
    flags
}

// Test that decompressing to standard output that is a new regular file writes it sparsely,
// also from standard input, with `xzcat` and for several files, unless sparse output is
// disabled.
#[test]
fn decompressing_to_regular_stdout_is_sparse() {
    let data = sparse_data();
    let twice = [&data[..], &data[..]].concat();
    let dir = compressed_file(&data);

    for (name, args, stdin, expected, sparse) in [
        ("xz", &["-dc", "data.xz"][..], None, &data, true),
        ("xz", &["-d"], Some("data.xz"), &data, true),
        ("xz", &["-dc", "data.xz", "data.xz"], None, &twice, true),
        ("xzcat", &["data.xz"], None, &data, true),
        ("xz", &["-dc", "--no-sparse", "data.xz"], None, &data, false),
    ] {
        let run = Run { name, args, stdin };
        let written = run_compared(
            &run,
            dir.path(),
            |path| File::create(path).unwrap(),
            |output, _| succeeded(output),
        );
        assert!(
            written.contents == *expected,
            "{name} {args:?}: wrong output"
        );
        if let Some(is_sparse) = written.sparse {
            assert_eq!(is_sparse, sparse, "{name} {args:?}: wrong allocation");
        }
    }
}

// Test that the output is written sparsely at the end of a file opened for appending, even
// if its position is elsewhere, and that like upstream, `O_APPEND` is turned off only while
// the output is written.
#[test]
fn appending_to_stdout_is_sparse() {
    let data = sparse_data();
    let dir = compressed_file(&data);
    let run = Run {
        name: "xz",
        args: &["-dc", "data.xz"],
        stdin: None,
    };

    let written = run_compared(
        &run,
        dir.path(),
        |path| {
            fs::write(path, b"prefix").unwrap();
            let mut file = OpenOptions::new().append(true).open(path).unwrap();
            file.seek(SeekFrom::Start(0)).unwrap();
            file
        },
        |output, file| {
            succeeded(output);
            let flags = status_flags(file);
            assert_ne!(flags & libc::O_APPEND, 0, "O_APPEND hasn't been restored");
            assert_eq!(flags & libc::O_NONBLOCK, 0, "O_NONBLOCK has been left set");
            (&*file).write_all(b"suffix").unwrap();
        },
    );

    let expected = [&b"prefix"[..], &data, b"suffix"].concat();
    assert!(written.contents == expected, "wrong output");
    assert_ne!(written.sparse, Some(false), "output isn't sparse");
}

// Test that the output isn't written sparsely if writing doesn't start at the end of the
// file, so that the data that it overwrites isn't left where the output has zeros.
#[test]
fn stdout_before_end_of_file_is_not_sparse() {
    let data = sparse_data();
    let dir = compressed_file(&data);
    let run = Run {
        name: "xz",
        args: &["-dc", "data.xz"],
        stdin: None,
    };

    let written = run_compared(
        &run,
        dir.path(),
        |path| {
            fs::write(path, vec![b'x'; data.len() + 100]).unwrap();
            OpenOptions::new().write(true).open(path).unwrap()
        },
        |output, _| succeeded(output),
    );

    let expected = [&data[..], &[b'x'; 100]].concat();
    assert!(written.contents == expected, "wrong output");
}

// Test that if decompressing fails, the zeros decoded into the last incomplete block are
// written like upstream does, so that the output is the same as without sparse output.
#[test]
fn failed_decompression_writes_decoded_zeros() {
    let mut data = SAMPLE_TEXT.as_bytes().to_vec();
    data.resize(data.len() + ZEROS, 0);
    let dir = compressed_file(&data);

    // Cut the compressed data of the zeros so that decoding stops within them, before the
    // last block of the output.
    let compressed = fs::read(dir.path().join("data.xz")).unwrap();
    fs::write(
        dir.path().join("truncated.xz"),
        &compressed[..compressed.len() - 200],
    )
    .unwrap();

    let failed = |output: &Output, _: &File| {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    };
    let mut outputs = Vec::new();
    for args in [
        &["-dc", "truncated.xz"][..],
        &["-dc", "--no-sparse", "truncated.xz"],
    ] {
        let run = Run {
            name: "xz",
            args,
            stdin: None,
        };
        let written = run_compared(&run, dir.path(), |path| File::create(path).unwrap(), failed);
        outputs.push(written.contents);
    }

    let decoded = outputs[0].len();
    assert!(
        decoded > MB && decoded < data.len() && decoded % 8192 != 0,
        "{decoded} bytes decoded"
    );
    assert!(outputs[0] == data[..decoded], "wrong output");
    assert!(
        outputs[0] == outputs[1],
        "output differs without sparse output"
    );
}
