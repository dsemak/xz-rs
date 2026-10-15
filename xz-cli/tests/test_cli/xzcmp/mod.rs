mod basic;
mod cli_options;
mod edge_cases;
mod interop;

use crate::common::{BinaryType, Fixture};

/// Writes `data` compressed with our `xz` to `path`.
async fn write_xz(fixture: &mut Fixture, path: &str, data: &[u8]) {
    let out = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-c"], data)
        .await;
    assert!(out.status.success(), "{}", out.stderr);
    std::fs::write(path, &out.stdout_raw).unwrap();
}
