mod basic;
mod cli_options;
mod edge_cases;
mod interop;

use crate::common::Fixture;

/// Name of the uncompressed sample file created by [`sample_fixture`].
const SAMPLE: &str = "sample.txt";

/// Contents of the sample file created by [`sample_fixture`].
const SAMPLE_CONTENTS: &[u8] = b"one\ntwo\nthree\nTwo\n";

/// Creates a fixture holding [`SAMPLE`] and its `.xz` compressed copy.
///
/// Returns the fixture and the paths of the uncompressed and the compressed file.
async fn sample_fixture() -> (Fixture, String, String) {
    let mut fixture = Fixture::with_file(SAMPLE, SAMPLE_CONTENTS);
    let plain = fixture.path(SAMPLE);
    let out = fixture.run_cargo("xz", &["-k", &plain]).await;
    assert!(out.status.success(), "{}", out.stderr);
    let compressed = fixture.compressed_path(SAMPLE);
    (fixture, plain, compressed)
}
