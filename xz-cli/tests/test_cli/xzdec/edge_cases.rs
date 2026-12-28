use crate::add_test;
use crate::common::{
    find_upstream_binary, generate_random_data, strip_program_names, BinaryType, Fixture, LinkKind,
    Vector,
};
use crate::MB;

// Test xzdec with corrupted file
add_test!(corrupted_file, async {
    const FILE_NAME: &str = "corrupted.xz";

    let corrupted_data = b"This is not a valid xz file";
    let mut fixture = Fixture::with_file(FILE_NAME, corrupted_data);

    let file_path = fixture.path(FILE_NAME);

    // Should fail gracefully
    let output = fixture.run_cargo("xzdec", &[&file_path]).await;
    assert!(!output.status.success());
});

// Test that, like upstream, xzdec decompresses a Stream whose integrity check isn't
// supported without reporting it.
add_test!(unsupported_check_is_not_reported, async {
    let vector = Vector::bundled("unsupported-check.xz");
    let mut fixture = Fixture::with_vector(&vector);
    let vector_path = fixture.path(vector.name());

    let output = fixture.run_cargo("xzdec", &[&vector_path]).await;
    assert_eq!(output.status.code(), Some(0), "{}", output.stderr);
    assert_eq!(output.stdout_raw.as_slice(), b"Hello\nWorld!\n");
    assert!(output.stderr.is_empty(), "{}", output.stderr);
});

// Test that, like upstream, xzdec fails to read a directory instead of skipping it with a
// warning, also with -q and -Q.
add_test!(directory_is_an_error, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");
    std::fs::create_dir(fixture.path("dir")).unwrap();
    let dir = fixture.path("dir");

    for args in [&[][..], &["-q"], &["-Q"], &["-q", "-Q"]] {
        let mut argv = args.to_vec();
        argv.push(dir.as_str());
        let output = fixture.run_cargo("xzdec", &argv).await;
        assert_eq!(
            output.status.code(),
            Some(1),
            "xzdec {args:?}: {}",
            output.stderr
        );
        assert!(output.stdout_raw.is_empty());
        assert_eq!(
            output.stderr,
            format!("xzdec: {dir}: Error reading input file: Is a directory\n"),
            "xzdec {args:?}"
        );
    }

    let output = fixture.run_cargo("xzdec", &["-qq", &dir]).await;
    assert_eq!(output.status.code(), Some(1), "{}", output.stderr);
    assert!(output.stderr.is_empty(), "{}", output.stderr);
});

// Test xzdec with non-existent file
add_test!(non_existent_file, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let non_existent = fixture.path("non_existent.xz");

    let output = fixture.run_cargo("xzdec", &[&non_existent]).await;
    assert!(!output.status.success());
});

// Test that the messages of xzdec are prefixed with `argv[0]` as it is given, like upstream.
#[cfg(unix)]
add_test!(messages_name_program_like_argv0, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");
    let binaries = [
        Some(BinaryType::cargo("xzdec")),
        crate::common::find_upstream_binary("xzdec").map(|_| BinaryType::system("xzdec")),
    ];
    for binary in binaries.iter().flatten() {
        let output = fixture
            .run_link(
                binary,
                LinkKind::Symbolic,
                "mydec",
                "./bin/mydec",
                &["nonexist"],
                b"",
            )
            .await;
        assert_eq!(
            (output.status.code(), output.stderr.as_str()),
            (
                Some(1),
                "./bin/mydec: nonexist: No such file or directory\n"
            ),
            "{binary:?}"
        );
    }
});

