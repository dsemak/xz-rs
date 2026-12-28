use std::process::Stdio;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{run_xzless, run_xzless_with_env};
use crate::add_test;
use crate::common::{path_with_first, xz_dir, BinaryType, Fixture};

// xzless shows the decompressed contents of `.xz` files.
add_test!(shows_decompressed_content, async {
    const FILE: &str = "file.txt";
    let contents = b"line one\nline two\n";

    let mut fixture = Fixture::with_file(FILE, contents);

    let out = fixture.run_cargo("xz", &["-k", &fixture.path(FILE)]).await;
    assert!(out.status.success());

    let file_xz = fixture.compressed_path(FILE);
    let Some(out) = run_xzless(&mut fixture, &[&file_xz], b"").await else {
        return;
    };

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert!(out.stdout_raw == contents);
});

// Compressed data is recognized by its contents rather than by the file name suffix, and data
// in another format is shown as it is.
add_test!(compressed_data_is_recognized_by_contents, async {
    let mut fixture = Fixture::with_file("a", b"hello\n");
    let out = fixture.run_cargo("xz", &["-k", &fixture.path("a")]).await;
    assert!(out.status.success(), "{}", out.stderr);
    let compressed = std::fs::read(fixture.compressed_path("a")).unwrap();
    let lzma = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-c", "-Flzma"], b"lzma\n")
        .await;
    assert!(lzma.status.success(), "{}", lzma.stderr);
    // Data that looks like gzip, which `xz` leaves for `less` to show as it is.
    let gzip_like = b"\x1f\x8b\x08\x00not really gzip\n";
    for (name, contents) in [
        ("noext", &compressed[..]),
        ("a.txz", &compressed),
        ("a.tlz", &lzma.stdout_raw),
        ("g.gz", gzip_like),
    ] {
        std::fs::write(fixture.path(name), contents).unwrap();
    }

    let (noext, txz, tlz, gz) = (
        fixture.path("noext"),
        fixture.path("a.txz"),
        fixture.path("a.tlz"),
        fixture.path("g.gz"),
    );
    let Some(out) = run_xzless(&mut fixture, &[&noext, &txz, &tlz, &gz], b"").await else {
        return;
    };

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    let mut expected = b"hello\nhello\nlzma\n".to_vec();
    expected.extend_from_slice(gzip_like);
    assert!(out.stdout_raw == expected, "{:?}", out.stdout);
    assert_eq!(out.stderr, "");
});

// `PAGER` doesn't select the pager, which is always `less`, and `LESSOPEN` is replaced by the
// input preprocessor that decompresses the files.
add_test!(pager_and_input_preprocessor_cannot_be_changed, async {
    let mut fixture = Fixture::with_file("a.txt", b"hello\n");
    let out = fixture.run_cargo("xz", &[&fixture.path("a.txt")]).await;
    assert!(out.status.success(), "{}", out.stderr);
    let a_xz = fixture.compressed_path("a.txt");

    let env_vars = [("PAGER", "cat -n"), ("LESSOPEN", "|echo PRE %s")];
    let Some(out) = run_xzless_with_env(&mut fixture, &[&a_xz], b"", &env_vars).await else {
        return;
    };

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "hello\n");
    assert_eq!(out.stderr, "");
});

// Compressed stdin must be decompressed before the pager sees it.
add_test!(stdin_decompresses_before_pager, async {
    let mut fixture = Fixture::with_file("stdin-anchor.txt", b"anchor");
    let contents = b"line one\nline two\n";

    let compressed = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-c"], contents)
        .await;
    assert!(compressed.status.success());

    let Some(out) = run_xzless(&mut fixture, &[], &compressed.stdout_raw).await else {
        return;
    };

    assert!(out.status.success(), "{}", out.stderr);
    assert_eq!(out.stdout_raw.as_slice(), contents);
});

// Uncompressed stdin reaches the pager unchanged.
add_test!(stdin_plain_passes_through_to_pager, async {
    let mut fixture = Fixture::with_file("stdin-anchor.txt", b"anchor");
    let contents = b"line one\nline two\n";

    let Some(out) = run_xzless(&mut fixture, &[], contents).await else {
        return;
    };

    assert!(out.status.success(), "{}", out.stderr);
    assert_eq!(out.stdout_raw.as_slice(), contents);
});

// `less` reads the input preprocessor through a pipe, so data is shown as it is decompressed,
// before the end of the input.
add_test!(input_is_shown_as_it_is_decompressed, async {
    if which::which("less").is_err() {
        return;
    }
    let mut child = tokio::process::Command::from(BinaryType::cargo("xzless").command())
        .env("PATH", path_with_first(&xz_dir()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    // Enough data to get through the buffers of `xz` and `less` while stdin stays open.
    let data = "y\n".repeat(512 * 1024);
    let mut stdin = child.stdin.take().unwrap();
    let writer = tokio::spawn(async move {
        // Writing fails once xzless has been killed.
        let _ = stdin.write_all(data.as_bytes()).await;
        stdin
    });

    let mut stdout = child.stdout.take().unwrap();
    let mut shown = [0u8; 4];
    stdout.read_exact(&mut shown).await.unwrap();
    assert_eq!(&shown, b"y\ny\n");

    child.kill().await.unwrap();
    writer.abort();
});
