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
use super::{copy_attributes, open_input_file, open_output, open_output_file};
use super::{SeekError, SparseFileWriter};

fn temp_file(name: &str) -> io::Result<(TempDir, PathBuf)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(name);
    Ok((dir, path))
}

/// Sparse writer extends all-zero output over its trailing hole to the full length.
#[test]
fn sparse_writer_extends_output_over_trailing_hole() {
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

/// What [`Recorder`] has received.
#[derive(Debug, PartialEq)]
enum Op {
    /// Writing data, which has this length and contains only zeros or not
    Write { len: usize, zeros: bool },
    /// Seeking forward by this offset from the current position
    Skip(i64),
}

/// A writer that records the writes and seeks it receives.
#[derive(Default)]
struct Recorder {
    ops: Vec<Op>,
}

impl Write for Recorder {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.ops.push(Op::Write {
            len: buf.len(),
            zeros: buf.iter().all(|&byte| byte == 0),
        });
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Recorder {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match pos {
            SeekFrom::Current(offset) => self.ops.push(Op::Skip(offset)),
            other => panic!("unexpected seek: {other:?}"),
        }
        Ok(0)
    }
}

/// Returns the operations that `SparseFileWriter` performs on its output for the `writes`,
/// followed by flushing it unless `incomplete`, in which case
/// [`SparseFileWriter::write_incomplete_block`] is called instead.
fn sparse_ops(writes: &[&[u8]], incomplete: bool) -> Vec<Op> {
    let mut w = SparseFileWriter::new(Recorder::default());
    for data in writes {
        w.write_all(data).unwrap();
    }
    if incomplete {
        w.write_incomplete_block().unwrap();
        std::mem::take(&mut w.get_mut().ops)
    } else {
        w.into_inner().unwrap().ops
    }
}

/// Returns `len` zeros.
fn zeros(len: usize) -> Vec<u8> {
    vec![0; len]
}

const fn data(len: usize) -> Op {
    Op::Write { len, zeros: false }
}

const fn literal_zeros(len: usize) -> Op {
    Op::Write { len, zeros: true }
}

/// Like in upstream, the output is divided into blocks of 8 KiB from its start, and only the
/// blocks that contain only zeros become holes. The zeros in a block with other data are
/// written as they are.
#[test]
fn sparse_writer_turns_blocks_of_zeros_into_holes() {
    let mut buf = b"ABC".to_vec();
    buf.resize(3 * 8192, 0);
    buf.extend_from_slice(b"XYZ");
    assert_eq!(
        sparse_ops(&[&buf], false),
        [data(8192), Op::Skip(2 * 8192), data(3)]
    );

    // A run of zeros that doesn't cover a whole block is written, even if it is long.
    let mut buf = zeros(4096);
    buf.extend_from_slice(b"A");
    buf.resize(8192 + 4096, 0);
    buf.extend_from_slice(b"B");
    assert_eq!(sparse_ops(&[&buf], false), [data(8192), data(4097)]);
}

/// Blocks are found independently of how the data is split into writes.
#[test]
fn sparse_writer_finds_blocks_across_writes() {
    let run = zeros(5000);
    assert_eq!(
        sparse_ops(&[&run, &run, &run, &run, &run, b"A"], false),
        [Op::Skip(3 * 8192), literal_zeros(25000 - 3 * 8192), data(1)]
    );

    // Zeros that end a write are kept pending until it is known whether their block is a
    // hole, but data is written right away.
    assert_eq!(
        sparse_ops(&[b"A", &zeros(8191), &zeros(8191), &[1], &zeros(10)], false),
        [
            data(1),
            literal_zeros(8191),
            literal_zeros(8191),
            data(1),
            literal_zeros(10)
        ]
    );
}

/// Like in upstream, the zeros of an incomplete last block are written, and a hole at the
/// end is created by seeking over all of it but its last byte, which is written.
#[test]
fn sparse_writer_completes_output_like_upstream() {
    assert_eq!(
        sparse_ops(&[b"A", &zeros(8191 + 8192 + 100)], false),
        [
            data(1),
            literal_zeros(8191),
            Op::Skip(8192),
            literal_zeros(100)
        ]
    );
    assert_eq!(
        sparse_ops(&[b"A", &zeros(8191 + 2 * 8192)], false),
        [
            data(1),
            literal_zeros(8191),
            Op::Skip(2 * 8192 - 1),
            literal_zeros(1)
        ]
    );
    assert_eq!(sparse_ops(&[], false), []);
}

/// When the output is left incomplete, like upstream when decoding fails, the zeros of the
/// incomplete last block are written, but a hole at the end is left out.
#[test]
fn sparse_writer_writes_incomplete_block() {
    assert_eq!(
        sparse_ops(&[b"A", &zeros(8191 + 8192 + 100)], true),
        [
            data(1),
            literal_zeros(8191),
            Op::Skip(8192),
            literal_zeros(100)
        ]
    );
    assert_eq!(
        sparse_ops(&[b"A", &zeros(8191 + 2 * 8192)], true),
        [data(1), literal_zeros(8191)]
    );
}

/// The output is written at the position of the file, like upstream writes sparse output to
/// standard output, so that it can be appended to existing data.
#[test]
fn sparse_writer_writes_at_file_position() {
    let (_dir, path) = temp_file("appended.tmp").unwrap();
    std::fs::write(&path, b"prefix").unwrap();

    let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::End(0)).unwrap();
    let mut w = SparseFileWriter::new(file);
    let mut data = zeros(3 * 8192);
    data.extend_from_slice(b"XYZ");
    data.resize(data.len() + 2 * 8192, 0);
    w.write_all(&data).unwrap();
    w.into_inner().unwrap();

    let expected = [&b"prefix"[..], &data].concat();
    assert_eq!(std::fs::read(&path).unwrap(), expected);
}

