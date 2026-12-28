use std::io::Cursor;

use xz_core::options::DecompressionOptions;
use xz_core::pipeline::decompress;

use crate::add_test;
use crate::common::{generate_random_data, BinaryType, Fixture, Vector, SAMPLE_TEXT};
use crate::MB;

#[cfg(unix)]
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
#[cfg(unix)]
use std::path::PathBuf;

// Test empty file handling
add_test!(empty_file, async {
    const FILE_NAME: &str = "empty.txt";

    let mut fixture = Fixture::with_file(FILE_NAME, b"");

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress empty file
    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    // Decompress and verify
    let output = fixture
        .run_cargo("xz", &["-d", "-f", &compressed_path])
        .await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[]);
});

// Test large file handling (10 MB)
add_test!(large_file, async {
    const FILE_NAME: &str = "large.txt";

    let data = generate_random_data(10 * MB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress large file
    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    // Decompress and verify
    let output = fixture
        .run_cargo("xz", &["-d", "-f", &compressed_path])
        .await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[&data]);
});

// Test corrupted file handling
add_test!(corrupted_file, async {
    const FILE_NAME: &str = "corrupted.xz";

    // Create a corrupted xz file
    let corrupted_data = b"This is not a valid xz file, just some random text";
    let mut fixture = Fixture::with_file(FILE_NAME, corrupted_data);

    let file_path = fixture.path(FILE_NAME);

    // Test should fail gracefully
    let output = fixture.run_cargo("xz", &["-t", &file_path]).await;
    assert!(!output.status.success());

    let output = fixture.run_cargo("xz", &["-d", "-f", &file_path]).await;
    assert!(!output.status.success());

    // Original corrupted file should still exist (with -f it stays)
    fixture.assert_files(&[FILE_NAME], &[corrupted_data]);
});

// Test binary file with all byte values
add_test!(binary_all_bytes, async {
    const FILE_NAME: &str = "all_bytes.bin";

    // Create binary data with all possible byte values
    let mut binary_data = Vec::new();
    for i in 0x00..0xFF {
        binary_data.push(i);
    }
    // Repeat pattern multiple times
    for _ in 0..1000 {
        binary_data.extend_from_slice(&[0x00, 0xFF, 0xAA, 0x55]);
    }

    let mut fixture = Fixture::with_file(FILE_NAME, &binary_data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress binary file
    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    // Decompress and verify
    let output = fixture
        .run_cargo("xz", &["-d", "-f", &compressed_path])
        .await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[&binary_data]);
});

// Test file that cannot be compressed well (random data)
add_test!(incompressible_data, async {
    const FILE_NAME: &str = "random.dat";

    let data = generate_random_data(MB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress random data (likely won't compress well)
    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    // Decompress and verify
    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[&data]);
});

// Test very small file (1 byte)
add_test!(one_byte_file, async {
    const FILE_NAME: &str = "one_byte.txt";

    let data = b"a";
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

// Test file with null bytes
add_test!(null_bytes_file, async {
    const FILE_NAME: &str = "nulls.bin";

    let data = vec![0u8; 1000];
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[&data]);
});

// Test handling of already compressed file
add_test!(already_compressed, async {
    const FILE_NAME: &str = "already.txt";

    let data = b"test data";
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    // First compression
    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Re-compressing in file mode is rejected even with -f (like upstream xz).
    let output = fixture
        .run_cargo("xz", &["-f", "-k", &compressed_path])
        .await;
    assert!(!output.status.success());
    assert!(output
        .stderr
        .contains("File already has '.xz' suffix, skipping"));
    assert!(!fixture.file_exists(&format!("{FILE_NAME}.xz.xz")));
});

// Test decompression of non-existent file
add_test!(non_existent_file, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let non_existent = fixture.path("non_existent.xz");

    let output = fixture.run_cargo("xz", &["-d", &non_existent]).await;
    assert!(!output.status.success());
});

// Test `xz -d` skips `.xz` files with an unknown suffix like upstream xz.
add_test!(decompress_unknown_suffix_is_skipped, async {
    const FILE_NAME: &str = "unknown_suffix_input.bin";

    let mut fixture = Fixture::with_file(FILE_NAME, b"compressed");
    let file_path = fixture.path(FILE_NAME);
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success(), "{}", output.stderr);
    std::fs::rename(fixture.compressed_path(FILE_NAME), &file_path).unwrap();

    let output = fixture
        .run_cargo_like_upstream("xz", &["-d", &file_path], b"")
        .await;
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        output.stderr,
        format!("xz: {file_path}: Filename has an unknown suffix, skipping\n")
    );
});

