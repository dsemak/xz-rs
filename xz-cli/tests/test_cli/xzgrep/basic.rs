use crate::add_test;
use crate::common::{BinaryType, Fixture};

// Exits with 0 on a match and with 1 when nothing matches.
add_test!(exit_codes_match_and_no_match, async {
    const FILE: &str = "file.txt";
    let contents = b"hello\nworld\n";

    let mut fixture = Fixture::with_file(FILE, contents);

    let out = fixture.run_cargo("xz", &[&fixture.path(FILE)]).await;
    assert!(out.status.success());

    let file_xz = fixture.compressed_path(FILE);

    let out = fixture.run_cargo("xzgrep", &["hello", &file_xz]).await;
    assert!(out.status.success());
    assert!(out.stdout.contains("hello"));

    let out = fixture.run_cargo("xzgrep", &["nomatch", &file_xz]).await;
    assert!(out.status.code() == Some(1));
});

// With several files, matching lines are prefixed with the file name.
add_test!(multiple_files_prefix_filenames, async {
    const A: &str = "a.txt";
    const B: &str = "b.txt";

    let a = b"foo\n";
    let b = b"bar\nfoo\n";

    let mut fixture = Fixture::with_files(&[A, B], &[a, b]);

    let out = fixture.run_cargo("xz", &[&fixture.path(A)]).await;
    assert!(out.status.success());
    let out = fixture.run_cargo("xz", &[&fixture.path(B)]).await;
    assert!(out.status.success());

    let a_xz = fixture.compressed_path(A);
    let b_xz = fixture.compressed_path(B);

    let out = fixture.run_cargo("xzgrep", &["foo", &a_xz, &b_xz]).await;
    assert!(out.status.success());

    // The labels are the paths as given.
    assert!(out.stdout.contains(&format!("{a_xz}:foo")));
    assert!(out.stdout.contains(&format!("{b_xz}:foo")));
});

// Compressed stdin must be decompressed before grep sees it.
add_test!(stdin_decompresses_before_grep, async {
    let mut fixture = Fixture::with_file("stdin-anchor.txt", b"anchor");

    let compressed = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-c"], b"hello world\n")
        .await;
    assert!(compressed.status.success());
    assert!(!compressed.stdout_raw.is_empty());

    let out = fixture
        .run_with_stdin_raw(
            BinaryType::cargo("xzgrep"),
            &["hello", "-"],
            &compressed.stdout_raw,
        )
        .await;
    assert!(out.status.success());
    assert!(out.stdout.contains("hello world"));
    assert!(!out.stdout.contains("\u{fd}7zXZ"));
});

// Uncompressed stdin is searched as is.
add_test!(stdin_passthrough_uncompressed, async {
    let mut fixture = Fixture::with_file("stdin-anchor.txt", b"anchor");

    let out = fixture
        .run_with_stdin_raw(
            BinaryType::cargo("xzgrep"),
            &["hello", "-"],
            b"hello world\n",
        )
        .await;
    assert!(out.status.success());
    assert!(out.stdout.contains("hello world"));
});

// Decompression has no memory usage limit, although `xz-pipeline` has a default one.
add_test!(decompression_has_no_memory_limit, async {
    const FILE: &str = "big-dict.lzma";

    let mut fixture = Fixture::with_file("stdin-anchor.txt", b"anchor");
    let compressed = fixture
        .run_with_stdin_raw(
            BinaryType::cargo("xz"),
            &["--format=lzma", "-0", "-c"],
            b"hello world\n",
        )
        .await;
    assert!(compressed.status.success());
    let mut compressed = compressed.stdout_raw;
    // A 384 MiB dictionary is the smallest one above the 256 MiB default limit that the
    // `.lzma` decoder accepts. It is allocated but not used.
    compressed[1..5].copy_from_slice(&(384u32 << 20).to_le_bytes());
    std::fs::write(fixture.path(FILE), &compressed).unwrap();

    let out = fixture
        .run_cargo("xzgrep", &["hello", &fixture.path(FILE)])
        .await;
    assert!(out.status.success(), "{}", out.stderr);
    assert!(out.stdout.contains("hello world"));

    let out = fixture
        .run_with_stdin_raw(BinaryType::cargo("xzgrep"), &["hello", "-"], &compressed)
        .await;
    assert!(out.status.success(), "{}", out.stderr);
    assert!(out.stdout.contains("hello world"));
});
