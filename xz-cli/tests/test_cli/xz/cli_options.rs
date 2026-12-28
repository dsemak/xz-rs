use std::io::{ErrorKind, Write};
use std::path::Path;
use std::process::{self, Stdio};

use crate::add_test;
use crate::common::{
    assert_generated_roundtrip, generate_random_data, generated_abc, generated_random,
    generated_text, BinaryType, Fixture, SAMPLE_TEXT,
};
use crate::{KB, MB};

// Every preset level from 0 to 9 round-trips.
add_test!(compression_levels, async {
    const FILE_NAME: &str = "levels_test.txt";
    let data = generate_random_data(MB);

    for level in 0..=9 {
        let mut fixture = Fixture::with_file(FILE_NAME, &data);

        let file_path = fixture.path(FILE_NAME);
        let compressed_path = fixture.compressed_path(FILE_NAME);

        let output = fixture
            .run_cargo("xz", &[&format!("-{level}"), "-k", &file_path])
            .await;
        assert!(output.status.success());

        fixture.remove_file(FILE_NAME);

        let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
        assert!(output.status.success());

        fixture.assert_files(&[FILE_NAME], &[&data]);
    }
});

// Data compressed with various thread counts round-trips.
add_test!(thread_option, async {
    const FILE_NAME: &str = "thread_test.txt";
    let data = generate_random_data(MB);

    for threads in [1, 2, 4] {
        let mut fixture = Fixture::with_file(FILE_NAME, &data);

        let file_path = fixture.path(FILE_NAME);
        let compressed_path = fixture.compressed_path(FILE_NAME);

        let output = fixture
            .run_cargo("xz", &[&format!("-T{threads}"), "-k", &file_path])
            .await;
        assert!(output.status.success());

        let output = fixture
            .run_cargo("xz", &["-d", "-f", &compressed_path])
            .await;
        assert!(output.status.success());

        fixture.assert_files(&[FILE_NAME], &[&data]);
    }
});

// Compression succeeds under a memory limit by shrinking the dictionary.
add_test!(memory_limit_option, async {
    const FILE_NAME: &str = "memory_test.txt";
    let data = generate_random_data(4 * MB);

    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // The default preset fits this limit only with a smaller dictionary.
    let output = fixture
        .run_cargo("xz", &["-M", "50MiB", "-k", &file_path])
        .await;
    assert!(output.status.success());

    let output = fixture
        .run_cargo("xz", &["-d", "-f", &compressed_path])
        .await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[&data]);
});

// The generated `abc` data of the upstream test suite round-trips with every preset and
// filter chain of that suite.
add_test!(upstream_generated_abc_roundtrip, async {
    let data = generated_abc();
    assert_generated_roundtrip("compress_generated_abc", &data).await;
});

// The generated `random` data of the upstream test suite round-trips with every preset and
// filter chain of that suite.
add_test!(upstream_generated_random_roundtrip, async {
    let data = generated_random();
    assert_generated_roundtrip("compress_generated_random", &data).await;
});

// The generated `text` data of the upstream test suite round-trips with every preset and
// filter chain of that suite.
add_test!(upstream_generated_text_roundtrip, async {
    let data = generated_text();
    assert_generated_roundtrip("compress_generated_text", &data).await;
});

// `--lzma1` with `--format=lzma` round-trips.
add_test!(lzma1_options_roundtrip, async {
    const FILE_NAME: &str = "lzma1.txt";

    let data = b"hello";
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let lzma_path = fixture.lzma_path(FILE_NAME);

    let opts = "dict=1MiB,lc=4,lp=0,pb=2,mode=fast,mf=hc4,nice=64,depth=128";
    let output = fixture
        .run_cargo(
            "xz",
            &[
                "--format=lzma",
                &format!("--lzma1={opts}"),
                "-k",
                &file_path,
            ],
        )
        .await;
    assert!(output.status.success(), "xz failed: {}", output.stderr);
    assert!(fixture.file_exists("lzma1.txt.lzma"));

    fixture.remove_file(FILE_NAME);

    let output = fixture.run_cargo("unlzma", &[&lzma_path]).await;
    assert!(output.status.success(), "unlzma failed: {}", output.stderr);
    fixture.assert_files(&[FILE_NAME], &[data]);
});

// An out-of-range `--lzma1` option is rejected.
add_test!(lzma1_options_invalid_rejected, async {
    const FILE_NAME: &str = "lzma1_invalid.txt";

    let data = b"hello";
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    let output = fixture
        .run_cargo("xz", &["--format=lzma", "--lzma1=lc=9", "-k", &file_path])
        .await;
    assert!(!output.status.success());
    assert!(
        output.stderr.contains("lzma1") || output.stderr.contains("lc"),
        "unexpected stderr: {}",
        output.stderr
    );
});

// -v prints something when compressing and decompressing.
add_test!(verbose_option, async {
    const FILE_NAME: &str = "verbose_test.txt";
    let data = generate_random_data(KB);

    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-v", "-k", &file_path]).await;
    assert!(output.status.success());

    assert!(!output.stderr.is_empty() || !output.stdout.is_empty());

    fixture.remove_file(FILE_NAME);

    let output = fixture
        .run_cargo("xz", &["-v", "-d", &compressed_path])
        .await;
    assert!(output.status.success());
    assert!(!output.stderr.is_empty() || !output.stdout.is_empty());
});

// -q prints nothing on success.
add_test!(quiet_option, async {
    const FILE_NAME: &str = "quiet_test.txt";
    let data = generate_random_data(KB);

    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-q", &file_path]).await;
    assert!(output.status.success());

    assert!(output.stderr.is_empty());
});

// -qq prints nothing on success.
add_test!(double_quiet_option, async {
    const FILE_NAME: &str = "double_quiet_test.txt";
    let data = generate_random_data(KB);

    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-qq", &file_path]).await;
    assert!(output.status.success());

    assert!(output.stderr.is_empty());
    assert!(output.stdout.is_empty());
});

