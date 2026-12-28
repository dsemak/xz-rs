use crate::add_test;
use crate::common::{bad_files_fixture, Fixture};

// A file that cannot be opened is reported with its name and skipped, and the remaining files
// are still shown.
add_test!(missing_file_is_skipped, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let missing = fixture.path("missing.xz");
    let a_xz = fixture.compressed_path("a.txt");

    let out = fixture
        .run_cargo_with_env("xzmore", &[&missing, &a_xz], &[("PAGER", "cat")])
        .await;

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, format!("------> {a_xz} <------\nhello\n"));
    assert_eq!(
        out.stderr,
        format!("xzmore: {missing}: No such file or directory\n")
    );
});

// Data in an unknown format is shown unchanged, and each file follows a header with its name.
add_test!(unrecognized_data_is_passed_through, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let junk = fixture.path("junk.xz");
    let a_xz = fixture.compressed_path("a.txt");

    let out = fixture
        .run_cargo_like_upstream_with_env("xzmore", &[&junk, &a_xz], b"", &[("PAGER", "cat")])
        .await;

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(
        out.stdout,
        format!("------> {junk} <------\ngarbage\n------> {a_xz} <------\nhello\n")
    );
    assert_eq!(out.stderr, "");
});

// Data decompressed before an error is shown, the error is reported by `xz`, and the
// remaining files are still shown.
add_test!(truncated_file_shows_decompressed_data, async {
    let (mut fixture, numbers) = bad_files_fixture().await;
    let truncated = fixture.path("truncated.xz");
    let a_xz = fixture.compressed_path("a.txt");

    let out = fixture
        .run_cargo_like_upstream_with_env("xzmore", &[&truncated, &a_xz], b"", &[("PAGER", "cat")])
        .await;

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    let header = format!("------> {truncated} <------\n");
    let trailer = format!("------> {a_xz} <------\nhello\n");
    let shown = out
        .stdout_raw
        .strip_prefix(header.as_bytes())
        .and_then(|rest| rest.strip_suffix(trailer.as_bytes()))
        .expect("headers and the second file are shown");
    assert!(!shown.is_empty() && shown.len() < numbers.len());
    assert!(numbers.starts_with(shown));
    assert_eq!(
        out.stderr,
        format!("xz: {truncated}: Unexpected end of input\n")
    );
});

// A failing pager command is not fatal and doesn't change the exit status: its error is shown
// and the remaining files are still shown.
#[cfg(unix)]
add_test!(failing_pager_does_not_stop_xzmore, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let a_xz = fixture.compressed_path("a.txt");

    let out = fixture
        .run_cargo_with_env(
            "xzmore",
            &[&a_xz, &a_xz],
            &[("PAGER", "echo failed >&2; exit 3")],
        )
        .await;

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    let header = format!("------> {a_xz} <------\n");
    assert_eq!(out.stdout, header.repeat(2));
    assert_eq!(out.stderr, "failed\nfailed\n");
});

// A pager that doesn't exist is reported by the shell, and the remaining files are still
// shown.
#[cfg(unix)]
add_test!(missing_pager_does_not_stop_xzmore, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let a_xz = fixture.compressed_path("a.txt");

    let out = fixture
        .run_cargo_with_env(
            "xzmore",
            &[&a_xz, &a_xz],
            &[("PAGER", "xzmore-missing-pager")],
        )
        .await;

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    let header = format!("------> {a_xz} <------\n");
    assert_eq!(out.stdout, header.repeat(2));
    assert_eq!(out.stderr.matches("xzmore-missing-pager").count(), 2);
});

// Without files, standard input is shown and the exit status is that of the pager.
#[cfg(unix)]
add_test!(stdin_exit_status_is_that_of_pager, async {
    let mut fixture = Fixture::with_files(&[], &[]);

    let out = fixture
        .run_with_stdin_raw_env(
            crate::common::BinaryType::cargo("xzmore"),
            &[],
            b"data\n",
            &[("PAGER", "cat >/dev/null; exit 3")],
        )
        .await;

    assert_eq!(out.status.code(), Some(3), "{}", out.stderr);
    assert_eq!(out.stderr, "");
});

// A file that cannot be opened and a missing pager are reported with `argv[0]` as given, like
// the shell's `$0`.
#[cfg(unix)]
add_test!(errors_are_reported_with_script_path, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let missing = fixture.path("missing.xz");
    let a_xz = fixture.compressed_path("a.txt");

    let out = fixture
        .run_cargo_as(
            "xzmore",
            "/usr/bin/xzmore",
            &[&missing, &a_xz],
            &[("PAGER", "xz-rs-no-such-pager")],
        )
        .await;

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, format!("------> {a_xz} <------\n"));
    let (first, second) = out.stderr.split_once('\n').unwrap();
    assert_eq!(
        first,
        format!("/usr/bin/xzmore: {missing}: No such file or directory")
    );
    assert!(
        second.starts_with("/usr/bin/xzmore: ") && second.contains("xz-rs-no-such-pager"),
        "{}",
        out.stderr
    );
});