// Test xzdec with large file
add_test!(large_file, async {
    const FILE_NAME: &str = "large.bin";

    let data = generate_random_data(MB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // xzdec should handle large files
    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// Test xzdec with empty file
add_test!(empty_file, async {
    const FILE_NAME: &str = "empty.txt";

    let mut fixture = Fixture::with_file(FILE_NAME, b"");

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // xzdec should handle empty files
    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
});

// Test xzdec with one byte file
add_test!(one_byte_file, async {
    const FILE_NAME: &str = "one.txt";

    let data = b"x";
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // xzdec
    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// Test xzdec with all null bytes
add_test!(null_bytes_file, async {
    const FILE_NAME: &str = "nulls.bin";

    let data = vec![0u8; 10000];
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // xzdec
    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// Test xzdec with truncated compressed file
add_test!(truncated_file, async {
    const FILE_NAME: &str = "truncated.txt";

    let data = generate_random_data(MB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // Truncate the compressed file
    let compressed_full_path = fixture.root_dir_path().join(&compressed_path);
    let compressed_data = std::fs::read(&compressed_full_path).unwrap();
    let truncated = &compressed_data[..compressed_data.len() / 2];
    std::fs::write(&compressed_full_path, truncated).unwrap();

    // xzdec should fail
    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(!output.status.success());
});

// Test xzdec with uncompressed file having .xz extension
add_test!(uncompressed_with_xz_extension, async {
    const FILE_NAME: &str = "fake.xz";

    let data = b"This is not compressed";
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    // xzdec should fail
    let output = fixture.run_cargo("xzdec", &[&file_path]).await;
    assert!(!output.status.success());
});

// Test xzdec with binary file containing all byte values
add_test!(all_byte_values, async {
    const FILE_NAME: &str = "all_bytes.bin";

    let mut binary_data = Vec::new();
    for i in 0x00..0xFF {
        binary_data.push(i);
    }
    binary_data.extend_from_slice(&[0x00, 0xFF, 0xAA, 0x55].repeat(500));

    let mut fixture = Fixture::with_file(FILE_NAME, &binary_data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // xzdec
    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == binary_data);
});

// Test xzdec with file having partial header
add_test!(partial_header, async {
    const FILE_NAME: &str = "partial.xz";

    // Create a file with only partial xz header
    let partial_header = b"\xFD\x37\x7A\x58";
    let mut fixture = Fixture::with_file(FILE_NAME, partial_header);

    let file_path = fixture.path(FILE_NAME);

    // xzdec should fail
    let output = fixture.run_cargo("xzdec", &[&file_path]).await;
    assert!(!output.status.success());
});

// Test xzdec with wrong file extension
add_test!(wrong_extension, async {
    const FILE_NAME: &str = "wrong.txt";

    let data = b"Some uncompressed data";
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    // Try to decompress a non-compressed file
    let output = fixture.run_cargo("xzdec", &[&file_path]).await;
    assert!(!output.status.success());
});

// Test xzdec with random incompressible data
add_test!(incompressible_data, async {
    const FILE_NAME: &str = "random.dat";

    let data = generate_random_data(MB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress random data
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // xzdec should still decompress correctly
    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// Test `-` as stdin in the middle of the file list.
add_test!(dash_reads_stdin_in_middle, async {
    const FILE_1: &str = "file1.txt";
    const FILE_2: &str = "file2.txt";
    const STDIN_FILE: &str = "stdin.txt";

    let data_1 = b"file1 data";
    let data_2 = b"file2 data";
    let stdin_data = b"stdin data";

    let mut fixture =
        Fixture::with_files(&[FILE_1, FILE_2, STDIN_FILE], &[data_1, data_2, stdin_data]);

    // Prepare file inputs as .xz files on disk.
    let file_1_path = fixture.path(FILE_1);
    let file_2_path = fixture.path(FILE_2);
    let file_1_xz = fixture.compressed_path(FILE_1);
    let file_2_xz = fixture.compressed_path(FILE_2);

    let output = fixture.run_cargo("xz", &[&file_1_path]).await;
    assert!(output.status.success());
    let output = fixture.run_cargo("xz", &[&file_2_path]).await;
    assert!(output.status.success());

    // Prepare stdin as XZ-compressed bytes.
    let stdin_path = fixture.path(STDIN_FILE);
    let output = fixture.run_cargo("xz", &["-c", &stdin_path]).await;
    assert!(output.status.success());
    let stdin_compressed = output.stdout_raw;

    // xzdec should accept '-' as stdin in the file list.
    let output = fixture
        .run_with_stdin_raw(
            BinaryType::cargo("xzdec"),
            &[&file_1_xz, "-", &file_2_xz],
            &stdin_compressed,
        )
        .await;
    assert!(output.status.success());

    let expected: Vec<u8> = data_1
        .iter()
        .chain(stdin_data.iter())
        .chain(data_2.iter())
        .copied()
        .collect();
    assert!(output.stdout_raw == expected);
});

// Test that unrecognized standard input is reported like upstream xzdec: input too short
// to hold an `.xz` stream header as truncated, longer input as in an unknown format.
add_test!(unrecognized_stdin_is_truncated_or_unknown_format, async {
    let mut fixture = Fixture::with_files(&[], &[]);

    for input in [b"".as_slice(), b"data", b"\xfd7zXZ", b"data0123456"] {
        let output = fixture.run_cargo_like_upstream("xzdec", &[], input).await;
        assert!(!output.status.success());
        assert!(output.stdout_raw.is_empty());
        assert_eq!(output.stderr, "xzdec: (stdin): Unexpected end of input\n");
    }

    let output = fixture
        .run_cargo_like_upstream("xzdec", &[], b"data01234567")
        .await;
    assert!(!output.status.success());
    assert!(output.stdout_raw.is_empty());
    assert_eq!(
        output.stderr,
        "xzdec: (stdin): File format not recognized\n"
    );
});

/// Creates a fixture with the `.xz` file `a.xz` of `data`, its copy `b.xz` and the
/// directory `dir`.
async fn fixture_with_xz_files(data: &[u8]) -> Fixture {
    let mut fixture = Fixture::with_file("a", data);
    let a = fixture.path("a");
    let output = fixture.run_cargo("xz", &["-k", &a]).await;
    assert!(output.status.success(), "{}", output.stderr);
    std::fs::copy(fixture.path("a.xz"), fixture.path("b.xz")).unwrap();
    std::fs::create_dir(fixture.path("dir")).unwrap();
    fixture
}

// Test that, like upstream, xzdec exits as soon as it has reported an error, without
// decompressing the files after the one that failed.
add_test!(stops_at_first_error, async {
    let data = b"Hello\nWorld!\n".repeat(100);
    let mut fixture = fixture_with_xz_files(&data).await;
    let compressed = std::fs::read(fixture.path("a.xz")).unwrap();
    std::fs::write(fixture.path("t.xz"), &compressed[..50]).unwrap();
    let [a, b, dir, t, nope] = ["a.xz", "b.xz", "dir", "t.xz", "nope"].map(|f| fixture.path(f));

    let cases = [
        (
            vec![dir.as_str(), &a],
            &[][..],
            "Error reading input file: Is a directory",
        ),
        (
            vec![&a, &dir, &b],
            &data[..],
            "Error reading input file: Is a directory",
        ),
        (vec![&nope, &a], &[][..], "No such file or directory"),
        (vec![&t, &a], &[][..], "Unexpected end of input"),
    ];
    for (args, expected_stdout, message) in cases {
        let output = fixture.run_cargo_like_upstream("xzdec", &args, b"").await;
        assert_eq!(output.status.code(), Some(1), "xzdec {args:?}");
        let failed = args.iter().find(|&&arg| arg != a).unwrap();
        assert_eq!(output.stderr, format!("xzdec: {failed}: {message}\n"));
        if *failed == t {
            // As much data as possible is decompressed from the truncated file.
            assert!(data.starts_with(&output.stdout_raw), "xzdec {args:?}");
        } else {
            assert!(output.stdout_raw == expected_stdout, "xzdec {args:?}");
        }
    }

    // Standard input is not decompressed after a file that failed either.
    let output = fixture
        .run_cargo_like_upstream("xzdec", &[&nope, "-"], &compressed)
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw.is_empty());
});

// Test that, like upstream, xzdec reports corrupt data as "File is corrupt", both in the
// headers and in the compressed data.
add_test!(corrupt_data_is_reported_as_corrupt, async {
    let data = generate_random_data(64 * 1024);
    let mut fixture = fixture_with_xz_files(&data).await;
    let compressed = std::fs::read(fixture.path("a.xz")).unwrap();

    for offset in [8, compressed.len() / 2] {
        let mut corrupt = compressed.clone();
        corrupt[offset] ^= 0xFF;
        std::fs::write(fixture.path("c.xz"), &corrupt).unwrap();
        let c = fixture.path("c.xz");

        let output = fixture
            .run_cargo_like_upstream("xzdec", &[&c, &fixture.path("a.xz")], b"")
            .await;
        assert_eq!(output.status.code(), Some(1), "offset {offset}");
        assert_eq!(output.stderr, format!("xzdec: {c}: File is corrupt\n"));
        // The file after the corrupt one is not decompressed.
        assert!(output.stdout_raw.len() <= data.len(), "offset {offset}");
    }
});

// Test that, like upstream, xzdec reports unsupported options in the headers as
// "Unsupported compression options".
add_test!(unsupported_header_options_are_reported, async {
    for name in [
        "unsupported-block_header.xz",
        "unsupported-filter_flags-1.xz",
    ] {
        let vector = Vector::bundled(name);
        let mut fixture = Fixture::with_vector(&vector);
        let vector_path = fixture.path(vector.name());

        let output = fixture
            .run_cargo_like_upstream("xzdec", &[&vector_path], b"")
            .await;
        assert_eq!(output.status.code(), Some(1), "{name}");
        assert!(output.stdout_raw.is_empty(), "{name}");
        assert_eq!(
            output.stderr,
            format!("xzdec: {vector_path}: Unsupported compression options\n")
        );
    }
});

// Test that, like upstream, xzdec decompresses only the `.xz` format, so that `.lzma` input
// is not recognized.
add_test!(lzma_format_is_not_recognized, async {
    let mut fixture = Fixture::with_file("a", b"data");
    let a = fixture.path("a");
    let output = fixture.run_cargo("xz", &["--format=lzma", &a]).await;
    assert!(output.status.success(), "{}", output.stderr);
    let lzma = fixture.lzma_path("a");

    let output = fixture
        .run_cargo_like_upstream("xzdec", &[&lzma], b"")
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw.is_empty());
    assert_eq!(
        output.stderr,
        format!("xzdec: {lzma}: File format not recognized\n")
    );
});

/// Runs `binary` with `args` with stdout and stderr writing to the same file `out` of
/// `fixture`, and returns the exit status and what was written there.
async fn run_to_one_file(
    fixture: &Fixture,
    binary: &BinaryType,
    args: &[&str],
) -> (Option<i32>, String) {
    let path = fixture.path("out");
    let file = std::fs::File::create(&path).unwrap();
    let mut command = binary.command();
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(file.try_clone().unwrap())
        .stderr(file);
    let status = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .status()
        .await
        .unwrap();
    let written = std::fs::read(&path).unwrap();
    (
        status.code(),
        String::from_utf8_lossy(&written).into_owned(),
    )
}

// Test that, like upstream, whose stdio buffers the output in a file until `exit()` writes
// it, the error of xzdec and lzmadec comes before the output of the files before it when
// stdout and stderr are the same file.
add_test!(error_comes_before_buffered_output, async {
    let mut fixture = fixture_with_xz_files(b"hello\n").await;
    let a = fixture.path("a");
    let output = fixture.run_cargo("xz", &["-k", "--format=lzma", &a]).await;
    assert!(output.status.success(), "{}", output.stderr);
    let compressed = std::fs::read(fixture.path("a.xz")).unwrap();
    std::fs::write(fixture.path("t.xz"), &compressed[..30]).unwrap();
    let [xz, lzma, t, nope] = ["a.xz", "a.lzma", "t.xz", "nope"].map(|f| fixture.path(f));

    let cases = [
        ("xzdec", [&xz, &nope], "No such file or directory"),
        ("xzdec", [&xz, &t], "Unexpected end of input"),
        ("lzmadec", [&lzma, &xz], "File format not recognized"),
    ];
    for (program, args, message) in cases {
        let args = args.map(String::as_str);
        let ours = run_to_one_file(&fixture, &BinaryType::cargo(program), &args).await;
        assert_eq!(
            ours,
            (
                Some(1),
                format!("{program}: {}: {message}\nhello\n", args[1])
            ),
            "{program} {args:?}"
        );

        let Some(upstream_path) = find_upstream_binary(program) else {
            continue;
        };
        let upstream = run_to_one_file(&fixture, &BinaryType::system(program), &args).await;
        let programs = [program, upstream_path.as_str()];
        assert_eq!(
            (ours.0, strip_program_names(&ours.1, &programs)),
            (upstream.0, strip_program_names(&upstream.1, &programs)),
            "{program} {args:?} differs from upstream"
        );
    }
});