// -q still prints errors.
add_test!(quiet_does_not_suppress_errors, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let missing = fixture.path("this-file-does-not-exist.txt");
    let output = fixture.run_cargo("xz", &["-q", &missing]).await;

    assert!(!output.status.success());
    assert!(!output.stderr.is_empty());
});

// -qq suppresses error messages but not the failure status.
add_test!(double_quiet_suppresses_errors, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let missing = fixture.path("this-file-does-not-exist.txt");
    let output = fixture.run_cargo("xz", &["-qq", &missing]).await;

    assert!(!output.status.success());
    assert!(output.stderr.is_empty());
});

// -q suppresses warnings such as "already has .xz suffix, skipping".
add_test!(quiet_suppresses_already_has_suffix_warning, async {
    const FILE_NAME: &str = "already_warning.xz";
    let data = generate_random_data(KB);

    let mut fixture = Fixture::with_file(FILE_NAME, &data);
    let file_path = fixture.path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-q", &file_path]).await;
    assert!(!output.status.success());
    assert!(output.stderr.is_empty());
});

// -Q/--no-warn still prints warnings but keeps them from affecting the exit status; errors
// still exit with status 1.
add_test!(no_warn_keeps_warnings_from_affecting_exit_status, async {
    let mut fixture = Fixture::with_file("already.xz", b"data");
    std::fs::create_dir(fixture.path("dir")).unwrap();
    let dir = fixture.path("dir");
    let already = fixture.path("already.xz");
    let missing = fixture.path("missing");

    for flag in ["-Q", "--no-warn"] {
        let output = fixture.run_cargo("xz", &[flag, &dir, &already]).await;
        assert_eq!(
            output.status.code(),
            Some(0),
            "xz {flag}: {}",
            output.stderr
        );
        assert!(
            output.stderr.contains("dir: Is a directory, skipping"),
            "unexpected stderr: {}",
            output.stderr
        );
        assert!(
            output.stderr.contains("already.xz: ") && output.stderr.contains("suffix"),
            "unexpected stderr: {}",
            output.stderr
        );

        let output = fixture.run_cargo("xz", &["-l", flag, &dir]).await;
        assert_eq!(
            output.status.code(),
            Some(0),
            "xz -l {flag}: {}",
            output.stderr
        );
        assert!(
            output.stderr.contains("dir: Is a directory, skipping"),
            "unexpected stderr: {}",
            output.stderr
        );

        let output = fixture.run_cargo("xz", &[flag, &dir, &missing]).await;
        assert_eq!(
            output.status.code(),
            Some(1),
            "xz {flag}: {}",
            output.stderr
        );
    }
});

// Several files named on the command line are all compressed.
add_test!(multiple_files, async {
    const FILE_1: &str = "file1.txt";
    const FILE_2: &str = "file2.txt";
    const FILE_3: &str = "file3.txt";

    let data1 = generate_random_data(KB);
    let data2 = generate_random_data(KB);
    let data3 = generate_random_data(KB);

    let mut fixture = Fixture::with_files(&[FILE_1, FILE_2, FILE_3], &[&data1, &data2, &data3]);

    let file_path_1 = fixture.path(FILE_1);
    let file_path_2 = fixture.path(FILE_2);
    let file_path_3 = fixture.path(FILE_3);

    let output = fixture
        .run_cargo("xz", &["-k", &file_path_1, &file_path_2, &file_path_3])
        .await;
    assert!(output.status.success());

    assert!(fixture.file_exists(&format!("{FILE_1}.xz")));
    assert!(fixture.file_exists(&format!("{FILE_2}.xz")));
    assert!(fixture.file_exists(&format!("{FILE_3}.xz")));
});

// --files=FILE reads newline-delimited file names from a file.
add_test!(files_option_reads_list_from_file, async {
    use std::fs;

    const FILE_1: &str = "files_list_input_1.txt";
    const FILE_2: &str = "files_list_input_2.txt";
    const LIST_FILE: &str = "files_list.txt";

    let data1 = generate_random_data(KB);
    let data2 = generate_random_data(KB);

    let mut fixture = Fixture::with_files(&[FILE_1, FILE_2], &[&data1, &data2]);
    let path1 = fixture.path(FILE_1);
    let path2 = fixture.path(FILE_2);

    let list_path = fixture.path(LIST_FILE);
    fs::write(&list_path, format!("{path1}\n{path2}\n")).unwrap();

    let output = fixture
        .run_cargo("xz", &[&format!("--files={list_path}"), "-k"])
        .await;
    assert!(output.status.success());

    assert!(fixture.file_exists(&format!("{FILE_1}.xz")));
    assert!(fixture.file_exists(&format!("{FILE_2}.xz")));
    assert!(fixture.file_exists(LIST_FILE));
    assert!(!fixture.file_exists(&format!("{LIST_FILE}.xz")));
});

// --files without FILE reads newline-delimited file names from stdin.
add_test!(files_option_reads_list_from_stdin, async {
    const FILE_1: &str = "files_stdin_input_1.txt";
    const FILE_2: &str = "files_stdin_input_2.txt";

    let data1 = generate_random_data(KB);
    let data2 = generate_random_data(KB);

    let mut fixture = Fixture::with_files(&[FILE_1, FILE_2], &[&data1, &data2]);
    let path1 = fixture.path(FILE_1);
    let path2 = fixture.path(FILE_2);

    let stdin = format!("{path1}\n{path2}\n");
    let output = fixture
        .run_with_stdin(
            BinaryType::cargo("xz"),
            &["--files", "-k"],
            Some(vec![stdin.as_str()]),
        )
        .await;
    assert!(output.status.success());

    assert!(fixture.file_exists(&format!("{FILE_1}.xz")));
    assert!(fixture.file_exists(&format!("{FILE_2}.xz")));
});

