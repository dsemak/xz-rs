use std::fs::{File, FileTimes};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::add_test;
use crate::common::{Fixture, SAMPLE_TEXT};

/// Access time given to the inputs (with a sub-second part).
const ACCESSED: Duration = Duration::new(1_012_698_306, 987_654_321);
/// Modification time given to the inputs (with a sub-second part).
const MODIFIED: Duration = Duration::new(981_162_306, 123_456_789);

/// Sets the timestamps (and on Unix the permission bits) of `path` and returns its
/// access and modification times as stored by the filesystem.
fn set_attributes(path: &str, mode: u32) -> (SystemTime, SystemTime) {
    let file = File::options().write(true).open(path).unwrap();
    file.set_times(
        FileTimes::new()
            .set_accessed(UNIX_EPOCH + ACCESSED)
            .set_modified(UNIX_EPOCH + MODIFIED),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        file.set_permissions(std::fs::Permissions::from_mode(mode))
            .unwrap();
    }
    #[cfg(not(unix))]
    let _ = mode;

    let metadata = file.metadata().unwrap();
    (metadata.accessed().unwrap(), metadata.modified().unwrap())
}

/// Asserts that `path` has the given timestamps and on Unix the given permission bits.
fn assert_attributes(path: &str, mode: u32, times: (SystemTime, SystemTime)) {
    let metadata = std::fs::metadata(path).unwrap();
    assert_eq!(metadata.modified().unwrap(), times.1, "mtime of {path}");
    assert_eq!(metadata.accessed().unwrap(), times.0, "atime of {path}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(
            metadata.permissions().mode() & 0o7777,
            mode,
            "mode of {path}"
        );
    }
    #[cfg(not(unix))]
    let _ = mode;
}

/// Returns data with long runs of zeros so that decompression creates holes.
fn sparse_data() -> Vec<u8> {
    let mut data = Vec::new();
    for _ in 0..4 {
        data.extend_from_slice(SAMPLE_TEXT.as_bytes());
        data.resize(data.len() + 256 * 1024, 0);
    }
    data
}

// Test that compressing keeps a private input private and copies its timestamps.
add_test!(compress_preserves_mode_and_timestamps, async {
    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file("secret", data);
    let times = set_attributes(&fixture.path("secret"), 0o600);

    let output = fixture.run_cargo("xz", &[&fixture.path("secret")]).await;
    assert!(output.status.success(), "xz failed: {}", output.stderr);
    assert!(
        output.stderr.is_empty(),
        "unexpected stderr: {}",
        output.stderr
    );

    assert!(!fixture.file_exists("secret"));
    assert_attributes(&fixture.compressed_path("secret"), 0o600, times);
});

// Test that decompressing copies the mode and timestamps, with and without sparse output.
add_test!(decompress_preserves_mode_and_timestamps, async {
    let data = sparse_data();
    let mut fixture = Fixture::with_file("file", &data);
    let output = fixture.run_cargo("xz", &[&fixture.path("file")]).await;
    assert!(output.status.success(), "xz failed: {}", output.stderr);

    for args in [&["-dk"][..], &["-dk", "--no-sparse"][..]] {
        let times = set_attributes(&fixture.compressed_path("file"), 0o640);

        let mut args = args.to_vec();
        let compressed = fixture.compressed_path("file");
        args.push(&compressed);
        let output = fixture.run_cargo("xz", &args).await;
        assert!(
            output.status.success(),
            "xz {args:?} failed: {}",
            output.stderr
        );
        assert!(
            output.stderr.is_empty(),
            "unexpected stderr: {}",
            output.stderr
        );

        // Check the attributes first: reading the output may update its access time.
        assert_attributes(&fixture.path("file"), 0o640, times);
        fixture.assert_files(&["file"], &[&data]);
        fixture.remove_file("file");
    }
});

// Test that the setuid, setgid and sticky bits are not copied when such inputs are accepted.
#[cfg(unix)]
add_test!(special_mode_bits_are_not_copied, async {
    let mut fixture = Fixture::with_file("special", SAMPLE_TEXT.as_bytes());

    for (mode, expected) in [(0o4750, 0o750), (0o2755, 0o755), (0o1644, 0o644)] {
        let times = set_attributes(&fixture.path("special"), mode);

        let output = fixture
            .run_cargo("xz", &["-k", &fixture.path("special")])
            .await;
        assert!(output.status.success(), "xz -k failed: {}", output.stderr);

        assert_attributes(&fixture.compressed_path("special"), expected, times);
        fixture.remove_file("special.xz");
    }
});

// Test that the attributes of the output match those created by upstream xz.
#[cfg(unix)]
add_test!(attributes_match_upstream, async {
    use std::os::unix::fs::MetadataExt;

    let mut fixture = Fixture::with_files(
        &["ours", "upstream"],
        &[SAMPLE_TEXT.as_bytes(), SAMPLE_TEXT.as_bytes()],
    );
    set_attributes(&fixture.path("ours"), 0o604);
    set_attributes(&fixture.path("upstream"), 0o604);

    let output = fixture.run_cargo("xz", &[&fixture.path("ours")]).await;
    assert!(output.status.success(), "xz failed: {}", output.stderr);
    let Some(upstream) = fixture
        .run_upstream("xz", &[&fixture.path("upstream")])
        .await
    else {
        return;
    };
    assert!(
        upstream.status.success(),
        "upstream xz failed: {}",
        upstream.stderr
    );

    let ours = std::fs::metadata(fixture.compressed_path("ours")).unwrap();
    let upstream = std::fs::metadata(fixture.compressed_path("upstream")).unwrap();
    assert_eq!(ours.mode(), upstream.mode());
    assert_eq!(ours.uid(), upstream.uid());
    assert_eq!(ours.gid(), upstream.gid());
    assert_eq!(ours.modified().unwrap(), upstream.modified().unwrap());
    assert_eq!(ours.accessed().unwrap(), upstream.accessed().unwrap());
});
