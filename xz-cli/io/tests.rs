use std::fs::File;
use std::io;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::config::{CliConfig, OperationMode};
use crate::error::{DiagnosticCause, Error};

#[cfg(unix)]
use super::output_mode;
use super::SparseFileWriter;
use super::{copy_attributes, open_input_file, open_output, open_output_file};

fn temp_file(name: &str) -> io::Result<(TempDir, PathBuf)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(name);
    Ok((dir, path))
}

/// Sparse writer preserves correct length for all-zero output.
#[test]
fn sparse_writer_sets_len_for_trailing_hole() {
    let (_dir, path) = temp_file("all-zero.tmp").unwrap();

    let file = File::create(&path).unwrap();

    let mut w = SparseFileWriter::new(file);

    let zeros = vec![0u8; 128 * 1024];
    w.write_all(&zeros).unwrap();
    w.flush().unwrap();

    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(meta.len(), zeros.len() as u64);

    let mut f = File::open(&path).unwrap();
    let mut head = [1u8; 16];
    f.read_exact(&mut head).unwrap();
    assert!(head.iter().all(|&b| b == 0));

    f.seek(SeekFrom::End(-16)).unwrap();
    let mut tail = [1u8; 16];
    f.read_exact(&mut tail).unwrap();
    assert!(tail.iter().all(|&b| b == 0));
}

/// Sparse writer preserves correct contents across a large zero run.
#[test]
fn sparse_writer_keeps_data_around_hole() {
    let (_dir, path) = temp_file("mixed.tmp").unwrap();

    let file = File::create(&path).unwrap();
    let mut w = SparseFileWriter::new(file);

    w.write_all(b"ABC").unwrap();
    let zeros = vec![0u8; 8192];
    w.write_all(&zeros).unwrap();
    w.write_all(b"XYZ").unwrap();
    w.flush().unwrap();

    let expected_len: u64 = 3 + 8192 + 3;
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(meta.len(), expected_len);

    let mut f = File::open(&path).unwrap();
    let mut buf = [0u8; 3];
    f.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"ABC");

    f.seek(SeekFrom::Start(3 + 123)).unwrap();
    let mut mid = [1u8; 1];
    f.read_exact(&mut mid).unwrap();
    assert_eq!(mid[0], 0);

    f.seek(SeekFrom::End(-3)).unwrap();
    let mut tail = [0u8; 3];
    f.read_exact(&mut tail).unwrap();
    assert_eq!(&tail, b"XYZ");
}

/// Small zero runs below the threshold are written literally.
#[test]
fn sparse_writer_writes_small_zero_runs_literally() {
    let (_dir, path) = temp_file("small-zero.tmp").unwrap();

    let file = File::create(&path).unwrap();
    let mut w = SparseFileWriter::with_threshold(file, 1 << 20);

    let mut data = Vec::new();
    data.extend_from_slice(b"ABC");
    data.extend(std::iter::repeat_n(0u8, 1024));
    data.extend_from_slice(b"XYZ");

    w.write_all(&data).unwrap();
    w.flush().unwrap();

    let mut read_back = Vec::new();
    File::open(&path)
        .unwrap()
        .read_to_end(&mut read_back)
        .unwrap();
    assert_eq!(read_back, data);
}

/// Zero runs spanning multiple writes still produce correct output.
#[test]
fn sparse_writer_handles_zero_runs_split_across_writes() {
    let (_dir, path) = temp_file("split.tmp").unwrap();

    let file = File::create(&path).unwrap();
    let mut w = SparseFileWriter::with_threshold(file, 64);

    w.write_all(b"ABC").unwrap();
    w.write_all(&[0u8; 32]).unwrap();
    w.write_all(&[0u8; 32]).unwrap();
    w.write_all(b"XYZ").unwrap();
    w.flush().unwrap();

    let expected_len: u64 = 3 + 64 + 3;
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(meta.len(), expected_len);

    let mut f = File::open(&path).unwrap();
    f.seek(SeekFrom::Start(3)).unwrap();
    let mut zeros = vec![1u8; 64];
    f.read_exact(&mut zeros).unwrap();
    assert!(zeros.iter().all(|&b| b == 0));
}

/// Like upstream, an empty input file name is refused in every mode, and with `--force`, before
/// it is opened.
#[test]
fn open_input_file_refuses_empty_name() {
    for mode in [
        OperationMode::Compress,
        OperationMode::Decompress,
        OperationMode::Cat,
        OperationMode::Test,
        OperationMode::List,
    ] {
        for force in [false, true] {
            let config = CliConfig {
                mode,
                force,
                ..CliConfig::default()
            };
            let Err(err) = open_input_file(Path::new(""), &config) else {
                panic!("{mode:?} {force}: empty file name was accepted");
            };
            assert!(
                matches!(err, DiagnosticCause::Error(Error::EmptyFilename)),
                "{mode:?} {force}: {err:?}"
            );
        }
    }
}

/// Test that `open_output` rejects existing file atomically without force.
#[test]
fn open_output_rejects_existing_file_atomically_without_force() {
    let (_dir, path) = temp_file("existing.tmp").unwrap();
    std::fs::write(&path, b"existing").unwrap();

    let config = CliConfig::default();
    let err = open_output(Some(&path), &config).err().unwrap();
    assert!(matches!(
        err,
        DiagnosticCause::Error(Error::OutputExists { .. })
    ));
}

