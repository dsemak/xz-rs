use std::fs;

use crate::add_test;
use crate::common::{generated_random, BinaryType, Fixture, SAMPLE_TEXT};

// Test .xz format compatibility
add_test!(xz_format, async {
    const FILE_NAME: &str = "test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress to .xz format
    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    // Decompress .xz file
    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[data]);
});

// Test file without extension
add_test!(no_extension, async {
    const FILE_NAME: &str = "README";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress file without extension
    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    // Decompress
    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[data]);
});

// Test file with multiple dots
add_test!(multiple_dots, async {
    const FILE_NAME: &str = "archive.tar.backup.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress file with multiple dots
    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    // Decompress
    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[data]);
});

// Test different file types
add_test!(various_extensions, async {
    const FILES: [&str; 5] = [
        "document.txt",
        "script.sh",
        "data.json",
        "archive.tar",
        "image.bmp",
    ];

    let data = SAMPLE_TEXT.as_bytes();

    for file_name in FILES {
        let mut fixture = Fixture::with_file(file_name, data);

        let file_path = fixture.path(file_name);
        let compressed_path = fixture.compressed_path(file_name);

        // Compress
        let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
        assert!(output.status.success(), "Failed for {file_name}");

        fixture.remove_file(file_name);

        // Decompress
        let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
        assert!(output.status.success(), "Failed for {file_name}");

        fixture.assert_files(&[file_name], &[data]);
    }
});

// Test file with leading dots (hidden files)
add_test!(hidden_file, async {
    const FILE_NAME: &str = ".hidden";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[data]);
});

// Test file with special characters in name
add_test!(special_chars_in_name, async {
    const FILE_NAME: &str = "file-with_special.chars.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[data]);
});

// Test .tar.xz handling (common combination)
add_test!(tar_xz_format, async {
    const FILE_NAME: &str = "archive.tar";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress .tar to .tar.xz
    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());
    assert!(fixture.file_exists("archive.tar.xz"));

    fixture.remove_file(FILE_NAME);

    // Decompress .tar.xz back to .tar
    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[data]);
});

// Test `xz --format=lzma` creates `.lzma` output and is decodable.
add_test!(lzma_format_via_xz, async {
    const FILE_NAME: &str = "test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let lzma_path = fixture.lzma_path(FILE_NAME);

    // Compress to .lzma using xz
    let output = fixture
        .run_cargo("xz", &["--format=lzma", "-k", &file_path])
        .await;
    assert!(output.status.success(), "xz failed: {}", output.stderr);
    assert!(fixture.file_exists("test.txt.lzma"));

    fixture.remove_file(FILE_NAME);

    // Decompress .lzma back using xz auto decoder
    let output = fixture.run_cargo("xz", &["-d", &lzma_path]).await;
    assert!(output.status.success(), "xz -d failed: {}", output.stderr);

    fixture.assert_files(&[FILE_NAME], &[data]);
});

// Test `.xz` mode accepts `--lzma2` together with a custom suffix.
add_test!(xz_format_with_lzma2_suffix_roundtrip, async {
    const FILE_NAME: &str = "lzma2_suffix.txt";
    const XZ_FILE: &str = "lzma2_suffix.txt.foo";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let xz_path = fixture.path(XZ_FILE);

    let output = fixture
        .run_cargo(
            "xz",
            &["-z", "-k", "--suffix=.foo", "--lzma2=preset=0", &file_path],
        )
        .await;
    assert!(output.status.success());
    assert!(fixture.file_exists(XZ_FILE));

    fixture.remove_file(FILE_NAME);

    let output = fixture
        .run_cargo("xz", &["-d", "--suffix=.foo", &xz_path])
        .await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[data]);
    assert!(!fixture.file_exists(XZ_FILE));
});

// Test raw mode accepts an explicit suffix in file mode for compression and decompression.
add_test!(raw_format_with_suffix_roundtrip, async {
    const FILE_NAME: &str = "raw_suffix.txt";
    const RAW_FILE: &str = "raw_suffix.txt.foo";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let raw_path = fixture.path(RAW_FILE);

    let output = fixture
        .run_cargo(
            "xz",
            &[
                "-z",
                "-k",
                "--format=raw",
                "--lzma1=preset=0",
                "--suffix=.foo",
                &file_path,
            ],
        )
        .await;
    assert!(output.status.success());
    assert!(fixture.file_exists(RAW_FILE));

    fixture.remove_file(FILE_NAME);

    let output = fixture
        .run_cargo(
            "xz",
            &[
                "-d",
                "--format=raw",
                "--lzma1=preset=0",
                "--suffix=.foo",
                &raw_path,
            ],
        )
        .await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[data]);
    assert!(!fixture.file_exists(RAW_FILE));
});

