use std::process::Command;

use super::write_xz;
use crate::add_test;
use crate::common::Fixture;

// Test that system `xzcmp` matches our exit codes when available.
add_test!(system_xzcmp_matches_exit_codes_when_available, async {
    const A: &str = "a.txt";
    const B: &str = "b.txt";
    const C: &str = "c.txt";

    let a = b"line 1\nline 2\n";
    let b = b"line 1\nline 2\n";
    let c = b"line 1\nDIFF\n";

    let mut fixture = Fixture::with_files(&[A, B, C], &[a, b, c]);

    let out = fixture.run_cargo("xz", &[&fixture.path(A)]).await;
    assert!(out.status.success());
    let out = fixture.run_cargo("xz", &[&fixture.path(B)]).await;
    assert!(out.status.success());
    let out = fixture.run_cargo("xz", &[&fixture.path(C)]).await;
    assert!(out.status.success());

    let a_xz = fixture.compressed_path(A);
    let b_xz = fixture.compressed_path(B);
    let c_xz = fixture.compressed_path(C);

    // Equal.
    let ours = fixture.run_cargo("xzcmp", &[&a_xz, &b_xz]).await;
    if let Some(sys) = fixture.run_upstream("xzcmp", &[&a_xz, &b_xz]).await {
        assert!(ours.status.code() == sys.status.code());
    }

    // Different.
    let ours = fixture.run_cargo("xzcmp", &[&a_xz, &c_xz]).await;
    if let Some(sys) = fixture.run_upstream("xzcmp", &[&a_xz, &c_xz]).await {
        assert!(ours.status.code() == sys.status.code());
    }
});

// Like upstream, files in formats that xz doesn't support are decompressed with their own
// tools, selected by the suffix.
add_test!(gzip_operand_is_decompressed_with_gzip, async {
    if which::which("gzip").is_err() {
        return;
    }
    let mut fixture = Fixture::with_file("b", b"a\nX\nc\n");
    let (b, b_gz, a_xz) = (
        fixture.path("b"),
        fixture.path("b.gz"),
        fixture.path("a.xz"),
    );
    write_xz(&mut fixture, &a_xz, b"a\nb\nc\n").await;
    let gzip = Command::new("gzip").arg("-c").arg(&b).output().unwrap();
    assert!(gzip.status.success());
    std::fs::write(&b_gz, gzip.stdout).unwrap();

    // Like upstream, GZIP doesn't affect the decompressor.
    let out = fixture
        .run_cargo_like_upstream_with_env("xzcmp", &[&b_gz, &a_xz], b"", &[("GZIP", "-v")])
        .await;
    assert_eq!(out.status.code(), Some(1), "{}", out.stderr);
    assert!(out.stdout.contains(" differ: "), "{}", out.stdout);
    assert!(out.stderr.is_empty(), "{}", out.stderr);

    // With a single operand, the uncompressed file is the one without the suffix.
    let out = fixture
        .run_cargo_like_upstream("xzcmp", &[&b_gz], b"")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
});
