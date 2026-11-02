use super::run_xzless;
use crate::add_test;
use crate::common::{bad_files_fixture, Fixture};

// Like upstream, a file that cannot be opened is reported by `xz`, which `less` runs as its
// input preprocessor, and by `less`. The remaining files are still shown.
add_test!(missing_file_is_reported_and_others_are_shown, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let missing = fixture.path("missing.xz");
    let a_xz = fixture.compressed_path("a.txt");

    let Some(out) = run_xzless(&mut fixture, &[&missing, &a_xz], b"").await else {
        return;
    };

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert!(out.stdout.ends_with("hello\n"), "{}", out.stdout);
    assert_eq!(
        out.stderr,
        format!("xz: {missing}: No such file or directory\n")
    );
});

// Like `xz -cdfqQ` that upstream uses as the input preprocessor of `less`, data in an unknown
// format is shown unchanged.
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

// Like upstream, the data decompressed before an error is shown, the error is reported like
// `xz` does, and the remaining files are still shown.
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

// Like upstream, where `less` shows a file as it is if its input preprocessor fails without
// output, a file that `xz` cannot decompress anything of is shown as it is, and the error is
// reported like `xz` does.
add_test!(file_without_decompressed_data_is_shown_as_is, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let corrupt = fixture.path("corrupt.xz");
    // The magic bytes of the .xz format followed by text, so that `less` doesn't take it for
    // a binary file.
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

// Like upstream, where `xz` skips a directory without a message, nothing is shown for it.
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

// Like upstream, `-` is standard input also among other files.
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

// Like the shell running the upstream script, `less` that cannot be run is reported with
// `argv[0]` as it is given, like `$0`, both when its version is read with `less -V` and when
// it is run with `exec`, which exits with 127 if `less` isn't found in `PATH` and with 126 if
// it cannot be executed.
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