// Test raw mode still rejects file mode when no suffix is available for renaming.
add_test!(raw_format_without_suffix_rejected_in_file_mode, async {
    const FILE_NAME: &str = "raw_no_suffix.txt";
    const RAW_FILE: &str = "raw_no_suffix.txt.foo";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let raw_path = fixture.path(RAW_FILE);

    let output = fixture
        .run_cargo(
            "xz",
            &["-z", "-k", "--format=raw", "--lzma1=preset=0", &file_path],
        )
        .await;
    assert!(!output.status.success());
    assert!(!fixture.file_exists(RAW_FILE));

    let output = fixture
        .run_cargo(
            "xz",
            &[
                "-z",
                "-k",
                "--format=raw",
                "--lzma1=preset=0",
                "--suffix=.foo",
                &file_path,
            ],
        )
        .await;
    assert!(output.status.success());
    assert!(fixture.file_exists(RAW_FILE));

    fixture.remove_file(FILE_NAME);

    let output = fixture
        .run_cargo("xz", &["-d", "--format=raw", "--lzma1=preset=0", &raw_path])
        .await;
    assert!(!output.status.success());
    assert!(fixture.file_exists(RAW_FILE));
    assert!(!fixture.file_exists(FILE_NAME));
});

// Test raw mode detects implicit stdout when reading from stdin.
add_test!(raw_format_stdin_writes_to_stdout, async {
    let mut fixture = Fixture::with_file("stdin-anchor.txt", b"anchor");

    let output = fixture
        .run_with_stdin_raw(
            BinaryType::cargo("xz"),
            &["--format=raw", "--lzma1=preset=0"],
            b"foo",
        )
        .await;
    assert!(output.status.success());
    assert!(!output.stdout_raw.is_empty());
});

// Test that, like upstream, raw mode without --suffix is not refused when only standard input
// is named, as its output is written to stdout.
add_test!(raw_format_stdin_operands_do_not_require_suffix, async {
    let mut fixture = Fixture::with_file("stdin-anchor.txt", b"anchor");

    let output = fixture
        .run_with_stdin_raw(
            BinaryType::cargo("xz"),
            &["--format=raw", "--lzma1=preset=0", "-", "-"],
            b"foo",
        )
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert!(output.stderr.is_empty(), "{}", output.stderr);
    assert!(!output.stdout_raw.is_empty());
});

// Test raw mode reports empty input as truncated, from stdin and from files, like upstream.
add_test!(raw_format_empty_input_is_unexpected_end, async {
    const FILE_NAME: &str = "empty.raw";

    let mut fixture = Fixture::with_file(FILE_NAME, b"");
    let file_path = fixture.path(FILE_NAME);

    let output = fixture
        .run_cargo(
            "xz",
            &["-dc", "--format=raw", "--lzma1=preset=0", &file_path],
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        format!("xz: {file_path}: Unexpected end of input\n")
    );
    assert!(output.stdout_raw.is_empty());

    let output = fixture
        .run_with_stdin_raw(
            BinaryType::cargo("xz"),
            &["-dc", "--format=raw", "--lzma1=preset=0"],
            b"",
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, "xz: (stdin): Unexpected end of input\n");
    assert!(output.stdout_raw.is_empty());
});

// Test input after a raw or `.lzma` stream is corrupt data, and is ignored with
// `--single-stream`, like upstream: neither format can be concatenated.
add_test!(raw_and_lzma_formats_reject_trailing_input, async {
    let mut fixture = Fixture::with_file("stdin-anchor.txt", b"anchor");

    for format in [
        &["--format=raw", "--lzma1=preset=6"][..],
        &["--format=lzma"],
    ] {
        let compress_args = [&["-c"], format].concat();
        let compressed = fixture
            .run_with_stdin_raw(BinaryType::cargo("xz"), &compress_args, b"hello\n")
            .await;
        assert!(
            compressed.status.success(),
            "{format:?}: {}",
            compressed.stderr
        );
        let stream = compressed.stdout_raw;

        let concatenated = [stream.as_slice(), stream.as_slice()].concat();
        let with_garbage = [stream.as_slice(), b"garbage"].concat();
        for input in [&concatenated, &with_garbage] {
            let decompress_args = [&["-dc"], format].concat();
            let output = fixture
                .run_cargo_like_upstream("xz", &decompress_args, input)
                .await;
            assert_eq!(output.status.code(), Some(1), "{format:?}");
            assert_eq!(output.stdout_raw, b"hello\n", "{format:?}");
            assert_eq!(
                output.stderr, "xz: (stdin): Compressed data is corrupt\n",
                "{format:?}"
            );

            let single_stream_args = [&["-dc", "--single-stream"], format].concat();
            let output = fixture
                .run_cargo_like_upstream("xz", &single_stream_args, input)
                .await;
            assert!(output.status.success(), "{format:?}: {}", output.stderr);
            assert_eq!(output.stdout_raw, b"hello\n", "{format:?}");
            assert!(output.stderr.is_empty(), "{format:?}: {}", output.stderr);
        }
    }
});