// --files0=FILE reads NUL-delimited file names from a file.
add_test!(files0_option_reads_list_from_file, async {
    use std::fs;

    const FILE_1: &str = "files0_list_input_1.txt";
    const FILE_2: &str = "files0_list_input_2.txt";
    const LIST_FILE: &str = "files0_list.bin";

    let data1 = generate_random_data(KB);
    let data2 = generate_random_data(KB);

    let mut fixture = Fixture::with_files(&[FILE_1, FILE_2], &[&data1, &data2]);
    let path1 = fixture.path(FILE_1);
    let path2 = fixture.path(FILE_2);

    let list_path = fixture.path(LIST_FILE);
    let mut list_bytes = Vec::new();
    list_bytes.extend_from_slice(path1.as_bytes());
    list_bytes.push(0);
    list_bytes.extend_from_slice(path2.as_bytes());
    list_bytes.push(0);
    fs::write(&list_path, list_bytes).unwrap();

    let output = fixture
        .run_cargo("xz", &[&format!("--files0={list_path}"), "-k"])
        .await;
    assert!(output.status.success());

    assert!(fixture.file_exists(&format!("{FILE_1}.xz")));
    assert!(fixture.file_exists(&format!("{FILE_2}.xz")));
    assert!(fixture.file_exists(LIST_FILE));
    assert!(!fixture.file_exists(&format!("{LIST_FILE}.xz")));
});

// --files0 without FILE reads NUL-delimited file names from stdin.
add_test!(files0_option_reads_list_from_stdin, async {
    const FILE_1: &str = "files0_stdin_input_1.txt";
    const FILE_2: &str = "files0_stdin_input_2.txt";

    let data1 = generate_random_data(KB);
    let data2 = generate_random_data(KB);

    let mut fixture = Fixture::with_files(&[FILE_1, FILE_2], &[&data1, &data2]);
    let path1 = fixture.path(FILE_1);
    let path2 = fixture.path(FILE_2);

    let stdin = format!("{path1}\0{path2}\0");
    let output = fixture
        .run_with_stdin(
            BinaryType::cargo("xz"),
            &["--files0", "-k"],
            Some(vec![stdin.as_str()]),
        )
        .await;
    assert!(output.status.success());

    assert!(fixture.file_exists(&format!("{FILE_1}.xz")));
    assert!(fixture.file_exists(&format!("{FILE_2}.xz")));
});

/// Runs `xz` with `args` in `dir` and `stdin` as standard input.
///
/// All of `stdin` is written before the output is read, so both must fit in a pipe buffer.
fn run_xz_in(dir: &Path, args: &[&str], stdin: &[u8]) -> process::Output {
    let mut child = BinaryType::cargo("xz")
        .command()
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut child_stdin = child.stdin.take().unwrap();
    // xz may exit without reading its standard input.
    if let Err(err) = child_stdin.write_all(stdin) {
        assert_eq!(err.kind(), ErrorKind::BrokenPipe, "{err}");
    }
    drop(child_stdin);
    child.wait_with_output().unwrap()
}

/// A `-` in a `--files`/`--files0` list names a file, not standard input.
#[test]
fn dash_in_file_list_is_a_file_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("-"), SAMPLE_TEXT).unwrap();

    for (args, list) in [
        (&["--files", "-c"][..], &b"-\n"[..]),
        (&["--files0", "-c"][..], &b"-\0"[..]),
    ] {
        let output = run_xz_in(dir.path(), args, list);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert!(output.stderr.is_empty(), "{args:?}");
        let decompressed = run_xz_in(dir.path(), &["-dc"], &output.stdout);
        assert_eq!(decompressed.stdout, SAMPLE_TEXT.as_bytes(), "{args:?}");
    }

    // Standard input isn't read even when the list comes from a file.
    std::fs::write(dir.path().join("list"), b"-\n").unwrap();
    let output = run_xz_in(dir.path(), &["-k", "--files=list"], b"standard input");
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
    let decompressed = run_xz_in(dir.path(), &["-dc", "--", "-.xz"], b"");
    assert_eq!(decompressed.stdout, SAMPLE_TEXT.as_bytes());

    std::fs::remove_file(dir.path().join("-")).unwrap();
    let output = run_xz_in(dir.path(), &["--files", "-c"], b"-\n");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "xz: -: No such file or directory\n"
    );
}

/// A `-` operand is refused while the `--files`/`--files0` list is read from standard input,
/// and the other files are still processed.
#[test]
fn stdin_is_refused_when_file_list_is_read_from_it() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), SAMPLE_TEXT).unwrap();
    let refused = "xz: Cannot read data from standard input when reading filenames from \
                   standard input\n";

    // The argument of these options is optional, so a separate `-` is an operand.
    for (args, list) in [
        (&["-c", "-", "--files"][..], &b"file\n"[..]),
        (&["-c", "-", "--files0"][..], &b"file\0"[..]),
        (&["-c", "--files", "-"][..], &b"file\n"[..]),
        (&["-c", "--files0", "-"][..], &b"file\0"[..]),
    ] {
        let output = run_xz_in(dir.path(), args, list);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), refused, "{args:?}");
        let decompressed = run_xz_in(dir.path(), &["-dc"], &output.stdout);
        assert_eq!(decompressed.stdout, SAMPLE_TEXT.as_bytes(), "{args:?}");
    }

    let output = run_xz_in(dir.path(), &["-l", "-", "--files"], b"");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(String::from_utf8_lossy(&output.stderr), refused);

    // Standard input may be used if the list is read from a file.
    std::fs::write(dir.path().join("list"), b"file\n").unwrap();
    let output = run_xz_in(
        dir.path(),
        &["-c", "-", "--files=list"],
        SAMPLE_TEXT.as_bytes(),
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let decompressed = run_xz_in(dir.path(), &["-dc"], &output.stdout);
    assert_eq!(decompressed.stdout, SAMPLE_TEXT.repeat(2).as_bytes());
}

/// `--files=-` and `--files0=-` read the list from a file named `-`, leaving standard input
/// free for a `-` operand.
#[test]
fn file_list_named_dash_is_a_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), SAMPLE_TEXT).unwrap();

    for (args, list) in [
        (&["-c", "--files=-", "-"][..], &b"file\n"[..]),
        (&["-c", "--files0=-", "-"][..], &b"file\0"[..]),
    ] {
        std::fs::write(dir.path().join("-"), list).unwrap();
        let output = run_xz_in(dir.path(), args, SAMPLE_TEXT.as_bytes());
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert!(output.stderr.is_empty(), "{args:?}");
        let decompressed = run_xz_in(dir.path(), &["-dc"], &output.stdout);
        assert_eq!(
            decompressed.stdout,
            SAMPLE_TEXT.repeat(2).as_bytes(),
            "{args:?}"
        );
    }
}