/// A writer that accepts all data but cannot seek.
struct Unseekable;

impl Write for Unseekable {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Unseekable {
    fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(io::ErrorKind::InvalidInput, "Illegal seek"))
    }
}

/// Seeking over a hole fails with a [`SeekError`], so that it can be reported like upstream
/// does, both before data that follows the hole and at the end of the output.
#[test]
fn sparse_writer_reports_failed_seek() {
    let check = |err: io::Error| {
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let seek = err.downcast::<SeekError>().unwrap();
        assert_eq!(seek.into_inner().to_string(), "Illegal seek");
    };

    let mut w = SparseFileWriter::new(Unseekable);
    w.write_all(&zeros(2 * 8192)).unwrap();
    check(w.write_all(b"A").unwrap_err());

    let mut w = SparseFileWriter::new(Unseekable);
    w.write_all(&zeros(2 * 8192)).unwrap();
    check(w.flush().unwrap_err());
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

/// Like upstream on Windows, where creating a file exclusively still opens a device, an
/// output file that is a device is refused.
#[cfg(windows)]
#[test]
fn open_output_file_refuses_device() {
    for name in ["NUL", "nul"] {
        let Err(err) = open_output_file(Path::new(name), &CliConfig::default()) else {
            panic!("{name}: device was accepted as the output file");
        };
        assert!(
            matches!(
                &err,
                DiagnosticCause::Error(Error::DestinationNotRegularFile { path })
                    if path == Path::new(name)
            ),
            "{name}: {err:?}"
        );
    }
}

/// Like upstream, a symlink as the final component of an input file name is skipped unless it
/// is followed, but `O_NOFOLLOW` failing because of a symlink loop in the directory part is
/// reported as an error.
///
/// This covers the `ELOOP` errno that most Unix systems report, which is confirmed with
/// `lstat()`; the errnos that FreeBSD, DragonFly and NetBSD report are trusted directly.
#[cfg(unix)]
#[test]
fn open_input_file_skips_only_final_symlink() {
    use crate::error::{IoErrorNoCode, Warning};

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("target"), b"data").unwrap();
    std::os::unix::fs::symlink("target", dir.path().join("link")).unwrap();
    std::os::unix::fs::symlink("loop", dir.path().join("loop")).unwrap();
    let config = CliConfig::default();

    let err = open_input_file(&dir.path().join("link"), &config).unwrap_err();
    assert!(
        matches!(err, DiagnosticCause::Warning(Warning::SymbolicLink)),
        "{err:?}"
    );

    let err = open_input_file(&dir.path().join("loop/file"), &config).unwrap_err();
    assert!(
        matches!(&err, DiagnosticCause::Error(Error::OpenInput { source })
            if source.to_string()
                == IoErrorNoCode::new(io::Error::from_raw_os_error(libc::ELOOP)).to_string()),
        "{err:?}"
    );

    let config = CliConfig {
        keep: true,
        ..CliConfig::default()
    };
    let mut data = Vec::new();
    open_input_file(&dir.path().join("link"), &config)
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    assert_eq!(data, b"data");
}

/// Like upstream on Windows, which has no `O_NOFOLLOW`, a symlinked input file is always
/// followed.
#[cfg(windows)]
#[test]
fn open_input_file_follows_symlink() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("target"), b"data").unwrap();
    // Creating a symlink needs a privilege that Windows doesn't grant to every user.
    if let Err(err) = std::os::windows::fs::symlink_file("target", dir.path().join("link")) {
        eprintln!("skipping open_input_file_follows_symlink: cannot create a symlink: {err}");
        return;
    }

    let mut data = Vec::new();
    open_input_file(&dir.path().join("link"), &CliConfig::default())
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    assert_eq!(data, b"data");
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