// Test the output decoded before an error is written, like upstream, also when the decoder
// detects the error in the same step: a complete stream followed by a corrupt `.xz` Stream
// or by a second `.lzma` stream (which can't be concatenated), from stdin and from a file.
add_test!(output_before_corrupt_stream_is_written, async {
    const FILE_NAME: &str = "corrupt";
    let mut fixture = Fixture::with_file(FILE_NAME, b"");

    let mut inputs = Vec::new();
    for format in ["--format=xz", "--format=lzma"] {
        let compressed = fixture
            .run_with_stdin_raw(BinaryType::cargo("xz"), &["-c", format], b"hello\n")
            .await;
        assert!(
            compressed.status.success(),
            "{format}: {}",
            compressed.stderr
        );
        let stream = compressed.stdout_raw;
        let mut second_stream = stream.clone();
        if format == "--format=xz" {
            // Corrupt the CRC32 of the Stream Header, which follows the magic bytes and the
            // Stream Flags.
            second_stream[8] ^= 0x01;
        }
        inputs.push([stream, second_stream].concat());
    }

    let file_path = fixture.path(FILE_NAME);
    for input in &inputs {
        fs::write(&file_path, input).unwrap();
        for (args, name) in [
            (&["-dc"][..], "(stdin)"),
            (&["-dc", "-T2"], "(stdin)"),
            (&["-dc", &file_path], file_path.as_str()),
        ] {
            let output = fixture.run_cargo_like_upstream("xz", args, input).await;
            assert_eq!(output.status.code(), Some(1), "{args:?}");
            assert_eq!(output.stdout_raw, b"hello\n", "{args:?}");
            assert_eq!(
                output.stderr,
                format!("xz: {name}: Compressed data is corrupt\n"),
                "{args:?}"
            );
        }
    }
});

// Test that decompressing a Stream corrupted in the middle writes the data decoded before
// the corruption was detected, and the same data as upstream when it's installed.
add_test!(output_before_corruption_is_written, async {
    const FILE_NAME: &str = "random.bin";
    const CORRUPT_NAME: &str = "corrupt.xz";

    let data = generated_random();
    let mut fixture = Fixture::with_file(FILE_NAME, &data);
    let file_path = fixture.path(FILE_NAME);
    let output = fixture.run_cargo("xz", &["-k", "-0", &file_path]).await;
    assert!(output.status.success(), "{}", output.stderr);
    let compressed = fs::read(fixture.compressed_path(FILE_NAME)).unwrap();
    let corrupt_path = fixture.path(CORRUPT_NAME);

    for position in [1, 2, 3] {
        let mut corrupt = compressed.clone();
        let index = corrupt.len() * position / 4;
        corrupt[index] ^= 0x5A;
        fs::write(&corrupt_path, &corrupt).unwrap();

        let output = fixture
            .run_cargo_like_upstream("xz", &["-dc", &corrupt_path], b"")
            .await;
        assert_eq!(output.status.code(), Some(1), "byte {index}");
        assert_eq!(
            output.stderr,
            format!("xz: {corrupt_path}: Compressed data is corrupt\n"),
            "byte {index}"
        );
        // The data hardly compresses, so the data before the corrupt byte is about as
        // long as the compressed data before it.
        let intact = index * 9 / 10;
        assert!(output.stdout_raw.len() >= intact, "byte {index}");
        assert!(
            output.stdout_raw[..intact] == data[..intact],
            "byte {index}"
        );
    }
});