// Test `xz -d` reports input that isn't compressed as such rather than its suffix, like
// upstream xz, which detects the format before it names the output file.
add_test!(decompress_unrecognized_input_with_unknown_suffix, async {
    let mut fixture = Fixture::with_files(&["b.txt", "b.gz"], &[b"plain\n", b"plain\n"]);
    let txt_path = fixture.path("b.txt");
    let gz_path = fixture.path("b.gz");

    for args in [vec!["-d", &txt_path], vec!["-df", &gz_path]] {
        let output = fixture.run_cargo_like_upstream("xz", &args, b"").await;
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            output.stderr,
            format!("xz: {}: File format not recognized\n", args[1])
        );
    }
    fixture.assert_files(&["b.txt", "b.gz"], &[b"plain\n", b"plain\n"]);
});

// Test `xz -d` reports input that isn't in the selected format instead of an existing
// output file, and leaves that file alone even with `--force`, like upstream xz.
add_test!(decompress_unrecognized_input_keeps_existing_output, async {
    let mut fixture = Fixture::with_files(
        &["plain.xz", "plain", "empty.xz", "empty", "b.txt"],
        &[
            b"plain\n",
            b"existing\n",
            b"",
            b"existing\n",
            b"compressed\n",
        ],
    );
    let output = fixture
        .run_cargo("xz", &["-k", &fixture.path("b.txt")])
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    let plain_path = fixture.path("plain.xz");
    let empty_path = fixture.path("empty.xz");
    let xz_path = fixture.compressed_path("b.txt");

    for args in [
        vec!["-d", &plain_path],
        vec!["-df", &plain_path],
        vec!["-d", &empty_path],
        vec!["-d", "-F", "lzma", &xz_path],
    ] {
        let output = fixture.run_cargo_like_upstream("xz", &args, b"").await;
        assert_eq!(output.status.code(), Some(1));
        let input = args.last().unwrap();
        assert_eq!(
            output.stderr,
            format!("xz: {input}: File format not recognized\n")
        );
    }
    fixture.assert_files(
        &["plain.xz", "plain", "empty", "b.txt"],
        &[b"plain\n", b"existing\n", b"existing\n", b"compressed\n"],
    );
    assert!(fixture.file_exists("empty.xz"));
    assert!(fixture.file_exists("b.txt.xz"));
});

// Test `xz -d` reports a first Block that needs more memory than allowed or a corrupt Stream
// Header instead of an existing output file, and leaves that file alone even with `--force`,
// like upstream xz, which decodes the headers before it opens the output file.
add_test!(decompress_header_errors_keep_existing_output, async {
    let mut fixture = Fixture::with_files(&["big", "bad"], &[b"big\n", b"bad\n"]);
    let big_path = fixture.path("big");
    let bad_path = fixture.path("bad");
    let output = fixture
        .run_cargo("xz", &["--lzma2=dict=8MiB", &big_path, &bad_path])
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    let big_xz_path = fixture.compressed_path("big");
    let bad_xz_path = fixture.compressed_path("bad");
    let big_xz = std::fs::read(&big_xz_path).unwrap();
    let mut bad_xz = std::fs::read(&bad_xz_path).unwrap();
    // Change the Check ID in the Stream Flags, which no longer match their CRC32.
    bad_xz[7] ^= 1;
    std::fs::write(&bad_xz_path, &bad_xz).unwrap();
    std::fs::write(&big_path, b"existing\n").unwrap();
    std::fs::write(&bad_path, b"existing\n").unwrap();

    for args in [&["-d"][..], &["-df"]] {
        let mut big_args = args.to_vec();
        big_args.extend(["-M1MiB", &big_xz_path]);
        let output = fixture.run_cargo("xz", &big_args).await;
        assert_eq!(output.status.code(), Some(1), "{big_args:?}");
        assert!(
            output
                .stderr
                .starts_with(&format!("xz: {big_xz_path}: Memory usage limit reached\n")),
            "{big_args:?}: {}",
            output.stderr
        );

        let mut bad_args = args.to_vec();
        bad_args.push(&bad_xz_path);
        let output = fixture.run_cargo_like_upstream("xz", &bad_args, b"").await;
        assert_eq!(output.status.code(), Some(1), "{bad_args:?}");
        assert_eq!(
            output.stderr,
            format!("xz: {bad_xz_path}: Compressed data is corrupt\n"),
            "{bad_args:?}"
        );
    }
    fixture.assert_files(
        &["big", "bad", "big.xz", "bad.xz"],
        &[b"existing\n", b"existing\n", &big_xz, &bad_xz],
    );
});

