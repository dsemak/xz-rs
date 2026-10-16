mod basic;
mod cli_options;
mod edge_cases;
mod interop;

use crate::common::{BinaryType, Fixture};

/// Writes `data` compressed with our `xz` to `path`.
///
/// Compresses with one thread, as `xz` does by default on hosts with one or two CPUs, so
/// that on every host `xz` writes compressed output while it is still reading `data`.
async fn write_xz(fixture: &mut Fixture, path: &str, data: &[u8]) {
    let out = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-T1", "-c"], data)
        .await;
    assert!(out.status.success(), "{}", out.stderr);
    std::fs::write(path, &out.stdout_raw).unwrap();
}