/// An unterminated last name in a file list is reported and skipped after the names before it
/// have been processed.
#[test]
fn unterminated_last_name_in_file_list_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), SAMPLE_TEXT).unwrap();
    std::fs::write(dir.path().join("b"), b"not processed").unwrap();
    std::fs::write(dir.path().join("list"), b"a\n\nb").unwrap();
    std::fs::write(dir.path().join("list0"), b"a\0b\n").unwrap();

    for (args, list, stderr) in [
        (
            &["-c", "--files=list"][..],
            &b""[..],
            "xz: list: Unexpected end of input when reading filenames\n",
        ),
        (
            &["-c", "--files0=list0"],
            b"",
            "xz: list0: Unexpected end of input when reading filenames\n",
        ),
        (
            &["-c", "--files"],
            b"a\nb",
            "xz: (stdin): Unexpected end of input when reading filenames\n",
        ),
        (
            &["-c", "--files0"],
            b"a\0b",
            "xz: (stdin): Unexpected end of input when reading filenames\n",
        ),
    ] {
        let output = run_xz_in(dir.path(), args, list);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), stderr, "{args:?}");
        let decompressed = run_xz_in(dir.path(), &["-dc"], &output.stdout);
        assert_eq!(decompressed.stdout, SAMPLE_TEXT.as_bytes(), "{args:?}");
    }

    // The names before it are listed with `--list`.
    let output = run_xz_in(dir.path(), &["-k", "a"], b"");
    assert_eq!(output.status.code(), Some(0));
    let output = run_xz_in(dir.path(), &["-l", "--files"], b"a.xz\nb.xz");
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("a.xz"), "{stdout}");
    assert!(!stdout.contains("b.xz"), "{stdout}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "xz: (stdin): Unexpected end of input when reading filenames\n"
    );
}

/// A NUL byte in a `--files` list ends it with an error suggesting `--files0`, after the names
/// before it have been processed.
#[test]
fn nul_byte_in_files_list_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), SAMPLE_TEXT).unwrap();
    std::fs::write(dir.path().join("b"), b"not processed").unwrap();
    std::fs::write(dir.path().join("list"), b"a\nb\0\nb\n").unwrap();
    let suggestion = "Null character found when reading filenames; maybe you meant to use \
                      '--files0' instead of '--files'?\n";

    for (args, list, file) in [
        (&["-c", "--files=list"][..], &b""[..], "list"),
        (&["-c", "--files"], b"a\nb\0\nb\n", "(stdin)"),
    ] {
        let output = run_xz_in(dir.path(), args, list);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("xz: {file}: {suggestion}"),
            "{args:?}"
        );
        let decompressed = run_xz_in(dir.path(), &["-dc"], &output.stdout);
        assert_eq!(decompressed.stdout, SAMPLE_TEXT.as_bytes(), "{args:?}");
    }
}

/// The file list is read after the command-line operands, so a read error in it comes after
/// they are processed.
#[cfg(unix)]
#[test]
fn file_list_read_error_is_reported_after_operands() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), SAMPLE_TEXT).unwrap();
    std::fs::create_dir(dir.path().join("dir")).unwrap();

    for (args, file) in [
        (&["-k", "a", "--files=dir"][..], "dir"),
        (&["-k", "a", "--files0=dir"], "dir"),
        (&["-k", "a", "--files"], "(stdin)"),
    ] {
        let stdin = std::fs::File::open(dir.path().join("dir")).unwrap();
        let output = BinaryType::cargo("xz")
            .command()
            .args(args)
            .current_dir(dir.path())
            .stdin(stdin)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("xz: {file}: Error reading filenames: Is a directory\n"),
            "{args:?}"
        );
        let decompressed = run_xz_in(dir.path(), &["-dc", "a.xz"], b"");
        assert_eq!(decompressed.stdout, SAMPLE_TEXT.as_bytes(), "{args:?}");
        std::fs::remove_file(dir.path().join("a.xz")).unwrap();
    }
}

/// With `--list`, a read error in the `--files` list comes after the operands are listed.
#[cfg(unix)]
#[test]
fn file_list_read_error_is_reported_after_listed_operands() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), SAMPLE_TEXT).unwrap();
    std::fs::create_dir(dir.path().join("dir")).unwrap();
    let compressed = run_xz_in(dir.path(), &["-k", "a"], b"");
    assert!(compressed.status.success());

    for args in [&["-l"][..], &["--robot", "-l"]] {
        let args = [args, &["a.xz", "missing.xz", "--files=dir"]].concat();
        let output = run_xz_in(dir.path(), &args, b"");
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "xz: missing.xz: No such file or directory\n\
             xz: dir: Error reading filenames: Is a directory\n",
            "{args:?}"
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("a.xz\n"), "{args:?}: {stdout}");
    }
}

/// On POSIX systems a CR before the LF ending a name in a `--files` list is part of the name.
#[cfg(unix)]
#[test]
fn files_list_keeps_carriage_return() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), SAMPLE_TEXT).unwrap();
    std::fs::write(dir.path().join("list"), b"a\r\n").unwrap();

    for (args, list) in [
        (&["-k", "--files=list"][..], &b""[..]),
        (&["-k", "--files"], b"a\r\n"),
    ] {
        let output = run_xz_in(dir.path(), args, list);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "xz: a?: No such file or directory\n",
            "{args:?}"
        );
        assert!(!dir.path().join("a.xz").exists(), "{args:?}");
    }
}

/// Standard input isn't processed when a file list is given, even an empty one.
#[test]
fn stdin_is_not_read_with_empty_file_list() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("list"), b"").unwrap();

    for args in [
        &["-c", "--files=list"][..],
        &["-c", "--files0=list"][..],
        &["-l", "--files=list"][..],
    ] {
        let output = run_xz_in(dir.path(), args, SAMPLE_TEXT.as_bytes());
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(output.stderr.is_empty(), "{args:?}");
    }
}