// Test `xz -d` warns about an unsupported integrity check before it reports an existing
// output file, like upstream xz, which decodes the headers before it opens the output file.
add_test!(
    decompress_unsupported_check_warning_precedes_existing_output,
    async {
        let vector = Vector::bundled("unsupported-check.xz");
        let mut fixture = Fixture::with_vector(&vector);
        let input_path = fixture.path(vector.name());
        let output_path = fixture.path("unsupported-check");
        std::fs::write(&output_path, b"existing\n").unwrap();

        let output = fixture.run_cargo("xz", &["-d", &input_path]).await;
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            output.stderr,
            format!(
                "xz: {input_path}: Unsupported type of integrity check; not verifying file \
             integrity\nxz: {output_path}: File exists\n"
            )
        );
        fixture.assert_files(
            &[vector.name(), "unsupported-check"],
            &[vector.data(), b"existing\n"],
        );
    }
);

// Test `xz -d --format=raw` reports an existing output file without touching the input or
// that file.
add_test!(decompress_raw_keeps_existing_output, async {
    let mut fixture = Fixture::with_file("data", b"data\n");
    let data_path = fixture.path("data");
    let raw_args = ["--format=raw", "--lzma1=preset=6", "--suffix=.raw"];
    let mut args = raw_args.to_vec();
    args.extend(["-k", &data_path]);
    let output = fixture.run_cargo("xz", &args).await;
    assert!(output.status.success(), "{}", output.stderr);
    let raw_path = fixture.path("data.raw");
    let raw = std::fs::read(&raw_path).unwrap();

    let mut args = raw_args.to_vec();
    args.extend(["-d", &raw_path]);
    let output = fixture.run_cargo("xz", &args).await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, format!("xz: {data_path}: File exists\n"));
    fixture.assert_files(&["data", "data.raw"], &[b"data\n", &raw]);
});

// Test `xz -f` reports options that the encoder rejects without removing an existing output
// file, like upstream xz, which creates the encoder before it opens the output file.
add_test!(compress_invalid_options_keep_existing_output, async {
    let mut fixture = Fixture::with_files(&["data", "data.xz"], &[b"data\n", b"existing\n"]);
    let data_path = fixture.path("data");

    let output = fixture
        .run_cargo("xz", &["-f", "--lzma2=dict=4KiB,lc=4,lp=4", &data_path])
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(
        output
            .stderr
            .ends_with(": The sum of lc and lp must not exceed 4\n"),
        "{}",
        output.stderr
    );
    fixture.assert_files(&["data", "data.xz"], &[b"data\n", b"existing\n"]);
});

// Test `-` as stdin in the middle of the file list.
add_test!(dash_reads_stdin_in_middle, async {
    const FILE_1: &str = "file1.txt";
    const FILE_2: &str = "file2.txt";
    const STDIN_DATA: &str = "stdin data";

    let data_1 = b"file1 data";
    let data_2 = b"file2 data";
    let stdin_data = STDIN_DATA.as_bytes();

    let mut fixture = Fixture::with_files(&[FILE_1, FILE_2], &[data_1, data_2]);

    let path_1 = fixture.path(FILE_1);
    let path_2 = fixture.path(FILE_2);

    // `xz file - file2` should read stdin at '-' and write its output to stdout,
    // while still processing the surrounding files normally.
    let output = fixture
        .run_with_stdin(
            BinaryType::cargo("xz"),
            &["-k", &path_1, "-", &path_2],
            Some(vec![STDIN_DATA]),
        )
        .await;
    assert!(output.status.success());

    // Stdin chunk was compressed to stdout.
    let mut decoded = Vec::new();
    let mut reader = Cursor::new(output.stdout_raw);
    let res = decompress(&mut reader, &mut decoded, &DecompressionOptions::default());
    assert!(res.is_ok());
    assert!(decoded == stdin_data);

    // File inputs were still compressed to their respective output files.
    assert!(fixture.file_exists(&format!("{FILE_1}.xz")));
    assert!(fixture.file_exists(&format!("{FILE_2}.xz")));

    // Originals are kept due to `-k`.
    fixture.assert_files(&[FILE_1, FILE_2], &[data_1, data_2]);
});

