use crate::add_test;
use crate::common::{bad_files_fixture, Fixture};

// Like upstream, a file that cannot be opened is reported with its name and skipped, and the
// remaining files are still shown.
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

// Like `xz -cdfqQ` that upstream runs, data in an unknown format is shown unchanged, and each
// file is shown after a header with its name.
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

// Like upstream, the data decompressed before an error is shown, the error is reported like
// `xz` does, and the remaining files are still shown.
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

// Test that `-` cannot be combined with other files.
add_test!(dash_with_other_files_is_error, async {
    let mut fixture = Fixture::with_file("file.txt", b"foo\n");
    let file = fixture.path("file.txt");

    let out = fixture
        .run_cargo_with_env("xzmore", &["-", &file], &[("PAGER", "cat")])
        .await;
    assert!(out.status.code() == Some(2));
});
