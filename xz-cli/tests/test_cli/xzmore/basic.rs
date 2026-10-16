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

// Test that xzmore forwards pager options to the selected pager.
add_test!(forwards_pager_options, async {
    const FILE: &str = "opts.txt";
    let contents = b"blabla\nblublu\n";

    let mut fixture = Fixture::with_file(FILE, contents);

    let out = fixture.run_cargo("xz", &["-k", &fixture.path(FILE)]).await;
    assert!(out.status.success());

    let file_xz = fixture.compressed_path(FILE);
    let out = fixture
        .run_cargo_with_env("xzmore", &["-n", &file_xz], &[("PAGER", "cat")])
        .await;

    assert!(out.status.success());
    assert!(out.stdout.contains("1\tblabla"));
    assert!(out.stdout.contains("2\tblublu"));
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