/// The file list is opened as soon as its option is parsed, so a failure to open it hides
/// errors in later options and settings but not in earlier ones. An empty list name simply
/// fails to open.
#[test]
fn file_list_is_opened_when_its_option_is_parsed() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("list"), b"").unwrap();
    let missing = "xz: missing: No such file or directory\n";
    let not_integer = "xz: x: Value is not a non-negative decimal integer\n";

    for (args, stderr) in [
        (&["--files=missing", "-T", "x"][..], missing),
        (&["--files0=missing", "-T", "x"], missing),
        (&["--files=missing", "--lzma2=foo"], missing),
        (&["--files=missing", "--filters-help"], missing),
        (&["--files=missing", "--block-list=1:5"], missing),
        (&["--files=missing", "-F", "raw"], missing),
        (&["--files=missing", "-F", "lzma", "-C", "sha256"], missing),
        (
            &["--files=missing", "-9e", "--memlimit-compress=1"],
            missing,
        ),
        (
            &["--files=", "-T", "x"],
            "xz: : No such file or directory\n",
        ),
        (&["--files0="], "xz: : No such file or directory\n"),
        (&["-T", "x", "--files=missing"], not_integer),
        (&["--files=list", "-T", "x"], not_integer),
    ] {
        let output = run_xz_in(dir.path(), args, b"");
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), stderr, "{args:?}");
    }
}

/// Diagnostics call standard input `(stdin)`, also when it is given as `-`.
#[test]
fn stdin_operand_is_named_stdin_in_diagnostics() {
    let dir = tempfile::tempdir().unwrap();

    for args in [&["-dc"][..], &["-dc", "-"][..]] {
        let output = run_xz_in(dir.path(), args, b"not compressed");
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "xz: (stdin): File format not recognized\n",
            "{args:?}"
        );
    }
}

// An empty file name is skipped with an error rather than treated as standard input, and the
// remaining files are processed.
add_test!(empty_file_name_is_skipped, async {
    let mut fixture = Fixture::with_file("file", SAMPLE_TEXT.as_bytes());
    let plain = fixture.path("file");
    let output = fixture.run_cargo("xz", &["-k", &plain]).await;
    assert!(output.status.success(), "{}", output.stderr);
    let compressed = fixture.compressed_path("file");
    let skipped = "xz: Empty filename, skipping\n";

    for args in [
        &["-k", ""][..],
        &["-c", "--", ""],
        &["-dc", ""],
        &["-dcf", ""],
        &["-t", ""],
        &["-l", ""],
        &["-c", "", &plain],
        &["-l", "", &compressed],
        &["-lv", "", &compressed],
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", args, b"standard input")
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stderr.starts_with(skipped), "{args:?}");
    }

    let output = fixture
        .run_cargo_like_upstream("xz", &["-dc", "", &compressed, ""], b"")
        .await;
    assert_eq!(output.stdout, SAMPLE_TEXT);
    assert_eq!(output.stderr, skipped.repeat(2));

    // The skipped name still counts in the `--verbose` file numbering.
    let output = fixture
        .run_cargo_like_upstream("xz", &["-lv", "", &compressed], b"")
        .await;
    assert!(
        output
            .stdout
            .starts_with(&format!(" (1/2)\n\n{compressed} (2/2)\n")),
        "{}",
        output.stdout
    );

    for program in ["unxz", "xzcat", "lzma", "unlzma", "lzcat"] {
        let output = fixture
            .run_cargo_like_upstream(program, &["-f", ""], b"standard input")
            .await;
        assert_eq!(output.status.code(), Some(1), "{program}");
        assert!(output.stdout.is_empty(), "{program}");
        assert_eq!(
            output.stderr,
            format!("{program}: Empty filename, skipping\n"),
            "{program}"
        );
    }
});

// -e -9 round-trips.
add_test!(extreme_option, async {
    const FILE_NAME: &str = "extreme_test.txt";
    let data = generate_random_data(MB);

    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture
        .run_cargo("xz", &["-e", "-9", "-k", &file_path])
        .await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[&data]);
});

// --stdout writes to standard output and keeps the input.
add_test!(stdout_long_option, async {
    const FILE_NAME: &str = "stdout_long_test.txt";
    let data = generate_random_data(KB);

    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["--stdout", &file_path]).await;
    assert!(output.status.success());

    assert!(fixture.file_exists(FILE_NAME));
    assert!(!output.stdout.is_empty());
});

// `xz -d -T4` works with the default auto-detected format.
add_test!(threaded_auto_decompression_does_not_fail, async {
    const FILE_NAME: &str = "threaded_auto_decode.txt";
    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    let output = fixture
        .run_cargo("xz", &["-d", "-T4", "-c", &compressed_path])
        .await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// -S appends the suffix as given and is accepted when decompressing.
add_test!(custom_suffix_option, async {
    const FILE_NAME: &str = "suffix_test.txt";
    const CUSTOM_SUFFIX: &str = "custom";
    let data = generate_random_data(KB);

    let mut fixture = Fixture::with_file(FILE_NAME, &data);
    let file_path = fixture.path(FILE_NAME);
    // No dot is added.
    let custom_compressed_name = format!("{FILE_NAME}{CUSTOM_SUFFIX}");
    let custom_compressed = fixture.path(&custom_compressed_name);

    let output = fixture
        .run_cargo("xz", &["-S", CUSTOM_SUFFIX, "-k", &file_path])
        .await;
    assert!(output.status.success());

    assert!(fixture.file_exists(&custom_compressed_name));

    assert!(fixture.file_exists(FILE_NAME));

    fixture.remove_file(FILE_NAME);

    let output = fixture
        .run_cargo("xz", &["-d", "-S", CUSTOM_SUFFIX, &custom_compressed])
        .await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[&data]);
});

// --suffix with a leading dot works both ways.
add_test!(custom_suffix_with_dot, async {
    const FILE_NAME: &str = "suffix_dot_test.txt";
    const CUSTOM_SUFFIX: &str = ".myext";
    let data = generate_random_data(KB);

    let mut fixture = Fixture::with_file(FILE_NAME, &data);
    let file_path = fixture.path(FILE_NAME);
    let custom_compressed_name = format!("{FILE_NAME}{CUSTOM_SUFFIX}");
    let custom_compressed = fixture.path(&custom_compressed_name);

    let output = fixture
        .run_cargo("xz", &["--suffix", CUSTOM_SUFFIX, "-k", &file_path])
        .await;
    assert!(output.status.success());

    assert!(fixture.file_exists(&custom_compressed_name));

    fixture.remove_file(FILE_NAME);

    let output = fixture
        .run_cargo("xz", &["-d", "--suffix", CUSTOM_SUFFIX, &custom_compressed])
        .await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[&data]);
});

