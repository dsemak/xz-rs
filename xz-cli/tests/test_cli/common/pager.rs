//! Shared fixtures for the xzless and xzmore tests.

use super::Fixture;

/// Creates a fixture with `a.txt.xz` holding "hello\n", `junk.xz` holding data in an unknown
/// format, `truncated.xz`, the first half of the compressed numbers from 1 to 20000, and
/// `header.xz`, too short to decompress anything.
///
/// Returns the fixture and the contents of `truncated.xz` when decompressed in full.
///
/// # Panics
///
/// Panics if a file cannot be created or compressed.
pub async fn bad_files_fixture() -> (Fixture, Vec<u8>) {
    let numbers: String = (1..=20_000).map(|i| format!("{i}\n")).collect();
    let mut fixture = Fixture::with_files(
        &["a.txt", "junk.xz", "numbers"],
        &[b"hello\n", b"garbage\n", numbers.as_bytes()],
    );

    for name in ["a.txt", "numbers"] {
        let out = fixture.run_cargo("xz", &[&fixture.path(name)]).await;
        assert!(out.status.success(), "{}", out.stderr);
    }
    let compressed = std::fs::read(fixture.compressed_path("numbers")).unwrap();
    std::fs::write(
        fixture.path("truncated.xz"),
        &compressed[..compressed.len() / 2],
    )
    .unwrap();
    std::fs::write(fixture.path("header.xz"), &compressed[..16]).unwrap();

    (fixture, numbers.into_bytes())
}