// Test `-dc` rejects input that isn't compressed, from stdin and from files, like upstream.
add_test!(
    decompress_stdout_rejects_unknown_input_without_force,
    async {
        const FILE_NAME: &str = "plain.txt";

        let mut fixture = Fixture::with_file(FILE_NAME, b"hello\n");
        let file_path = fixture.path(FILE_NAME);

        let output = fixture
            .run_cargo_like_upstream("xz", &["-dc"], b"data")
            .await;
        assert!(!output.status.success());
        assert!(output.stdout_raw.is_empty());
        assert_eq!(output.stderr, "xz: (stdin): File format not recognized\n");

        let output = fixture.run_cargo_like_upstream("xz", &["-dc"], b"").await;
        assert!(!output.status.success());
        assert_eq!(output.stderr, "xz: (stdin): File format not recognized\n");

        let output = fixture
            .run_cargo_like_upstream("xz", &["-dc", &file_path], b"")
            .await;
        assert!(!output.status.success());
        assert!(output.stdout_raw.is_empty());
        assert_eq!(
            output.stderr,
            format!("xz: {file_path}: File format not recognized\n")
        );
    }
);

// Test `-dcf` copies unrecognized stdin and files verbatim between decompressed files.
add_test!(decompress_stdout_force_copies_unknown_input, async {
    const PLAIN: &str = "plain.txt";
    const EMPTY: &str = "empty";
    const COMPRESSED: &str = "data.txt";

    let mut fixture = Fixture::with_files(
        &[PLAIN, EMPTY, COMPRESSED],
        &[b"plain\n", b"", b"compressed\n"],
    );
    let plain_path = fixture.path(PLAIN);
    let empty_path = fixture.path(EMPTY);
    let compressed_path = fixture.compressed_path(COMPRESSED);
    let output = fixture.run_cargo("xz", &[&fixture.path(COMPRESSED)]).await;
    assert!(output.status.success());

    for args in [
        ["-dcf"].as_slice(),
        &["-d", "-c", "-f", "-q"],
        &["--decompress", "--stdout", "--force"],
    ] {
        let output = fixture.run_cargo_like_upstream("xz", args, b"data").await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout_raw, b"data");
        assert!(output.stderr.is_empty());
    }

    let output = fixture.run_cargo_like_upstream("xz", &["-dcf"], b"").await;
    assert!(output.status.success(), "{}", output.stderr);
    assert!(output.stdout_raw.is_empty());

    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &[
                "-dcf",
                &compressed_path,
                &plain_path,
                &empty_path,
                &compressed_path,
            ],
            b"",
        )
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(output.stdout_raw, b"compressed\nplain\ncompressed\n");
    assert!(output.stderr.is_empty());
    fixture.assert_files(&[PLAIN, EMPTY], &[b"plain\n", b""]);
});

// Test `-dcf` copies input that isn't in the format selected with `--format` unchanged.
add_test!(decompress_stdout_force_copies_other_formats, async {
    const FILE_NAME: &str = "data.txt";

    let data = b"compressed\n";
    let mut fixture = Fixture::with_file(FILE_NAME, data);
    let file_path = fixture.path(FILE_NAME);
    let xz_path = fixture.compressed_path(FILE_NAME);
    let lzma_path = fixture.lzma_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());
    let output = fixture
        .run_cargo("xz", &["--format=lzma", "-k", &file_path])
        .await;
    assert!(output.status.success());
    let xz_data = fs::read(&xz_path).unwrap();
    let lzma_data = fs::read(&lzma_path).unwrap();

    let output = fixture
        .run_cargo_like_upstream("xz", &["-dcf", "--format=xz", &lzma_path, &xz_path], b"")
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(output.stdout_raw, [lzma_data.as_slice(), data].concat());

    let output = fixture
        .run_cargo_like_upstream("xz", &["-dcf", "--format=lzma", &xz_path, &lzma_path], b"")
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(output.stdout_raw, [xz_data.as_slice(), data].concat());

    let output = fixture
        .run_cargo_like_upstream("xz", &["-dc", "--format=lzma", &xz_path], b"")
        .await;
    assert!(!output.status.success());
    assert_eq!(
        output.stderr,
        format!("xz: {xz_path}: File format not recognized\n")
    );
});

