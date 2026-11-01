//! Tests of the tools started with standard input, output or error closed.
//!
//! Like upstream `xz`, which opens `/dev/null` as each closed one in the direction opposite
//! to its use, and `xzdec` and `lzmainfo`, which leave them closed, reading and writing
//! them fails with `EBADF`, which is reported, instead of reading nothing and discarding
//! the output. The cases share one directory with the files that they read. If the upstream
//! binary of the same name is installed in the reference release, it is run the same way
//! and its diagnostics and exit status must be the same. The wrappers write their own output
//! to standard output directly too, so that failing to write it to closed standard output
//! is reported and changes their exit status like upstream.

use std::fs;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Stdio;

use crate::add_test;
use crate::common::{
    find_upstream_binary, strip_program_names, write_script, BinaryType, SAMPLE_TEXT,
};

/// A command run with some standard streams closed, and what upstream does then.
struct Case {
    /// Program to run
    program: &'static str,
    /// Arguments of the program
    args: &'static [&'static str],
    /// File descriptors of the standard streams that are closed
    closed: &'static [libc::c_int],
    /// Expected standard output, if it is checked and isn't closed
    stdout: Option<&'static str>,
    /// Expected standard error, which is empty if it is closed and is the same as upstream's
    /// apart from the program name
    stderr: &'static str,
    /// Expected exit status
    status: i32,
}

/// A search of xzgrep run with standard output closed, whose own output then fails to be
/// written.
///
/// Like `printf ... || exit 2` and `printf ... || r=2`, failing to print the name of a file
/// is reported like the shell does and makes the exit status 2, and like the `sed` of
/// upstream, failing to write the prefixed output makes it at least 2. The message of that
/// `sed` depends on its implementation (e.g. `sed: stdout: Bad file descriptor`), so it isn't
/// reproduced. Before searching files, upstream xzgrep runs `exec 3>&1`, which fails with
/// status 1 in some shells (e.g. bash) since standard output is open only for reading, and
/// succeeds in others, so the exit status isn't compared with upstream's.
struct GrepCase {
    /// Arguments of xzgrep
    args: &'static [&'static str],
    /// Expected standard error
    stderr: &'static str,
    /// Whether `GREP` is set to a `grep` that doesn't support `--label`, so that xzgrep
    /// prefixes its output with the file names itself
    grep_without_label: bool,
}

/// The output and exit status of running a case.
struct Outcome {
    stdout: String,
    stderr: String,
    status: Option<i32>,
}