/// Test that `open_output_file` rejects existing file atomically without force.
#[test]
fn open_output_file_rejects_existing_file_atomically_without_force() {
    let (_dir, path) = temp_file("existing-file.tmp").unwrap();
    std::fs::write(&path, b"existing").unwrap();

    let config = CliConfig::default();
    let err = open_output_file(&path, &config).err().unwrap();
    assert!(matches!(
        err,
        DiagnosticCause::Error(Error::OutputExists { .. })
    ));
}

/// Test that `--force` replaces a symlinked destination instead of writing through it.
#[cfg(unix)]
#[test]
fn open_output_file_force_does_not_follow_symlink() {
    let (dir, path) = temp_file("link.xz").unwrap();
    let victim = dir.path().join("victim");
    std::fs::write(&victim, b"victim data").unwrap();
    std::os::unix::fs::symlink(&victim, &path).unwrap();

    let config = CliConfig {
        force: true,
        ..CliConfig::default()
    };
    let mut file = open_output_file(&path, &config).unwrap();
    file.write_all(b"new").unwrap();
    drop(file);

    assert_eq!(std::fs::read(&victim).unwrap(), b"victim data");
    assert!(std::fs::symlink_metadata(&path).unwrap().is_file());
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
}

/// Test that `--force` replaces a hard-linked destination instead of truncating the shared inode.
#[test]
fn open_output_file_force_does_not_truncate_hard_link() {
    let (dir, path) = temp_file("hard.xz").unwrap();
    let other = dir.path().join("other");
    std::fs::write(&other, b"other data").unwrap();
    std::fs::hard_link(&other, &path).unwrap();

    let config = CliConfig {
        force: true,
        ..CliConfig::default()
    };
    let mut file = open_output_file(&path, &config).unwrap();
    file.write_all(b"new").unwrap();
    drop(file);

    assert_eq!(std::fs::read(&other).unwrap(), b"other data");
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
}

/// Test that the output file is created accessible only to the owner, regardless of umask.
#[cfg(unix)]
#[test]
fn open_output_file_creates_owner_only_file() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, path) = temp_file("private.xz").unwrap();

    let file = open_output_file(&path, &CliConfig::default()).unwrap();
    let mode = file.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o600);
}

/// Test that permissions and timestamps are copied with sub-second precision.
#[test]
fn copy_attributes_copies_permissions_and_timestamps() {
    let (dir, src_path) = temp_file("src").unwrap();
    let dest_path = dir.path().join("dest");
    let src = File::create(&src_path).unwrap();
    let accessed = std::time::UNIX_EPOCH + std::time::Duration::new(1_012_698_306, 987_654_321);
    let modified = std::time::UNIX_EPOCH + std::time::Duration::new(981_162_306, 123_456_789);
    src.set_times(
        std::fs::FileTimes::new()
            .set_accessed(accessed)
            .set_modified(modified),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        src.set_permissions(std::fs::Permissions::from_mode(0o640))
            .unwrap();
    }
    let src_metadata = src.metadata().unwrap();

    let mut dest = open_output_file(&dest_path, &CliConfig::default()).unwrap();
    dest.write_all(b"data").unwrap();
    let warnings = copy_attributes(&src_metadata, &dest, &dest_path);
    drop(dest);

    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    let dest_metadata = std::fs::metadata(&dest_path).unwrap();
    assert_eq!(
        dest_metadata.modified().unwrap(),
        src_metadata.modified().unwrap()
    );
    assert_eq!(
        dest_metadata.accessed().unwrap(),
        src_metadata.accessed().unwrap()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(dest_metadata.permissions().mode() & 0o7777, 0o640);
    }
}

/// Test that the setuid, setgid and sticky bits are not copied to the output.
#[cfg(unix)]
#[test]
fn copy_attributes_drops_special_bits() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, src_path) = temp_file("src").unwrap();
    let src = File::create(&src_path).unwrap();
    for (src_mode, expected) in [(0o4755, 0o755), (0o2750, 0o750), (0o1644, 0o644)] {
        src.set_permissions(std::fs::Permissions::from_mode(src_mode))
            .unwrap();
        let src_metadata = src.metadata().unwrap();
        let dest_path = dir.path().join(format!("dest-{src_mode:o}"));
        let dest = open_output_file(&dest_path, &CliConfig::default()).unwrap();

        let warnings = copy_attributes(&src_metadata, &dest, &dest_path);

        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        let mode = dest.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, expected, "source mode {src_mode:o}");
    }
}

/// Test that the output mode drops the special bits and, if the group could not be copied,
/// limits the group and other bits to the ones they have in common.
#[cfg(unix)]
#[test]
fn output_mode_restricts_group_and_other_without_group() {
    for (src_mode, group_copied, expected) in [
        (0o640, true, 0o640),
        (0o4754, true, 0o754),
        (0o640, false, 0o600),
        (0o4754, false, 0o744),
        (0o2775, false, 0o755),
        (0o1606, false, 0o600),
        (0o751, false, 0o711),
    ] {
        assert_eq!(
            output_mode(src_mode, group_copied),
            expected,
            "source mode {src_mode:o}, group copied: {group_copied}"
        );
    }
}
