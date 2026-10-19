use std::process::Stdio;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::add_test;
use crate::common::{BinaryType, Fixture};

// Test that xzmore shows decompressed content for .xz files after a header, like upstream.
add_test!(shows_decompressed_content, async {
    const FILE: &str = "file.txt";
    let contents = b"line one\nline two\n";

    let mut fixture = Fixture::with_file(FILE, contents);

    let out = fixture.run_cargo("xz", &["-k", &fixture.path(FILE)]).await;
    assert!(out.status.success());

    let file_xz = fixture.compressed_path(FILE);
    let out = fixture
        .run_cargo_with_env("xzmore", &[&file_xz], &[("PAGER", "cat")])
        .await;

    assert!(out.status.success());
    let mut expected = format!("------> {file_xz} <------\n").into_bytes();
    expected.extend_from_slice(contents);
    assert!(out.stdout_raw == expected);
});

// Like upstream, which runs `eval "$PAGER"`, PAGER is a shell command that may hold arguments.
#[cfg(unix)]
add_test!(pager_command_may_hold_arguments, async {
    const FILE: &str = "opts.txt";
    let contents = b"blabla\nblublu\n";

    let mut fixture = Fixture::with_file(FILE, contents);

    let out = fixture.run_cargo("xz", &["-k", &fixture.path(FILE)]).await;
    assert!(out.status.success());

    let file_xz = fixture.compressed_path(FILE);
    let out = fixture
        .run_cargo_with_env("xzmore", &[&file_xz], &[("PAGER", "cat -n")])
        .await;

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(
        out.stdout,
        format!("------> {file_xz} <------\n     1\tblabla\n     2\tblublu\n")
    );
    assert_eq!(out.stderr, "");

    let out = fixture
        .run_with_stdin_raw_env(
            BinaryType::cargo("xzmore"),
            &[],
            contents,
            &[("PAGER", "cat -n")],
        )
        .await;

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "     1\tblabla\n     2\tblublu\n");
});

// Like upstream, arguments that start with `-` are file names rather than options for the
// pager, and only a first argument of `--help` or `--version` is an option.
add_test!(dash_arguments_are_file_names, async {
    let mut fixture = Fixture::with_file("a.txt", b"hello\n");
    let out = fixture.run_cargo("xz", &[&fixture.path("a.txt")]).await;
    assert!(out.status.success(), "{}", out.stderr);
    let a_xz = fixture.compressed_path("a.txt");

    let out = fixture
        .run_cargo_with_env(
            "xzmore",
            &["-n", "--", "-", &a_xz, "--help"],
            &[("PAGER", "cat")],
        )
        .await;

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, format!("------> {a_xz} <------\nhello\n"));
    assert_eq!(
        out.stderr,
        "xzmore: -n: No such file or directory\n\
         xzmore: --: No such file or directory\n\
         xzmore: -: No such file or directory\n\
         xzmore: --help: No such file or directory\n"
    );
});

// Uncompressed stdin must reach the pager unchanged, like upstream `xz -cdf`.
add_test!(stdin_plain_passes_through_to_pager, async {
    let mut fixture = Fixture::with_file("stdin-anchor.txt", b"anchor");
    let contents = b"line one\nline two\n";

    let out = fixture
        .run_with_stdin_raw_env(
            BinaryType::cargo("xzmore"),
            &[],
            contents,
            &[("PAGER", "cat")],
        )
        .await;

    assert!(out.status.success(), "{}", out.stderr);
    assert_eq!(out.stdout_raw.as_slice(), contents);
});

// Like the `xz -cdfqQ | eval "$PAGER"` pipeline of upstream, the pager gets the data as it is
// decompressed, before the end of the input.
add_test!(input_is_shown_as_it_is_decompressed, async {
    let mut child = tokio::process::Command::from(BinaryType::cargo("xzmore").command())
        .env("PAGER", "cat")
        .env_remove("XZ_DEFAULTS")
        .env_remove("XZ_OPT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    // Enough data to pass through the buffers of `xz`, while standard input is kept open.
    let data = "y\n".repeat(512 * 1024);
    let mut stdin = child.stdin.take().unwrap();
    let writer = tokio::spawn(async move {
        // Writing fails once xzmore has been killed.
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