// Test upstream behavior: `xz --list` does not accept stdin (`-`).
add_test!(list_rejects_dash_stdin, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let output = fixture
        .run_with_stdin(
            BinaryType::cargo("xz"),
            &["-l", "-"],
            Some(vec!["irrelevant"]),
        )
        .await;
    assert!(!output.status.success());
    assert!(output.stderr.contains("not support"));
});

// Test upstream behavior: `xz --list` does not accept stdin when no files are provided.
add_test!(list_rejects_no_files_stdin, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let output = fixture
        .run_with_stdin(BinaryType::cargo("xz"), &["-l"], Some(vec!["irrelevant"]))
        .await;
    assert!(!output.status.success());
    assert!(output.stderr.contains("not support"));
});

/// Creates a file with a non-UTF-8 name inside the fixture directory.
///
/// Returns `None` (after explaining why on stderr) when the filesystem refuses
/// such names, so the caller can skip the test. APFS reports this as `EILSEQ`;
/// some other filesystems with restricted name encodings (e.g. vfat) report
/// `EINVAL` instead. Any other error fails the test.
///
/// Stable Rust has no runtime "ignore", so a skipped test is still reported as
/// passing; the stderr note (visible with `--nocapture`) is the only sign that
/// the check did not run on such a filesystem.
#[cfg(unix)]
fn create_non_utf8_file(fixture: &Fixture) -> Option<PathBuf> {
    let path = fixture
        .root_dir_path()
        .join(OsStr::from_bytes(b"bad-\xFF-name.txt"));

    match std::fs::write(&path, b"non-utf8-path-data") {
        Ok(()) => Some(path),
        Err(err) if matches!(err.raw_os_error(), Some(libc::EILSEQ | libc::EINVAL)) => {
            eprintln!("skipping: filesystem rejects non-UTF-8 file names: {err}");
            None
        }
        Err(err) => panic!("failed to create {}: {err}", path.display()),
    }
}

// Test that `xz --files` accepts non-UTF8 paths.
#[cfg(unix)]
add_test!(files_accepts_non_utf8_paths, async {
    let mut fixture = Fixture::with_file("placeholder.txt", b"placeholder");
    fixture.remove_file("placeholder.txt");

    let Some(input_path) = create_non_utf8_file(&fixture) else {
        return;
    };

    let list_path = fixture.path("files.list");
    let mut list_content = input_path.as_os_str().as_bytes().to_vec();
    list_content.push(b'\n');
    std::fs::write(&list_path, &list_content).unwrap();

    let output = fixture
        .run_cargo("xz", &[&format!("--files={list_path}"), "-k"])
        .await;
    assert!(
        output.status.success(),
        "xz --files failed: {}",
        output.stderr
    );

    let mut compressed_bytes = input_path.as_os_str().as_bytes().to_vec();
    compressed_bytes.extend_from_slice(b".xz");
    let compressed_path = PathBuf::from(OsString::from_vec(compressed_bytes));
    assert!(compressed_path.exists(), "compressed file was not created");
});

// Test that `xz --files0` accepts non-UTF8 paths.
#[cfg(unix)]
add_test!(files0_accepts_non_utf8_paths, async {
    let mut fixture = Fixture::with_file("placeholder.txt", b"placeholder");
    fixture.remove_file("placeholder.txt");

    let Some(input_path) = create_non_utf8_file(&fixture) else {
        return;
    };

    let mut stdin = input_path.as_os_str().as_bytes().to_vec();
    stdin.push(0);

    let output = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["--files0", "-k"], &stdin)
        .await;
    assert!(
        output.status.success(),
        "xz --files0 failed: {}",
        output.stderr
    );

    let mut compressed_bytes = input_path.as_os_str().as_bytes().to_vec();
    compressed_bytes.extend_from_slice(b".xz");
    let compressed_path = PathBuf::from(OsString::from_vec(compressed_bytes));
    assert!(compressed_path.exists(), "compressed file was not created");
});

