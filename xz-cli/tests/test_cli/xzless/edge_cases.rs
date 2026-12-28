use super::run_xzless;
use crate::add_test;
use crate::common::{bad_files_fixture, Fixture};

// A file that cannot be opened is reported by `xz`, the input preprocessor of `less`, and the
// remaining files are still shown.
add_test!(missing_file_is_reported_and_others_are_shown, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let missing = fixture.path("missing.xz");
    let a_xz = fixture.compressed_path("a.txt");

    let Some(out) = run_xzless(&mut fixture, &[&missing, &a_xz], b"").await else {
        return;
    };

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert!(out.stdout.ends_with("hello\n"), "{}", out.stdout);
    let message = format!("{missing}: No such file or directory\n");
    // On Windows `less` reports the file too.
    let accepted = [format!("xz: {message}"), format!("xz: {message}{message}")];
    let accepted = &accepted[..if cfg!(windows) { 2 } else { 1 }];
    assert!(accepted.contains(&out.stderr), "{}", out.stderr);
});

// Data in an unknown format is shown unchanged.
add_test!(unrecognized_data_is_passed_through, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let junk = fixture.path("junk.xz");
    let a_xz = fixture.compressed_path("a.txt");

    let Some(out) = run_xzless(&mut fixture, &[&junk, &a_xz], b"").await else {
        return;
    };

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "garbage\nhello\n");
    assert_eq!(out.stderr, "");
});

// Data decompressed before an error is shown, the error is reported by `xz`, and the
// remaining files are still shown.
add_test!(truncated_file_shows_decompressed_data, async {
    let (mut fixture, numbers) = bad_files_fixture().await;
    let truncated = fixture.path("truncated.xz");
    let a_xz = fixture.compressed_path("a.txt");

    let Some(out) = run_xzless(&mut fixture, &[&truncated, &a_xz], b"").await else {
        return;
    };

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    let shown = &out.stdout_raw[..out.stdout_raw.len().min(numbers.len() / 4)];
    assert!(numbers.starts_with(shown) && !shown.is_empty());
    assert!(out.stdout.ends_with("hello\n"), "{}", out.stdout);
    assert_eq!(
        out.stderr,
        format!("xz: {truncated}: Unexpected end of input\n")
    );
});

// A file of which `xz` cannot decompress anything is shown as it is, because `less` does so
// when its input preprocessor fails without output. The error is reported by `xz`.
add_test!(file_without_decompressed_data_is_shown_as_is, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let corrupt = fixture.path("corrupt.xz");
    // The `.xz` magic bytes followed by text, so that `less` doesn't take it for binary.
    let contents = b"\xfd7zXZ\0not really xz\n";
    std::fs::write(&corrupt, contents).unwrap();
    let a_xz = fixture.compressed_path("a.txt");

    let Some(out) = run_xzless(&mut fixture, &[&corrupt, &a_xz], b"").await else {
        return;
    };

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert!(
        out.stdout_raw == [&contents[..], b"hello\n"].concat(),
        "{}",
        out.stdout
    );
    assert_eq!(
        out.stderr,
        format!("xz: {corrupt}: Compressed data is corrupt\n")
    );
});

// A directory is skipped without a message.
#[cfg(unix)]
add_test!(directory_shows_nothing, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let dir = fixture.root_dir_path().to_str().unwrap().to_owned();
    let a_xz = fixture.compressed_path("a.txt");

    let Some(out) = run_xzless(&mut fixture, &[&dir, &a_xz], b"").await else {
        return;
    };

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "hello\n");
    assert_eq!(out.stderr, "");
});

// `-` is standard input also among other files.
add_test!(dash_with_other_files_reads_stdin, async {
    let mut fixture = Fixture::with_file("file.txt", b"foo\n");
    let file = fixture.path("file.txt");
    let compressed = fixture
        .run_with_stdin_raw(crate::common::BinaryType::cargo("xz"), &["-c"], b"stdin\n")
        .await;
    assert!(compressed.status.success());

    let Some(out) = run_xzless(&mut fixture, &["-", &file], &compressed.stdout_raw).await else {
        return;
    };

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "stdin\nfoo\n");
});

// A `less` that cannot be run is reported with `argv[0]` as given, like the shell's `$0`, for
// both `less -V` and `exec`. The exit status is 127 if `less` isn't in `PATH` and 126 if it
// is not executable.
#[cfg(unix)]
add_test!(
    less_that_cannot_be_run_is_reported_with_script_path,
    async {
        use std::os::unix::fs::PermissionsExt;

        let (mut fixture, _) = bad_files_fixture().await;
        let a_xz = fixture.compressed_path("a.txt");
        let empty = fixture.path("empty");
        std::fs::create_dir(&empty).unwrap();
        let noexec = fixture.path("noexec");
        std::fs::create_dir(&noexec).unwrap();
        let less = format!("{noexec}/less");
        std::fs::write(&less, b"").unwrap();
        std::fs::set_permissions(&less, std::fs::Permissions::from_mode(0o644)).unwrap();

        for argv0 in ["/usr/bin/xzless", "./xzless"] {
            let out = fixture
                .run_cargo_as("xzless", argv0, &[&a_xz], &[("PATH", &empty)])
                .await;
            assert_eq!(out.status.code(), Some(127), "{argv0}: {}", out.stderr);
            assert_eq!(
                out.stderr,
                format!("{argv0}: less: command not found\n{argv0}: exec: less: not found\n")
            );

            let out = fixture
                .run_cargo_as("xzless", argv0, &[&a_xz], &[("PATH", &noexec)])
                .await;
            assert_eq!(out.status.code(), Some(126), "{argv0}: {}", out.stderr);
            assert_eq!(
                out.stderr,
                format!(
                    "{argv0}: less: Permission denied\n{argv0}: exec: less: Permission denied\n"
                )
            );
        }
    }
);
