use std::fs::OpenOptions;
use std::io::Write;

use crate::add_test;
use crate::common::{Fixture, SAMPLE_TEXT};

// Test that lzcat fails with trailing garbage by default and succeeds with `--single-stream`.
add_test!(trailing_garbage, async {
    const FILE_NAME: &str = "garbage.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let lzma_path = fixture.lzma_path(FILE_NAME);

    // Produce a valid .lzma file first.
    let out = fixture
        .run_cargo("lzma", &["--lzma1", "preset=6", "-k", &file_path])
        .await;
    assert!(out.status.success(), "lzma failed: {}", out.stderr);

    // Append trailing garbage.
    let mut f = OpenOptions::new()
        .append(true)
        .open(&lzma_path)
        .expect("open .lzma for append");
    f.write_all(b"TRAILING_GARBAGE").expect("append garbage");
    drop(f);

    // Strict by default: should fail.
    let out = fixture.run_cargo("lzcat", &[&lzma_path]).await;
    assert!(!out.status.success(), "lzcat unexpectedly succeeded");

    // Tolerant with --single-stream: should ignore the tail and succeed.
    let out = fixture
        .run_cargo("lzcat", &["--single-stream", &lzma_path])
        .await;
    assert!(
        out.status.success(),
        "lzcat --single-stream failed: {}",
        out.stderr
    );
    assert!(out.stdout_raw == data);
});

// Test `lzcat -f` copies input that isn't in the `.lzma` format verbatim, including `.xz`.
add_test!(force_copies_unknown_input, async {
    const PLAIN: &str = "plain.txt";
    const COMPRESSED: &str = "data.txt";

    let mut fixture = Fixture::with_files(&[PLAIN, COMPRESSED], &[b"plain\n", b"compressed\n"]);
    let plain_path = fixture.path(PLAIN);
    let compressed_path = fixture.path(COMPRESSED);
    let xz_path = fixture.compressed_path(COMPRESSED);
    let lzma_path = fixture.lzma_path(COMPRESSED);
    let output = fixture.run_cargo("xz", &["-k", &compressed_path]).await;
    assert!(output.status.success());
    let output = fixture.run_cargo("lzma", &["-k", &compressed_path]).await;
    assert!(output.status.success());
    let xz_data = std::fs::read(&xz_path).unwrap();

    let output = fixture
        .run_cargo_like_upstream("lzcat", &["-f", &plain_path, &lzma_path, &xz_path], b"")
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(
        output.stdout_raw,
        [b"plain\ncompressed\n".as_slice(), &xz_data].concat()
    );
    assert!(output.stderr.is_empty());

    let output = fixture
        .run_cargo_like_upstream("lzcat", &["--force"], b"data")
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(output.stdout_raw, b"data");

    let output = fixture.run_cargo_like_upstream("lzcat", &[], b"data").await;
    assert!(!output.status.success());
    assert!(output.stdout_raw.is_empty());
    assert_eq!(
        output.stderr,
        "lzcat: (stdin): File format not recognized\n"
    );

    let output = fixture
        .run_cargo_like_upstream("lzcat", &[&xz_path], b"")
        .await;
    assert!(!output.status.success());
    assert_eq!(
        output.stderr,
        format!("lzcat: {xz_path}: File format not recognized\n")
    );
});

// Test `lzcat -f` decodes, instead of copying, a `.lzma` file whose header declares the
// largest uncompressed size upstream accepts (256 GiB).
add_test!(force_decodes_lzma_with_largest_known_size, async {
    const FILE_NAME: &str = "data.txt";
    const CONTENTS: &[u8] = b"hello world\n";

    let mut fixture = Fixture::with_file(FILE_NAME, CONTENTS);
    let file_path = fixture.path(FILE_NAME);
    let lzma_path = fixture.lzma_path(FILE_NAME);
    let output = fixture.run_cargo("lzma", &[&file_path]).await;
    assert!(output.status.success(), "{}", output.stderr);

    // The uncompressed size follows the properties byte and the dictionary size.
    let mut lzma_data = std::fs::read(&lzma_path).unwrap();
    lzma_data[5..13].copy_from_slice(&(1_u64 << 38).to_le_bytes());
    std::fs::write(&lzma_path, &lzma_data).unwrap();

    for args in [vec!["-f", lzma_path.as_str()], vec![lzma_path.as_str()]] {
        let output = fixture.run_cargo("lzcat", &args).await;
        assert!(!output.status.success());
        assert!(CONTENTS.starts_with(&output.stdout_raw));
        assert_eq!(
            output.stderr,
            format!("lzcat: {lzma_path}: Compressed data is corrupt\n")
        );
    }
});