// Test upstream-like exit codes and continued processing across multiple files:
// - one file succeeds
// - one file produces a warning (skipped)
// - one file produces a real error
add_test!(exit_codes_ok_warning_error, async {
    const OK_FILE: &str = "ok.txt";
    const WARNING_FILE: &str = "warning.txt.xz";

    let mut fixture = Fixture::with_files(
        &[OK_FILE, WARNING_FILE],
        &[b"ok payload", b"warning payload"],
    );

    let ok_path = fixture.path(OK_FILE);
    let warning_path = fixture.path(WARNING_FILE);
    let missing_path = fixture.path("missing.txt");

    let output = fixture
        .run_cargo("xz", &["-k", &ok_path, &warning_path, &missing_path])
        .await;

    assert_eq!(output.status.code(), Some(1));

    // Successful file is still processed even if later files warn/error.
    assert!(fixture.file_exists(&format!("{OK_FILE}.xz")));

    // Warning file is skipped (already has .xz suffix), so no .xz.xz is created.
    assert!(fixture.file_exists(WARNING_FILE));
    assert!(!fixture.file_exists(&format!("{WARNING_FILE}.xz")));
});

// Test that `xz -f` does not write through a symlink at the destination path.
#[cfg(unix)]
add_test!(force_does_not_overwrite_symlink_target, async {
    let mut fixture = Fixture::with_files(&["a", "victim"], &[b"input data", b"victim data"]);
    std::os::unix::fs::symlink(fixture.path("victim"), fixture.path("a.xz")).unwrap();

    let output = fixture.run_cargo("xz", &["-f", &fixture.path("a")]).await;
    assert!(output.status.success(), "xz -f failed: {}", output.stderr);

    fixture.assert_files(&["victim"], &[b"victim data"]);
    let meta = std::fs::symlink_metadata(fixture.path("a.xz")).unwrap();
    assert!(meta.is_file(), "a.xz should be replaced by a regular file");

    let output = fixture
        .run_cargo("xz", &["-d", &fixture.compressed_path("a")])
        .await;
    assert!(output.status.success(), "xz -d failed: {}", output.stderr);
    fixture.assert_files(&["a"], &[b"input data"]);
});

// Test that `xz -f` does not destroy the input when the destination is a hard link to it.
add_test!(force_with_destination_hard_linked_to_input, async {
    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file("b", data);
    std::fs::hard_link(fixture.path("b"), fixture.path("b.xz")).unwrap();

    let output = fixture.run_cargo("xz", &["-f", &fixture.path("b")]).await;
    assert!(output.status.success(), "xz -f failed: {}", output.stderr);
    assert!(!fixture.file_exists("b"));

    let output = fixture
        .run_cargo("xz", &["-d", &fixture.compressed_path("b")])
        .await;
    assert!(output.status.success(), "xz -d failed: {}", output.stderr);
    fixture.assert_files(&["b"], &[data]);
});

/// Creates a FIFO at `path` with the system `mkfifo` utility.
#[cfg(unix)]
fn mkfifo(path: &str) {
    let status = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success(), "mkfifo failed");
}