// A file that already has the target suffix, or `.xz`, is skipped.
add_test!(custom_suffix_already_present, async {
    const FILE_NAME: &str = "already.xz";
    const CUSTOM_SUFFIX: &str = "custom";
    const CUSTOM_FILE: &str = "test.custom";
    let data = generate_random_data(KB);

    let mut fixture = Fixture::with_files(&[FILE_NAME, CUSTOM_FILE], &[&data, &data]);
    let file_path = fixture.path(FILE_NAME);
    let custom_path = fixture.path(CUSTOM_FILE);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(!output.status.success());

    let output = fixture
        .run_cargo("xz", &["-S", CUSTOM_SUFFIX, "-k", &custom_path])
        .await;
    assert!(!output.status.success());

    // `.xz` is rejected even when a different suffix is in use.
    let output = fixture
        .run_cargo("xz", &["-S", "newxz", "-k", &file_path])
        .await;
    assert!(!output.status.success());
    assert!(output
        .stderr
        .contains("File already has '.xz' suffix, skipping"));
    assert!(!fixture.file_exists("already.xz.newxz"));
});

// Output names: `.txz` and `.tlz` become `.tar`, `.lz` is recognized, `--suffix` is used
// as given and alongside the built-in suffixes, and matching is case-sensitive.
add_test!(output_name_is_derived_from_suffix, async {
    /// Expected outcome of a case.
    enum Outcome {
        /// The input is replaced with the file of this name.
        Output(&'static str),
        /// The input is skipped with this reason.
        Skipped(&'static str),
    }
    use Outcome::{Output, Skipped};

    /// Program, its arguments, the name and contents of the input file, and the outcome.
    type Case<'a> = (&'a str, &'a [&'a str], &'a str, &'a [u8], Outcome);

    const UNKNOWN: &str = "Filename has an unknown suffix, skipping";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_files(&[], &[]);
    let xz = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-c"], data)
        .await
        .stdout_raw;
    let lzma = fixture
        .run_with_stdin_raw(BinaryType::cargo("lzma"), &["-c"], data)
        .await
        .stdout_raw;

    let cases: &[Case] = &[
        ("unxz", &[], "d.txz", &xz, Output("d.tar")),
        ("xz", &["-d"], "d.txz", &xz, Output("d.tar")),
        ("unlzma", &[], "c.tlz", &lzma, Output("c.tar")),
        ("unxz", &[], "c.tlz", &lzma, Output("c.tar")),
        ("xz", &["-d"], "e.lz", &lzma, Output("e")),
        ("unlzma", &[], "e.lz", &lzma, Output("e")),
        (
            "xz",
            &["-d", "-S", ".foo"],
            "b.txt.xz",
            &xz,
            Output("b.txt"),
        ),
        (
            "xz",
            &["-d", "-S", ".foo"],
            "b.txt.foo",
            &xz,
            Output("b.txt"),
        ),
        (
            "xz",
            &["-d", "-S", "foo"],
            "b.txt.foo",
            &xz,
            Output("b.txt."),
        ),
        ("xz", &["-d", "-S", "z"], "a.xz", &xz, Output("a")),
        ("xz", &["-d"], ".xz", &xz, Skipped(UNKNOWN)),
        ("xz", &["-d", "-S", "foo"], "foo", &xz, Skipped(UNKNOWN)),
        #[cfg(not(windows))]
        ("xz", &["-d"], "U.XZ", &xz, Skipped(UNKNOWN)),
        ("xz", &["-S", "foo"], "q", data, Output("qfoo")),
        ("xz", &["-S", ".foo"], "q.c", data, Output("q.c.foo")),
        ("xz", &[], ".xz", data, Output(".xz.xz")),
        (
            "xz",
            &["-S", "foo"],
            "q.foo",
            data,
            Skipped("File already has 'foo' suffix, skipping"),
        ),
    ];

    for (program, args, name, contents, outcome) in cases {
        let mut fixture = Fixture::with_file(name, contents);
        let path = fixture.path(name);
        let mut all_args = args.to_vec();
        all_args.push(&path);
        let output = fixture.run_cargo(program, &all_args).await;
        let context = format!("{program} {args:?} {name}");

        match outcome {
            Output(output_name) => {
                assert!(output.status.success(), "{context}: {}", output.stderr);
                assert!(!fixture.file_exists(name), "{context}");
                // Compressed outputs must decompress back to the original data.
                if *contents == data {
                    let output_path = fixture.path(output_name);
                    let decompressed = fixture.run_cargo("xz", &["-dc", &output_path]).await;
                    assert!(decompressed.status.success(), "{context}");
                    assert_eq!(decompressed.stdout_raw, data, "{context}");
                } else {
                    fixture.assert_files(&[output_name], &[data]);
                }
            }
            Skipped(reason) => {
                assert_eq!(output.status.code(), Some(2), "{context}");
                assert!(
                    output.stderr.contains(&format!("{name}: {reason}")),
                    "{context}: unexpected stderr: {}",
                    output.stderr
                );
                fixture.assert_files(&[name], &[contents]);
            }
        }
    }
});