/// Runs our `xz` with `args`, giving it `data` on stdin, and returns its output.
fn xz(args: &[&str], data: &[u8]) -> Vec<u8> {
    let mut child = BinaryType::cargo("xz")
        .command()
        .args(args)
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

/// Creates the files that the cases use in `dir`: `b.xz` and `b.lzma` with [`SAMPLE_TEXT`]
/// compressed, `full.xz` with 4096 bytes compressed, which is more than `BUFSIZ` on macOS
/// and as much as the usual preferred block size of a file, and `empty.xz` with nothing
/// compressed.
fn setup(dir: &Path) {
    let text = SAMPLE_TEXT.as_bytes();
    fs::write(dir.join("b.xz"), xz(&["-c"], text)).unwrap();
    fs::write(dir.join("full.xz"), xz(&["-c"], &[b'x'; 4096])).unwrap();
    fs::write(dir.join("b.lzma"), xz(&["-c", "--format=lzma"], text)).unwrap();
    fs::write(dir.join("empty.xz"), xz(&["-c"], b"")).unwrap();
    let grep = dir.join(GREP_WITHOUT_LABEL);
    write_script(
        &grep,
        "case \"$*\" in *--label*) exit 2;; esac\nexec grep \"$@\"\n",
    );
}

/// Name of the script in the directory of the cases that runs `grep` but fails if `--label`
/// is given.
const GREP_WITHOUT_LABEL: &str = "grep-without-label";

/// Runs `case` with the binary `binary` in `dir`.
async fn run(case: &Case, binary: &BinaryType, dir: &Path) -> Outcome {
    let mut command = binary.command();
    command.args(case.args);
    run_closed(command, case.closed, dir).await
}

/// Runs `command` in `dir` with the standard streams `closed` closed.
async fn run_closed(
    mut command: std::process::Command,
    closed: &'static [libc::c_int],
    dir: &Path,
) -> Outcome {
    command
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: close() is async-signal-safe.
    unsafe {
        command.pre_exec(move || {
            for &fd in closed {
                if libc::close(fd) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let output = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    Outcome {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        status: output.status.code(),
    }
}

const STDIN: libc::c_int = libc::STDIN_FILENO;
const STDOUT: libc::c_int = libc::STDOUT_FILENO;
const STDERR: libc::c_int = libc::STDERR_FILENO;

const CASES: &[Case] = &[
    // xz opens /dev/null for reading only as closed stdout, so writing to it fails.
    Case {
        program: "xz",
        args: &["-dc", "b.xz"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "xz: (stdout): Write error: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xzcat",
        args: &["b.xz"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "xzcat: (stdout): Write error: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-l", "b.xz"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "xz: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["--robot", "-l", "b.xz"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "xz: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["--version"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "xz: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["--robot", "--info-memory"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "xz: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-lvv", "b.xz"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "xz: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    // The statistics of --verbose are printed before the error message and again when the
    // file is done.
    Case {
        program: "xz",
        args: &["-dcv", "-T1", "b.xz"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "b.xz: 99.9 %, 108 B / 43 B = 2.512\n\
                 xz: (stdout): Write error: Bad file descriptor\n\
                 b.xz: 99.9 %, 108 B / 43 B = 2.512\n",
        status: 1,
    },
    // Nothing written to closed stdout is no error.
    Case {
        program: "xz",
        args: &["-t", "b.xz"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "",
        status: 0,
    },
    // xz opens /dev/null for writing only as closed stdin, so reading it fails instead of
    // reading no data.
    Case {
        program: "xz",
        args: &["-c"],
        closed: &[STDIN],
        stdout: Some(""),
        stderr: "xz: (stdin): Read error: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-t"],
        closed: &[STDIN],
        stdout: Some(""),
        stderr: "xz: (stdin): Read error: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-dc", "b.xz", "-"],
        closed: &[STDIN],
        stdout: Some(SAMPLE_TEXT),
        stderr: "xz: (stdin): Read error: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-c", "-T1", "--flush-timeout=100"],
        closed: &[STDIN],
        stdout: Some(""),
        stderr: "xz: (stdin): Read error: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-k", "--files"],
        closed: &[STDIN],
        stdout: Some(""),
        stderr: "xz: (stdin): Error reading filenames: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-t", "--files0"],
        closed: &[STDIN],
        stdout: Some(""),
        stderr: "xz: (stdin): Error reading filenames: Bad file descriptor\n",
        status: 1,
    },
    // A message that xz fails to print to closed stderr makes the exit status an error.
    Case {
        program: "xz",
        args: &["-tv", "b.xz"],
        closed: &[STDERR],
        stdout: Some(""),
        stderr: "",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-dc", "--block-list=1", "b.xz"],
        closed: &[STDERR],
        stdout: Some(SAMPLE_TEXT),
        stderr: "",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-tvv", "-T1", "b.xz"],
        closed: &[STDERR],
        stdout: Some(""),
        stderr: "",
        status: 1,
    },
    Case {
        program: "xz",
        args: &["-t", "b.xz"],
        closed: &[STDERR],
        stdout: Some(""),
        stderr: "",
        status: 0,
    },
    Case {
        program: "xz",
        args: &["-dc", "b.xz"],
        closed: &[STDIN, STDOUT, STDERR],
        stdout: None,
        stderr: "",
        status: 1,
    },
    // xzdec and lzmainfo leave them closed, and like upstream `tuklib_exit()`, closing stdout
    // or stderr that is closed fails.
    Case {
        program: "xzdec",
        args: &[],
        closed: &[STDIN],
        stdout: Some(""),
        stderr: "xzdec: (stdin): Error reading input file: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xzdec",
        args: &["empty.xz"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "xzdec: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xzdec",
        args: &["-qq", "empty.xz"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "",
        status: 1,
    },
    // Like upstream, output that fits into the buffer of stdout is written only when exiting.
    Case {
        program: "xzdec",
        args: &["b.xz"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "xzdec: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xzdec",
        args: &["-qq", "b.xz"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "",
        status: 1,
    },
    Case {
        program: "lzmadec",
        args: &["b.lzma"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "lzmadec: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    // Like upstream, where the input file gets the closed file descriptor of stdout, the
    // buffer of stdout has the size chosen for the input file, and a full buffer is written
    // only when exiting if no more output follows.
    Case {
        program: "xzdec",
        args: &["full.xz"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "xzdec: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xzdec",
        args: &["--version"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "xzdec: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "xzdec",
        args: &["b.xz"],
        closed: &[STDERR],
        stdout: Some(SAMPLE_TEXT),
        stderr: "",
        status: 1,
    },
    Case {
        program: "lzmadec",
        args: &["b.lzma"],
        closed: &[STDERR],
        stdout: Some(SAMPLE_TEXT),
        stderr: "",
        status: 1,
    },
    Case {
        program: "lzmainfo",
        args: &[],
        closed: &[STDIN],
        stdout: Some(""),
        stderr: "lzmainfo: (stdin): Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "lzmainfo",
        args: &["b.lzma"],
        closed: &[STDOUT],
        stdout: None,
        stderr: "lzmainfo: Writing to standard output failed: Bad file descriptor\n",
        status: 1,
    },
    Case {
        program: "lzmainfo",
        args: &["--help"],
        closed: &[STDERR],
        stdout: None,
        stderr: "",
        status: 1,
    },
];

// Test that the tools report reading and writing closed standard streams like upstream.
add_test!(closed_standard_streams_match_upstream, async {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());
    for case in CASES {
        let ours = run(case, &BinaryType::cargo(case.program), dir.path()).await;
        assert_eq!(
            (ours.stderr.as_str(), ours.status),
            (case.stderr, Some(case.status)),
            "{} {:?} with {:?} closed",
            case.program,
            case.args,
            case.closed
        );
        if let Some(stdout) = case.stdout {
            assert_eq!(ours.stdout, stdout, "{} {:?}", case.program, case.args);
        }

        let Some(upstream_path) = find_upstream_binary(case.program) else {
            continue;
        };
        let upstream = run(case, &BinaryType::system(case.program), dir.path()).await;
        let programs = [case.program, upstream_path.as_str()];
        assert_eq!(
            (strip_program_names(&ours.stderr, &programs), ours.status),
            (
                strip_program_names(&upstream.stderr, &programs),
                upstream.status
            ),
            "{} {:?} with {:?} closed differs from upstream",
            case.program,
            case.args,
            case.closed
        );
    }
});

const GREP_CASES: &[GrepCase] = &[
    GrepCase {
        args: &["-l", "x", "full.xz"],
        stderr: "xzgrep: printf: write error: Bad file descriptor\n",
        grep_without_label: false,
    },
    GrepCase {
        args: &["-L", "zzz", "b.xz"],
        stderr: "xzgrep: printf: write error: Bad file descriptor\n",
        grep_without_label: false,
    },
    GrepCase {
        args: &["x", "full.xz", "empty.xz"],
        stderr: "",
        grep_without_label: true,
    },
];

/// Removes the line number that bash puts after `$0` in its messages from the start of each
/// line of `stderr`, which [`strip_program_names`] has removed `$0` from.
fn strip_shell_line_numbers(stderr: &str) -> String {
    stderr
        .lines()
        .map(|line| {
            line.strip_prefix("line ")
                .and_then(|rest| rest.split_once(": "))
                .filter(|(number, _)| number.bytes().all(|byte| byte.is_ascii_digit()))
                .map_or(line, |(_, message)| message)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// Test that the wrappers report failing to write their own output to closed stdout like the
// shell running the upstream script, apart from the line number that bash adds, and with the
// exit status of upstream.
add_test!(wrappers_fail_to_write_closed_stdout, async {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path());

    // Like `printf ... || exit 2` in upstream, failing to print the help or the version makes
    // the exit status 2.
    for program in ["xzgrep", "xzdiff", "xzcmp", "xzless", "xzmore"] {
        for option in ["--help", "--version"] {
            let run = |binary: BinaryType| {
                let mut command = binary.command();
                command.arg(option);
                run_closed(command, &[STDOUT], dir.path())
            };
            let what = format!("{program} {option}");
            let ours = run(BinaryType::cargo(program)).await;
            let stderr = format!("{program}: printf: write error: Bad file descriptor\n");
            assert_eq!(
                (ours.stderr.as_str(), ours.status),
                (stderr.as_str(), Some(2)),
                "{what}"
            );

            if let Some(upstream_path) = find_upstream_binary(program) {
                let upstream = run(BinaryType::system(program)).await;
                let programs = [program, upstream_path.as_str()];
                assert_eq!(
                    (strip_program_names(&ours.stderr, &programs), ours.status),
                    (
                        strip_shell_line_numbers(&strip_program_names(&upstream.stderr, &programs)),
                        upstream.status
                    ),
                    "{what} differs from upstream"
                );
            }
        }
    }

    // Like `printf` without `|| exit` in upstream, failing to print the header of a file is
    // reported, and the file is still shown.
    let run = |binary: BinaryType| {
        let mut command = binary.command();
        command.arg("b.xz").env("PAGER", "cat");
        run_closed(command, &[STDOUT], dir.path())
    };
    let ours = run(BinaryType::cargo("xzmore")).await;
    assert_eq!(ours.status, Some(0), "{}", ours.stderr);
    assert!(
        ours.stderr
            .starts_with("xzmore: printf: write error: Bad file descriptor\ncat: "),
        "{}",
        ours.stderr
    );
    if let Some(upstream_path) = find_upstream_binary("xzmore") {
        let upstream = run(BinaryType::system("xzmore")).await;
        let programs = ["xzmore", upstream_path.as_str()];
        assert_eq!(
            (strip_program_names(&ours.stderr, &programs), ours.status),
            (
                strip_shell_line_numbers(&strip_program_names(&upstream.stderr, &programs)),
                upstream.status
            ),
            "xzmore b.xz differs from upstream"
        );
    }

    let grep = dir.path().join(GREP_WITHOUT_LABEL);
    for case in GREP_CASES {
        let mut command = BinaryType::cargo("xzgrep").command();
        command.args(case.args);
        if case.grep_without_label {
            command.env("GREP", &grep);
        }
        let ours = run_closed(command, &[STDOUT], dir.path()).await;
        assert_eq!(
            (ours.stderr.as_str(), ours.status),
            (case.stderr, Some(2)),
            "xzgrep {:?}",
            case.args
        );
    }
});
