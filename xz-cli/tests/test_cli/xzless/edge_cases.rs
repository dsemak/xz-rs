use crate::add_test;
use crate::common::{bad_files_fixture, Fixture};

// A file that cannot be opened is reported like `xz` does and, like `less` does when its
// input preprocessor fails without output, given to the pager as it is, which reports it
// too. The remaining files are still shown.
add_test!(missing_file_is_reported_and_others_are_shown, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let missing = fixture.path("missing.xz");
    let a_xz = fixture.compressed_path("a.txt");

    let out = fixture
        .run_cargo_with_env("xzless", &[&missing, &a_xz], &[("PAGER", "cat")])
        .await;

    assert_eq!(out.stdout, "hello\n");
    assert!(
        out.stderr
            .starts_with(&format!("xz: {missing}: No such file or directory\n")),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr.contains(&format!("cat: {missing}:")),
        "{}",
        out.stderr
    );
});

// Like `xz -cdfqQ` that upstream uses as the input preprocessor of `less`, data in an unknown
// format is shown unchanged.
add_test!(unrecognized_data_is_passed_through, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let junk = fixture.path("junk.xz");
    let a_xz = fixture.compressed_path("a.txt");

    let out = fixture
        .run_cargo_with_env("xzless", &[&junk, &a_xz], &[("PAGER", "cat")])
        .await;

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

    let out = fixture
        .run_cargo_with_env("xzless", &[&truncated, &a_xz], &[("PAGER", "cat")])
        .await;

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    let shown = out
        .stdout_raw
        .strip_suffix(b"hello\n")
        .expect("the second file is shown");
    assert!(!shown.is_empty() && shown.len() < numbers.len());
    assert!(numbers.starts_with(shown));
    assert_eq!(
        out.stderr,
        format!("xz: {truncated}: Unexpected end of input\n")
    );
});

// Like `less` does when its input preprocessor fails without output, a file of which nothing
// can be decompressed is shown as it is.
add_test!(file_without_decompressed_data_is_shown_as_is, async {
    let (mut fixture, _) = bad_files_fixture().await;
    let header = fixture.path("header.xz");

    let out = fixture
        .run_cargo_with_env("xzless", &[&header], &[("PAGER", "cat")])
        .await;

    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert!(out.stdout_raw == std::fs::read(&header).unwrap());
    assert_eq!(
        out.stderr,
        format!("xz: {header}: Unexpected end of input\n")
    );
});

// Test that `-` cannot be combined with other files.
add_test!(dash_with_other_files_is_error, async {
    let mut fixture = Fixture::with_file("file.txt", b"foo\n");
    let file = fixture.path("file.txt");

    let out = fixture
        .run_cargo_with_env("xzless", &["-", &file], &[("PAGER", "cat")])
        .await;
    assert!(out.status.code() == Some(2));
});