// --single-stream decompresses only the first Stream.
add_test!(single_stream_option, async {
    use std::io::Write;

    const FILE_NAME: &str = "single_stream_test.txt";
    const FILE_NAME_2: &str = "single_stream_test2.txt";
    let data1 = b"First stream data";
    let data2 = b"Second stream data";

    let mut fixture = Fixture::with_file(FILE_NAME, data1);
    let mut fixture2 = Fixture::with_file(FILE_NAME_2, data2);

    let file_path = fixture.path(FILE_NAME);
    let file_path_2 = fixture2.path(FILE_NAME_2);
    let compressed_path = fixture.compressed_path(FILE_NAME);
    let compressed_path_2 = fixture2.compressed_path(FILE_NAME_2);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());
    let output = fixture2.run_cargo("xz", &["-k", &file_path_2]).await;
    assert!(output.status.success());

    let concat_path = fixture.path("concatenated.xz");
    let compressed1 = std::fs::read(&compressed_path).unwrap();
    let compressed2 = std::fs::read(&compressed_path_2).unwrap();
    let mut concat_file = std::fs::File::create(&concat_path).unwrap();
    concat_file.write_all(&compressed1).unwrap();
    concat_file.write_all(&compressed2).unwrap();
    drop(concat_file);

    let output = fixture
        .run_cargo("xz", &["-d", "--single-stream", "-c", &concat_path])
        .await;
    assert!(output.status.success());

    assert_eq!(output.stdout_raw, data1);

    // Without it, both Streams are decompressed.
    let output = fixture.run_cargo("xz", &["-d", "-c", &concat_path]).await;
    assert!(output.status.success());

    let expected_both = [data1.as_slice(), data2.as_slice()].concat();
    assert_eq!(output.stdout_raw, expected_both);
});

// `--single-stream` implies `--keep` (as in upstream since 5.7.1alpha) in every binary and
// via `XZ_OPT`: the input stays, and an input with several hard links is accepted.
add_test!(single_stream_implies_keep, async {
    const FILE_NAME: &str = "single_stream_keep.txt";
    let data = SAMPLE_TEXT.as_bytes();

    let mut fixture = Fixture::with_file(FILE_NAME, data);
    let file_path = fixture.path(FILE_NAME);
    let xz_name = format!("{FILE_NAME}.xz");
    let lzma_name = format!("{FILE_NAME}.lzma");
    let xz_path = fixture.path(&xz_name);
    let lzma_path = fixture.path(&lzma_name);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success(), "xz -k failed: {}", output.stderr);
    let output = fixture.run_cargo("lzma", &["-k", &file_path]).await;
    assert!(output.status.success(), "lzma -k failed: {}", output.stderr);
    let xz_data = std::fs::read(&xz_path).expect("read the .xz file");
    let lzma_data = std::fs::read(&lzma_path).expect("read the .lzma file");

    // Binary, options, input, output name and expected contents. Compression must recreate
    // what `-k` wrote above.
    type Case<'a> = (&'a str, &'a [&'a str], &'a str, &'a str, &'a [u8]);
    let cases: [Case; 6] = [
        ("xz", &["--single-stream"], &file_path, &xz_name, &xz_data),
        (
            "lzma",
            &["--single-stream"],
            &file_path,
            &lzma_name,
            &lzma_data,
        ),
        ("xz", &["-d", "--single-stream"], &xz_path, FILE_NAME, data),
        ("unxz", &["--single-stream"], &xz_path, FILE_NAME, data),
        (
            "lzma",
            &["-d", "--single-stream"],
            &lzma_path,
            FILE_NAME,
            data,
        ),
        ("unlzma", &["--single-stream"], &lzma_path, FILE_NAME, data),
    ];
    for (name, options, input, output_name, expected) in cases {
        fixture.remove_file(output_name);
        let args = [options, &[input]].concat();
        let output = fixture.run_cargo(name, &args).await;
        assert!(
            output.status.success(),
            "{name} {args:?}: {}",
            output.stderr
        );
        assert!(
            Path::new(input).exists(),
            "{name} {args:?} removed the input"
        );
        let actual = std::fs::read(fixture.path(output_name)).unwrap_or_default();
        assert!(
            actual == expected,
            "{name} {args:?} wrote unexpected output"
        );
    }

    fixture.remove_file(FILE_NAME);
    let output = fixture
        .run_cargo_with_env("unxz", &[&xz_path], &[("XZ_OPT", "--single-stream")])
        .await;
    assert!(output.status.success(), "unxz failed: {}", output.stderr);
    fixture.assert_files(&[FILE_NAME], &[data]);
    assert!(Path::new(&xz_path).exists(), "unxz removed the input");

    fixture.remove_file(FILE_NAME);
    let linked_path = fixture.path("linked.xz");
    std::fs::hard_link(&xz_path, &linked_path).expect("create a hard link");
    let output = fixture
        .run_cargo("unxz", &["--single-stream", &linked_path])
        .await;
    assert!(output.status.success(), "unxz failed: {}", output.stderr);
    fixture.assert_files(&["linked"], &[data]);
    assert!(
        Path::new(&linked_path).exists(),
        "unxz --single-stream removed the hard-linked input"
    );
});

// --ignore-check still decompresses correctly.
add_test!(ignore_check_option, async {
    const FILE_NAME: &str = "ignore_check_test.txt";
    let data = b"Test data for integrity check";

    let mut fixture = Fixture::with_file(FILE_NAME, data);
    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);
    let output = fixture
        .run_cargo("xz", &["-d", "--ignore-check", &compressed_path])
        .await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[data]);
});