// Test that a symlinked input is skipped unless --keep/--force/--stdout is given.
#[cfg(unix)]
add_test!(input_symlink_is_skipped, async {
    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file("target", data);
    std::os::unix::fs::symlink(fixture.path("target"), fixture.path("link")).unwrap();

    let output = fixture.run_cargo("xz", &[&fixture.path("link")]).await;
    assert_eq!(output.status.code(), Some(2));
    assert!(
        output.stderr.contains("Is a symbolic link, skipping"),
        "unexpected stderr: {}",
        output.stderr
    );
    assert!(std::fs::symlink_metadata(fixture.path("link"))
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(!fixture.file_exists("link.xz"));

    let output = fixture
        .run_cargo("xz", &["-k", &fixture.path("link")])
        .await;
    assert!(output.status.success(), "xz -k failed: {}", output.stderr);
    assert!(fixture.file_exists("link.xz"));
    fixture.assert_files(&["target"], &[data]);
});

// Test that an input with more than one hard link is skipped unless --keep/--force is given.
add_test!(input_with_hard_links_is_skipped, async {
    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file("linked", data);
    std::fs::hard_link(fixture.path("linked"), fixture.path("other")).unwrap();

    let output = fixture.run_cargo("xz", &[&fixture.path("linked")]).await;
    assert_eq!(output.status.code(), Some(2));
    assert!(
        output
            .stderr
            .contains("Input file has more than one hard link, skipping"),
        "unexpected stderr: {}",
        output.stderr
    );
    assert!(!fixture.file_exists("linked.xz"));
    fixture.assert_files(&["linked", "other"], &[data, data]);

    let output = fixture
        .run_cargo("xz", &["-f", &fixture.path("linked")])
        .await;
    assert!(output.status.success(), "xz -f failed: {}", output.stderr);
    assert!(fixture.file_exists("linked.xz"));
    fixture.assert_files(&["other"], &[data]);
});

// Test that a directory is skipped without creating an output file.
add_test!(input_directory_is_skipped, async {
    let mut fixture = Fixture::with_file("placeholder", b"");
    std::fs::create_dir(fixture.path("dir")).unwrap();

    for args in [&["-f"][..], &["-c"][..]] {
        let mut args = args.to_vec();
        let dir = fixture.path("dir");
        args.push(&dir);
        let output = fixture.run_cargo("xz", &args).await;
        assert_eq!(output.status.code(), Some(2), "xz {args:?}");
        assert!(
            output.stderr.contains("Is a directory, skipping"),
            "unexpected stderr: {}",
            output.stderr
        );
        assert!(output.stdout_raw.is_empty());
    }
    assert!(!fixture.file_exists("dir.xz"));
});

// Test that a setuid input is skipped unless --keep/--force is given.
#[cfg(unix)]
add_test!(input_setuid_is_skipped, async {
    use std::os::unix::fs::PermissionsExt;

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file("setuid", data);
    std::fs::set_permissions(
        fixture.path("setuid"),
        std::fs::Permissions::from_mode(0o4644),
    )
    .unwrap();

    let output = fixture.run_cargo("xz", &[&fixture.path("setuid")]).await;
    assert_eq!(output.status.code(), Some(2));
    assert!(
        output
            .stderr
            .contains("File has setuid or setgid bit set, skipping"),
        "unexpected stderr: {}",
        output.stderr
    );
    assert!(!fixture.file_exists("setuid.xz"));

    let output = fixture
        .run_cargo("xz", &["-k", &fixture.path("setuid")])
        .await;
    assert!(output.status.success(), "xz -k failed: {}", output.stderr);
    assert!(fixture.file_exists("setuid.xz"));
});

// Test that a FIFO is skipped without blocking when the output goes to a file or --list.
#[cfg(unix)]
add_test!(input_fifo_is_skipped_without_blocking, async {
    let mut fixture = Fixture::with_file("placeholder", b"");
    let fifo = fixture.path("fifo");
    mkfifo(&fifo);

    for args in [&[][..], &["-l"][..]] {
        let mut args = args.to_vec();
        args.push(&fifo);
        let output = fixture.run_cargo("xz", &args).await;
        assert_eq!(output.status.code(), Some(2), "xz {args:?}");
        assert!(
            output.stderr.contains("Not a regular file, skipping"),
            "unexpected stderr: {}",
            output.stderr
        );
    }
    assert!(!fixture.file_exists("fifo.xz"));
});

// Test that a FIFO is read to the end with --stdout, waiting for a slow writer.
#[cfg(unix)]
add_test!(stdout_reads_fifo_from_slow_writer, async {
    let data = generate_random_data(256 * 1024);
    let mut fixture = Fixture::with_file("placeholder", b"");
    let fifo = fixture.path("fifo");
    mkfifo(&fifo);

    let writer = {
        let fifo = fifo.clone();
        let data = data.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            std::fs::write(fifo, data).unwrap();
        })
    };

    let output = fixture.run_cargo("xz", &["-c", &fifo]).await;
    writer.join().unwrap();
    assert!(output.status.success(), "xz -c failed: {}", output.stderr);

    let mut decoded = Vec::new();
    let mut reader = Cursor::new(output.stdout_raw);
    decompress(&mut reader, &mut decoded, &DecompressionOptions::default()).unwrap();
    assert!(decoded == data);
});

// Test that decompressing a truncated file fails without leaving the partial output behind,
// so that the input is kept and decompressing it again doesn't fail because the output
// already exists.
add_test!(truncated_input_leaves_no_output, async {
    const FILE_NAME: &str = "truncated.txt";

    let data = generate_random_data(MB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);
    let output = fixture.run_cargo("xz", &[&fixture.path(FILE_NAME)]).await;
    assert!(output.status.success(), "xz failed: {}", output.stderr);

    let compressed_path = fixture.compressed_path(FILE_NAME);
    let compressed = std::fs::read(&compressed_path).unwrap();
    let truncated = &compressed[..compressed.len() / 2];
    std::fs::write(&compressed_path, truncated).unwrap();

    for args in [&["-d"][..], &["-d"], &["-dk"]] {
        let mut args = args.to_vec();
        args.push(&compressed_path);
        let output = fixture.run_cargo("xz", &args).await;
        assert_eq!(output.status.code(), Some(1), "xz {args:?}");
        assert_eq!(
            output.stderr,
            format!("xz: {compressed_path}: Unexpected end of input\n"),
            "xz {args:?}"
        );
        assert!(!fixture.file_exists(FILE_NAME), "xz {args:?}");
        assert!(
            std::fs::read(&compressed_path).unwrap() == truncated,
            "xz {args:?} changed the input"
        );
    }
});

