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