// Test `--force` doesn't copy unrecognized input when testing or decompressing to a file.
add_test!(force_without_stdout_rejects_unknown_input, async {
    const FILE_NAME: &str = "plain.xz";

    let mut fixture = Fixture::with_file(FILE_NAME, b"hello\n");
    let file_path = fixture.path(FILE_NAME);

    let output = fixture
        .run_cargo_like_upstream("xz", &["-tf"], b"data")
        .await;
    assert!(!output.status.success());
    assert!(output.stdout_raw.is_empty());
    assert_eq!(output.stderr, "xz: (stdin): File format not recognized\n");

    let output = fixture
        .run_cargo_like_upstream("xz", &["-tf", &file_path], b"")
        .await;
    assert!(!output.status.success());

    let output = fixture.run_cargo("xz", &["-df", &file_path]).await;
    assert!(!output.status.success());
    assert_eq!(
        output.stderr,
        format!("xz: {file_path}: File format not recognized\n")
    );
    fixture.assert_files(&[FILE_NAME], &[b"hello\n"]);
    assert!(!fixture.file_exists("plain"));
});

// Test raw mode rejects --files without a suffix because it cannot derive output names.
add_test!(raw_format_files_requires_suffix, async {
    const FILE_NAME: &str = "raw_files_input.txt";
    const LIST_FILE: &str = "raw_files_list.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let list_path = fixture.path(LIST_FILE);
    fs::write(&list_path, format!("{file_path}\n")).unwrap();

    let output = fixture
        .run_cargo(
            "xz",
            &[
                "--format=raw",
                "--lzma1=preset=0",
                &format!("--files={list_path}"),
            ],
        )
        .await;
    assert!(!output.status.success());
    assert!(!fixture.file_exists("raw_files_input.txt.foo"));
});

// Test raw mode accepts --files when an explicit suffix is provided.
add_test!(raw_format_files_accepts_suffix, async {
    const FILE_NAME: &str = "raw_files_suffix_input.txt";
    const LIST_FILE: &str = "raw_files_suffix_list.txt";
    const RAW_FILE: &str = "raw_files_suffix_input.txt.foo";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let list_path = fixture.path(LIST_FILE);
    fs::write(&list_path, format!("{file_path}\n")).unwrap();

    let output = fixture
        .run_cargo(
            "xz",
            &[
                "-z",
                "-k",
                "--format=raw",
                "--lzma1=preset=0",
                "--suffix=.foo",
                &format!("--files={list_path}"),
            ],
        )
        .await;
    assert!(output.status.success());
    assert!(fixture.file_exists(RAW_FILE));
});

// Test raw mode rejects --files0 without a suffix because it cannot derive output names.
add_test!(raw_format_files0_requires_suffix, async {
    const FILE_NAME: &str = "raw_files0_input.txt";
    const LIST_FILE: &str = "raw_files0_list.bin";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let list_path = fixture.path(LIST_FILE);
    let mut list_bytes = Vec::new();
    list_bytes.extend_from_slice(file_path.as_bytes());
    list_bytes.push(0);
    fs::write(&list_path, list_bytes).unwrap();

    let output = fixture
        .run_cargo(
            "xz",
            &[
                "--format=raw",
                "--lzma1=preset=0",
                &format!("--files0={list_path}"),
            ],
        )
        .await;
    assert!(!output.status.success());
    assert!(!fixture.file_exists("raw_files0_input.txt.foo"));
});

// Test raw mode accepts --files0 when an explicit suffix is provided.
add_test!(raw_format_files0_accepts_suffix, async {
    const FILE_NAME: &str = "raw_files0_suffix_input.txt";
    const LIST_FILE: &str = "raw_files0_suffix_list.bin";
    const RAW_FILE: &str = "raw_files0_suffix_input.txt.foo";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let list_path = fixture.path(LIST_FILE);
    let mut list_bytes = Vec::new();
    list_bytes.extend_from_slice(file_path.as_bytes());
    list_bytes.push(0);
    fs::write(&list_path, list_bytes).unwrap();

    let output = fixture
        .run_cargo(
            "xz",
            &[
                "-z",
                "-k",
                "--format=raw",
                "--lzma1=preset=0",
                "--suffix=.foo",
                &format!("--files0={list_path}"),
            ],
        )
        .await;
    assert!(output.status.success());
    assert!(fixture.file_exists(RAW_FILE));
});

// Test file already with .xz extension
add_test!(already_xz_extension, async {
    const FILE_NAME: &str = "file.xz";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    // Compress file that already has .xz extension
    let output = fixture.run_cargo("xz", &["-f", "-k", &file_path]).await;
    assert!(!output.status.success());
    assert!(output
        .stderr
        .contains("File already has '.xz' suffix, skipping"));
    assert!(!fixture.file_exists("file.xz.xz"));
});

// Test Unicode filename
add_test!(unicode_filename, async {
    const FILE_NAME: &str = "тест.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[data]);
});
