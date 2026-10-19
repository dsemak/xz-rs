//! Shared fixtures and helpers for the xzless and xzmore tests.

use std::path::{Path, PathBuf};

use super::{BinaryType, Fixture};

/// Creates a fixture with `a.txt.xz` holding "hello\n", `junk.xz` holding data in an unknown
/// format, and `truncated.xz`, the first half of the compressed numbers from 1 to 20000.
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

    (fixture, numbers.into_bytes())
}

/// Returns the value of `PATH` with `dir` searched first.
///
/// # Panics
///
/// Panics if `dir` cannot be in `PATH`.
pub fn path_with_first(dir: &Path) -> String {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&path));
    std::env::join_paths(dirs).unwrap().into_string().unwrap()
}

/// Returns the directory of our `xz`, which `xzless` runs by its name if it comes first in
/// `PATH`, so that it prefixes its messages with `xz` like the `xz` that upstream runs.
///
/// # Panics
///
/// Panics if our `xz` cannot be found.
pub fn xz_dir() -> PathBuf {
    let xz = PathBuf::from(BinaryType::cargo("xz").get_path());
    xz.parent().unwrap().to_path_buf()
}

/// Creates an executable `less` in `dir` that runs `script` with `sh`, to stand in for `less`
/// when `dir` comes first in `PATH`.
///
/// # Panics
///
/// Panics if the file cannot be created.
#[cfg(unix)]
pub fn write_fake_less(dir: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;

    let less = dir.join("less");
    std::fs::write(&less, format!("#!/bin/sh\n{script}")).unwrap();
    std::fs::set_permissions(&less, std::fs::Permissions::from_mode(0o755)).unwrap();
}