// --no-sparse output allocates no fewer blocks than the default sparse output.
add_test!(no_sparse_option_affects_output_allocation, async {
    use std::fs;
    use std::path::Path;

    const FILE_NAME: &str = "no_sparse_test.bin";

    let mut data = Vec::new();
    data.extend_from_slice(b"ABC");
    data.extend(std::iter::repeat_n(0u8, 2 * MB));
    data.extend_from_slice(b"XYZ");

    let mut fixture = Fixture::with_file(FILE_NAME, &data);
    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    let output = fixture
        .run_cargo("xz", &["-d", "-k", "-f", &compressed_path])
        .await;
    assert!(output.status.success());
    fixture.assert_files(&[FILE_NAME], &[&data]);

    let out_path = Path::new(fixture.root_dir_path()).join(FILE_NAME);
    let meta_sparse = fs::metadata(&out_path).unwrap_or_else(|e| {
        panic!("failed to stat decompressed output {out_path:?}: {e}");
    });
    assert_eq!(meta_sparse.len(), data.len() as u64);

    fixture.remove_file(FILE_NAME);
    let output = fixture
        .run_cargo("xz", &["-d", "-k", "-f", "--no-sparse", &compressed_path])
        .await;
    assert!(output.status.success());
    fixture.assert_files(&[FILE_NAME], &[&data]);

    let meta_dense = fs::metadata(&out_path).unwrap_or_else(|e| {
        panic!("failed to stat decompressed output {out_path:?}: {e}");
    });
    assert_eq!(meta_dense.len(), data.len() as u64);

    // Equal is allowed for filesystems without sparse files.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let blocks_sparse = meta_sparse.blocks();
        let blocks_dense = meta_dense.blocks();
        assert!(
            blocks_sparse <= blocks_dense,
            "expected sparse output to allocate <= blocks (sparse={blocks_sparse}, dense={blocks_dense})"
        );
    }
});

// Invalid --suffix values are rejected before any file is touched.
add_test!(invalid_suffix_is_rejected, async {
    const FILE_NAME: &str = "invalid_suffix.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);
    let file_path = fixture.path(FILE_NAME);

    for (binary, suffix) in [
        ("xz", ""),
        ("xz", "/x"),
        ("xz", "dir/.xz"),
        ("lzma", ""),
        ("unlzma", ""),
    ] {
        let output = fixture
            .run_cargo(binary, &["-f", "-S", suffix, &file_path])
            .await;
        assert_eq!(output.status.code(), Some(1), "{binary} -S {suffix:?}");
        assert!(
            output
                .stderr
                .contains(&format!("{binary}: {suffix}: Invalid filename suffix")),
            "{binary} -S {suffix:?}: unexpected stderr: {}",
            output.stderr
        );
        fixture.assert_files(&[FILE_NAME], &[data]);
    }
});

// --no-sync is accepted and the input is still replaced by the output. Whether syncing was
// skipped can't be observed.
add_test!(no_sync_option_is_accepted, async {
    const FILE_NAME: &str = "no_sync.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);
    let file_path = fixture.path(FILE_NAME);

    for (compressor, decompressor, suffix) in [("xz", "unxz", "xz"), ("lzma", "unlzma", "lzma")] {
        let compressed_name = format!("{FILE_NAME}.{suffix}");
        let compressed_path = fixture.path(&compressed_name);

        for sync_args in [&[][..], &["--no-sync"][..]] {
            let mut args = sync_args.to_vec();
            args.push(&file_path);
            let output = fixture.run_cargo(compressor, &args).await;
            assert!(
                output.status.success(),
                "{compressor} {sync_args:?} failed: {}",
                output.stderr
            );
            assert!(
                !fixture.file_exists(FILE_NAME),
                "{compressor} {sync_args:?}"
            );
            assert!(fixture.file_exists(&compressed_name));

            let mut args = sync_args.to_vec();
            args.push(&compressed_path);
            let output = fixture.run_cargo(decompressor, &args).await;
            assert!(
                output.status.success(),
                "{decompressor} {sync_args:?} failed: {}",
                output.stderr
            );
            assert!(!fixture.file_exists(&compressed_name));
            fixture.assert_files(&[FILE_NAME], &[data]);
        }
    }

    // --no-sync is also accepted together with --keep and --stdout.
    let output = fixture
        .run_cargo("xz", &["-k", "--no-sync", &file_path])
        .await;
    assert!(output.status.success(), "xz -k failed: {}", output.stderr);
    fixture.assert_files(&[FILE_NAME], &[data]);
    let output = fixture
        .run_cargo(
            "xz",
            &["-dc", "--no-sync", &fixture.compressed_path(FILE_NAME)],
        )
        .await;
    assert!(output.status.success(), "xz -dc failed: {}", output.stderr);
    assert_eq!(output.stdout_raw, data);
});

// For repeated `-F`, `-C` and `-S` the last one wins, but every value must be valid.
add_test!(last_format_check_and_suffix_win, async {
    const FILE_NAME: &str = "repeated.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);
    let file_path = fixture.path(FILE_NAME);

    for (args, expected) in [
        (&["-F", "lzma", "--format=xz"][..], &["-F", "xz"][..]),
        (&["-C", "sha256", "--check=crc32"], &["-C", "crc32"]),
        (
            &["-F", "xz", "-C", "sha256", "-F", "raw", "-C", "none"],
            &["-F", "raw"],
        ),
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", &[args, &["-c"]].concat(), data)
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        let last = fixture
            .run_with_stdin_raw(BinaryType::cargo("xz"), &[expected, &["-c"]].concat(), data)
            .await;
        assert!(output.stdout_raw == last.stdout_raw, "{args:?}");
    }

    for binary in ["xz", "lzma"] {
        let output = fixture
            .run_cargo(
                binary,
                &["-k", "-S", ".first", "--suffix=.last", &file_path],
            )
            .await;
        assert!(output.status.success(), "{binary}: {}", output.stderr);
        assert!(
            !fixture.file_exists(&format!("{FILE_NAME}.first")),
            "{binary}"
        );
        let compressed = format!("{FILE_NAME}.last");
        assert!(fixture.file_exists(&compressed), "{binary}");
        std::fs::remove_file(fixture.path(&compressed)).unwrap();
    }

    for (args, error) in [
        (
            &["-F", "bar", "-F", "xz"][..],
            "xz: bar: Unknown file format type\n",
        ),
        (
            &["-C", "bar", "-C", "crc32"],
            "xz: bar: Unsupported integrity check type\n",
        ),
        (
            &["-S", "a/b", "-S", ".b"],
            "xz: a/b: Invalid filename suffix\n",
        ),
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", &[args, &["-c"]].concat(), data)
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(output.stderr, error, "{args:?}");
    }
});