// Test that the input is not removed if it is replaced while it is compressed, which is only a
// warning, like upstream.
#[cfg(unix)]
add_test!(replaced_input_is_not_removed, async {
    const FILE_NAME: &str = "replaced";

    let mut fixture = Fixture::with_file(FILE_NAME, &generate_random_data(2 * MB));
    let input = fixture.path(FILE_NAME);
    let moved = fixture.path("moved");

    // The output is created once the input has been opened. Compressing the input takes
    // much longer than replacing it then; if xz ever finished first, renaming the removed
    // input would fail, so the test cannot pass by accident.
    let replacer = {
        let input = input.clone();
        let output = PathBuf::from(fixture.compressed_path(FILE_NAME));
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + crate::MAX_DURATION;
            while !output.exists() {
                assert!(std::time::Instant::now() < deadline, "no output created");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            std::fs::rename(&input, moved).unwrap();
            std::fs::write(&input, b"new\n").unwrap();
        })
    };

    let output = fixture.run_cargo("xz", &["-T1", "-6e", &input]).await;
    replacer.join().unwrap();
    assert_eq!(output.status.code(), Some(2), "stderr: {}", output.stderr);
    assert_eq!(
        output.stderr,
        format!("xz: {input}: File seems to have been moved, not removing\n")
    );
    assert_eq!(std::fs::read(&input).unwrap(), b"new\n");
    assert!(fixture.file_exists("moved"));
    assert!(fixture.file_exists(&format!("{FILE_NAME}.xz")));
});

// Test that failing to remove the input is only a warning, like upstream.
#[cfg(target_os = "macos")]
add_test!(failure_to_remove_input_is_a_warning, async {
    const FILE_NAME: &str = "immutable";

    /// Sets the user immutable flag of a file while it is alive, so that the file can be
    /// removed afterwards even if the test fails.
    struct Immutable(std::ffi::CString);

    impl Immutable {
        fn set(path: &str) -> Self {
            let path = std::ffi::CString::new(path).unwrap();
            // SAFETY: `path` is a valid NUL-terminated string.
            assert_eq!(
                unsafe { libc::chflags(path.as_ptr(), libc::UF_IMMUTABLE) },
                0
            );
            Self(path)
        }
    }

    impl Drop for Immutable {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid NUL-terminated string.
            unsafe { libc::chflags(self.0.as_ptr(), 0) };
        }
    }

    let mut fixture = Fixture::with_file(FILE_NAME, SAMPLE_TEXT.as_bytes());
    let input = fixture.path(FILE_NAME);
    let immutable = Immutable::set(&input);

    let output = fixture.run_cargo("xz", &[&input]).await;
    drop(immutable);
    assert_eq!(output.status.code(), Some(2), "stderr: {}", output.stderr);
    assert_eq!(
        output.stderr,
        format!("xz: {input}: Cannot remove: Operation not permitted\n")
    );
    assert!(fixture.file_exists(FILE_NAME));
    assert!(fixture.file_exists(&format!("{FILE_NAME}.xz")));
});

// Test compressing stdin that is larger than the pipe buffers with one thread. The
// single-threaded encoder writes compressed output while it is still reading its input, so
// this deadlocks unless stdin is written while stdout is read.
add_test!(single_threaded_stdin_larger_than_pipe_buffer, async {
    let data = generate_random_data(4 * MB);
    let mut fixture = Fixture::with_file("dummy", b"");

    let compressed = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-T1", "-c"], &data)
        .await;
    assert!(compressed.status.success(), "{}", compressed.stderr);

    let decompressed = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-dc"], &compressed.stdout_raw)
        .await;
    assert!(decompressed.status.success(), "{}", decompressed.stderr);
    assert!(decompressed.stdout_raw == data);
});
