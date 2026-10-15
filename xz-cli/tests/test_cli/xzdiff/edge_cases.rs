use crate::add_test;
use crate::common::{Fixture, Vector};

// Test that a missing input file yields exit code 2 (upstream `xzdiff` contract).
add_test!(missing_operand_yields_exit_2, async {
    const FILE: &str = "present.txt";
    let contents = b"hello\n";

    let mut fixture = Fixture::with_file(FILE, contents);

    let out = fixture.run_cargo("xz", &[&fixture.path(FILE)]).await;
    assert!(out.status.success());

    let present_xz = fixture.compressed_path(FILE);
    let missing = fixture.path("missing.xz");
    let out = fixture.run_cargo("xzdiff", &[&present_xz, &missing]).await;
    assert!(out.status.code() == Some(2));
});

// Test that a single operand with an unknown suffix yields exit code 2.
add_test!(single_operand_unknown_suffix_is_error, async {
    const FILE: &str = "I want to vacation.zzz";
    let contents = b"data\n";

    let mut fixture = Fixture::with_file(FILE, contents);

    let out = fixture.run_cargo("xzdiff", &[&fixture.path(FILE)]).await;
    assert!(out.status.code() == Some(2));
});

// Test that, like upstream, an unsupported integrity check is no reason for `xzdiff` to fail:
// the warning that decompressing reports for it doesn't affect the comparison.
add_test!(unsupported_check_does_not_fail_comparison, async {
    const UNSUPPORTED: &str = "unsupported-check.xz";
    const SUPPORTED: &str = "good-1-check-crc32.xz";
    let mut fixture =
        Fixture::with_vectors(&[Vector::bundled(UNSUPPORTED), Vector::bundled(SUPPORTED)]);

    let out = fixture
        .run_cargo(
            "xzdiff",
            &[&fixture.path(UNSUPPORTED), &fixture.path(SUPPORTED)],
        )
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert!(out.stderr.is_empty(), "{}", out.stderr);
});
