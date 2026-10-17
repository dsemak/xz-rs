use std::io::Cursor;
use std::path::{Path, PathBuf};

use xz_core::config::{DecodeMode, StreamSummary};
use xz_core::options::CompressionOptions;
use xz_core::pipeline::compress;

use super::*;
use crate::error::WarningSink;

/// Test recognition of valid compression extensions
#[test]
fn has_compression_extension_valid() {
    assert!(has_compression_extension(Path::new("file.xz")));
    assert!(has_compression_extension(Path::new("file.lzma")));
    assert!(has_compression_extension(Path::new("FILE.XZ")));
    assert!(has_compression_extension(Path::new("FILE.LZMA")));
    assert!(has_compression_extension(Path::new("archive.tar.xz")));
}

/// Test rejection of non-compression extensions
#[test]
fn has_compression_extension_invalid() {
    assert!(!has_compression_extension(Path::new("file.txt")));
    assert!(!has_compression_extension(Path::new("file.gz")));
    assert!(!has_compression_extension(Path::new("file.tar")));
    assert!(!has_compression_extension(Path::new("file")));
    assert!(!has_compression_extension(Path::new("file.xz.txt")));
}

/// Test paths without extensions
#[test]
fn has_compression_extension_no_extension() {
    assert!(!has_compression_extension(Path::new("filename")));
    assert!(!has_compression_extension(Path::new("/path/to/file")));
}

/// Test that only compressing or decompressing raw data into files needs `--suffix`.
#[test]
fn raw_format_requires_suffix_only_for_files() {
    let raw = CliConfig {
        format: DecodeMode::Raw,
        ..Default::default()
    };
    assert!(raw.raw_format_requires_suffix());
    assert!(CliConfig {
        mode: OperationMode::Decompress,
        ..raw.clone()
    }
    .raw_format_requires_suffix());

    for config in [
        CliConfig::default(),
        CliConfig {
            stdout: true,
            ..raw.clone()
        },
        CliConfig {
            suffix: Some(".raw".into()),
            ..raw.clone()
        },
        CliConfig {
            mode: OperationMode::Test,
            ..raw.clone()
        },
        CliConfig {
            mode: OperationMode::List,
            ..raw.clone()
        },
    ] {
        assert!(!config.raw_format_requires_suffix(), "{config:?}");
    }
}

/// Expected result of [`generate_output_filename`]
#[derive(Debug, Clone, Copy)]
enum OutputName {
    /// The output file has this name.
    Name(&'static str),
    /// The input is skipped because it already has this suffix.
    AlreadyHasSuffix(&'static str),
    /// The input is skipped because its suffix is unknown.
    UnknownSuffix,
}

/// Asserts that [`generate_output_filename`] produces the `expected` result.
fn assert_output_name(
    input: &str,
    mode: OperationMode,
    suffix: Option<&str>,
    format: DecodeMode,
    expected: OutputName,
) {
    let context = format!("{input} {mode:?} {suffix:?} {format:?}");
    match (
        generate_output_filename(Path::new(input), mode, suffix, format),
        expected,
    ) {
        (Ok(path), OutputName::Name(name)) => assert_eq!(path, Path::new(name), "{context}"),
        (
            Err(DiagnosticCause::Warning(Warning::AlreadyHasSuffix { suffix, .. })),
            OutputName::AlreadyHasSuffix(expected),
        ) => assert_eq!(suffix, expected, "{context}"),
        (
            Err(DiagnosticCause::Warning(Warning::InvalidExtension { .. })),
            OutputName::UnknownSuffix,
        ) => {}
        (result, expected) => panic!("{context}: expected {expected:?}, got {result:?}"),
    }
}

/// Output file names when compressing match those of upstream xz: the suffix of the format or
/// the custom suffix is appended as it is, and files that already have a suffix of the format
/// or the custom suffix are refused.
#[test]
fn generate_output_filename_compress_like_upstream() {
    use DecodeMode::{Auto, Lzma, Raw, Xz};
    use OutputName::{AlreadyHasSuffix, Name};

    for (input, suffix, format, expected) in [
        ("test.txt", None, Xz, Name("test.txt.xz")),
        ("test", None, Auto, Name("test.xz")),
        ("file.", None, Xz, Name("file..xz")),
        ("file..", None, Xz, Name("file...xz")),
        (".q", None, Xz, Name(".q.xz")),
        ("file.tar", None, Xz, Name("file.tar.xz")),
        ("file.tar", None, Lzma, Name("file.tar.lzma")),
        ("/path/to/f.txt", None, Xz, Name("/path/to/f.txt.xz")),
        ("q", Some("foo"), Xz, Name("qfoo")),
        ("q.c", Some("foo"), Xz, Name("q.cfoo")),
        ("q.c", Some(".foo"), Xz, Name("q.c.foo")),
        ("foo", Some("foo"), Xz, Name("foofoo")),
        ("q.foo", Some("foo"), Xz, AlreadyHasSuffix("foo")),
        ("q.foo", Some(".foo"), Xz, AlreadyHasSuffix(".foo")),
        // A name consisting of the suffix only has no suffix.
        (".xz", None, Xz, Name(".xz.xz")),
        ("d/.xz", None, Xz, Name("d/.xz.xz")),
        ("q.xz", None, Xz, AlreadyHasSuffix(".xz")),
        ("q.txz", None, Auto, AlreadyHasSuffix(".txz")),
        ("q.xz", Some("newxz"), Xz, AlreadyHasSuffix(".xz")),
        ("q.lzma", None, Lzma, AlreadyHasSuffix(".lzma")),
        ("q.tlz", None, Lzma, AlreadyHasSuffix(".tlz")),
        ("q.lzma", Some(".xz"), Lzma, AlreadyHasSuffix(".lzma")),
        // Only the suffixes of the selected format are refused.
        ("q.lzma", Some("newxz"), Xz, Name("q.lzmanewxz")),
        ("q.tlz", None, Xz, Name("q.tlz.xz")),
        ("q.txz", None, Lzma, Name("q.txz.lzma")),
        ("q.xz", Some(".lzma"), Lzma, Name("q.xz.lzma")),
        ("q.lz", None, Xz, Name("q.lz.xz")),
        ("q.xz", Some(".r"), Raw, Name("q.xz.r")),
        ("q.r", Some(".r"), Raw, AlreadyHasSuffix(".r")),
        // Suffixes are compared case-sensitively except on Windows.
        #[cfg(not(windows))]
        ("q.XZ", None, Xz, Name("q.XZ.xz")),
        #[cfg(windows)]
        ("q.XZ", None, Xz, AlreadyHasSuffix(".xz")),
    ] {
        assert_output_name(input, OperationMode::Compress, suffix, format, expected);
    }
}

/// Raw data cannot be compressed into a file without a custom suffix.
#[test]
fn generate_output_filename_compress_raw_requires_suffix() {
    let result = generate_output_filename(
        Path::new("test"),
        OperationMode::Compress,
        None,
        DecodeMode::Raw,
    );
    assert!(matches!(
        result,
        Err(DiagnosticCause::Error(Error::RawFormatRequiresSuffix))
    ));
}

/// Output file names when decompressing match those of upstream xz: the suffixes of all
/// formats are recognized whatever the format (except for raw data) before the custom suffix,
/// `.txz` and `.tlz` are replaced with `.tar`, and the custom suffix is removed as it is.
#[test]
fn generate_output_filename_decompress_like_upstream() {
    use DecodeMode::{Auto, Lzma, Raw, Xz};
    use OutputName::{Name, UnknownSuffix};

    for (input, suffix, format, expected) in [
        ("t.txt.xz", None, Auto, Name("t.txt")),
        ("t.lzma", None, Auto, Name("t")),
        ("/p/to/a.xz", None, Xz, Name("/p/to/a")),
        ("d.txz", None, Auto, Name("d.tar")),
        ("c.tlz", None, Lzma, Name("c.tar")),
        ("c.tlz", None, Auto, Name("c.tar")),
        ("e.lz", None, Auto, Name("e")),
        ("e.lz", None, Lzma, Name("e")),
        // The format of the file is checked when it is decompressed.
        ("c.txz", None, Lzma, Name("c.tar")),
        ("a.lzma", None, Xz, Name("a")),
        ("t.txt", None, Auto, UnknownSuffix),
        ("test", None, Auto, UnknownSuffix),
        ("t.xz.txt", None, Auto, UnknownSuffix),
        // A name consisting of the suffix only has no suffix.
        (".xz", None, Auto, UnknownSuffix),
        (".txz", None, Auto, UnknownSuffix),
        ("d/.xz", None, Auto, UnknownSuffix),
        ("foo", Some("foo"), Auto, UnknownSuffix),
        // The custom suffix is recognized in addition to the built-in ones.
        ("b.txt.xz", Some(".foo"), Auto, Name("b.txt")),
        ("b.txt.foo", Some(".foo"), Auto, Name("b.txt")),
        ("b.txt.foo", Some("foo"), Auto, Name("b.txt.")),
        ("b.txtfoo", Some("foo"), Auto, Name("b.txt")),
        ("a.xz", Some("z"), Auto, Name("a")),
        ("b.myext.gz", Some("myext"), Auto, UnknownSuffix),
        // Raw data has only the custom suffix.
        ("a.r", Some(".r"), Raw, Name("a")),
        ("a.xz", Some(".r"), Raw, UnknownSuffix),
        ("a.xz", Some("xz"), Raw, Name("a.")),
        ("a.txz", Some(".txz"), Raw, Name("a")),
        // Suffixes are compared case-sensitively except on Windows.
        #[cfg(not(windows))]
        ("U.XZ", None, Auto, UnknownSuffix),
        #[cfg(not(windows))]
        ("U.Txz", None, Auto, UnknownSuffix),
        #[cfg(windows)]
        ("U.XZ", None, Auto, Name("U")),
        #[cfg(windows)]
        ("U.Txz", None, Auto, Name("U.tar")),
    ] {
        assert_output_name(input, OperationMode::Decompress, suffix, format, expected);
        assert_output_name(input, OperationMode::Cat, suffix, format, expected);
    }
}

/// Non-UTF-8 names are handled byte by byte, like upstream.
#[cfg(unix)]
#[test]
fn generate_output_filename_non_utf8_names() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let path = |bytes: &[u8]| Path::new(OsStr::from_bytes(bytes)).to_path_buf();

    let output = generate_output_filename(
        &path(b"n\xff.txz"),
        OperationMode::Decompress,
        None,
        DecodeMode::Auto,
    )
    .unwrap();
    assert_eq!(output, path(b"n\xff.tar"));

    let output = generate_output_filename(
        &path(b"n\xff.foo"),
        OperationMode::Decompress,
        Some(".foo"),
        DecodeMode::Auto,
    )
    .unwrap();
    assert_eq!(output, path(b"n\xff"));

    let output = generate_output_filename(
        &path(b"n\xff"),
        OperationMode::Compress,
        None,
        DecodeMode::Auto,
    )
    .unwrap();
    assert_eq!(output, path(b"n\xff.xz"));

    let result = generate_output_filename(
        &path(b"n\xff.xz"),
        OperationMode::Compress,
        None,
        DecodeMode::Auto,
    );
    assert!(matches!(
        result,
        Err(DiagnosticCause::Warning(Warning::AlreadyHasSuffix { .. }))
    ));
}

/// Test and list modes have no output file.
#[test]
fn generate_output_filename_test_and_list_modes() {
    for mode in [OperationMode::Test, OperationMode::List] {
        let output =
            generate_output_filename(Path::new("test.xz"), mode, None, DecodeMode::Auto).unwrap();
        assert_eq!(output, PathBuf::new());
    }
}

/// Test [`CliConfig`] default values
#[test]
fn cli_config_defaults() {
    let config = CliConfig::default();
    assert_eq!(config.mode, OperationMode::Compress);
    assert!(!config.force);
    assert!(!config.keep);
    assert!(!config.stdout);
    assert!(!config.verbose);
    assert_eq!(config.level, None);
    assert_eq!(config.threads, None);
    assert_eq!(config.memory_limit, None);
}

/// Test [`OperationMode`] derives
#[test]
fn operation_mode_traits() {
    let mode1 = OperationMode::Compress;
    let mode2 = OperationMode::Compress;
    let mode3 = OperationMode::Decompress;

    assert_eq!(mode1, mode2);
    assert_ne!(mode1, mode3);

    // Test Copy
    let mode_copy = mode1;
    assert_eq!(mode1, mode_copy);

    // Test Debug
    let debug_str = format!("{mode1:?}");
    assert!(debug_str.contains("Compress"));
}

/// Test compression round-trip
#[test]
fn compress_decompress_roundtrip() {
    use std::io::Cursor;

    let original_data = b"The quick brown fox jumps over the lazy dog";
    let mut compressed = Vec::new();

    // Compress
    let compress_config = CliConfig {
        mode: OperationMode::Compress,
        level: Some(6),
        ..Default::default()
    };

    compress_file(
        Cursor::new(original_data),
        &mut compressed,
        &compress_config,
    )
    .expect("Compression should succeed");

    assert!(
        !compressed.is_empty(),
        "Compressed data should not be empty"
    );

    // Decompress
    let mut decompressed = Vec::new();
    let decompress_config = CliConfig {
        mode: OperationMode::Decompress,
        ..Default::default()
    };

    decompress_file(
        Cursor::new(&compressed),
        &mut decompressed,
        &decompress_config,
    )
    .expect("Decompression should succeed");

    assert_eq!(
        decompressed, original_data,
        "Decompressed data should match original"
    );
}

/// Test empty input compression
#[test]
fn compress_empty_input() {
    use std::io::Cursor;

    let empty_data: &[u8] = b"";
    let mut output_vec = Vec::new();
    let config = CliConfig::default();

    compress_file(Cursor::new(empty_data), &mut output_vec, &config)
        .expect("Compressing empty input should succeed");

    assert!(
        !output_vec.is_empty(),
        "Empty input should produce XZ header"
    );
}

/// Test compression with different levels
#[test]
fn compression_levels() {
    use std::io::Cursor;

    let data = b"Lorem ipsum dolor sit amet, consectetur adipiscing elit.";

    for level in 0..=9 {
        let mut output_vec = Vec::new();
        let config = CliConfig {
            mode: OperationMode::Compress,
            level: Some(level),
            ..Default::default()
        };

        compress_file(Cursor::new(data), &mut output_vec, &config)
            .unwrap_or_else(|_| panic!("Compression with level {level} should succeed"));

        assert!(
            !output_vec.is_empty(),
            "Level {level} should produce output"
        );
    }
}

/// Test invalid compression level
#[test]
fn invalid_compression_level() {
    use std::io::Cursor;

    let data = b"test";
    let mut output_vec = Vec::new();
    let config = CliConfig {
        mode: OperationMode::Compress,
        level: Some(300), // Invalid level
        ..Default::default()
    };

    let err = compress_file(Cursor::new(data), &mut output_vec, &config).unwrap_err();
    assert!(matches!(
        err,
        DiagnosticCause::Error(Error::InvalidCompressionLevel { level: 300 })
    ));
}

/// Test decompression with corrupted data
#[test]
fn decompress_corrupted_data() {
    use std::io::Cursor;

    let corrupted_data = b"This is not valid XZ data";
    let mut output_vec = Vec::new();
    let config = CliConfig::default();

    let err = decompress_file(Cursor::new(corrupted_data), &mut output_vec, &config).unwrap_err();
    assert!(matches!(
        err,
        DiagnosticCause::Error(Error::Decompression { .. })
    ));
}

/// Test verbose flag behavior
#[test]
fn verbose_output() {
    use std::io::Cursor;

    let data = b"test data for verbose output";
    let mut output_vec = Vec::new();
    let config = CliConfig {
        mode: OperationMode::Compress,
        verbose: true,
        ..Default::default()
    };

    // This should not panic even with verbose enabled
    compress_file(Cursor::new(data), &mut output_vec, &config)
        .expect("Compression with verbose should succeed");
}

/// Test extreme mode applies to default level (6)
#[test]
fn extreme_mode_default_level() {
    use std::io::Cursor;

    let data = b"Test data for compression";
    let mut output = Vec::new();

    let config = CliConfig {
        extreme: true,
        ..Default::default()
    };

    compress_file(Cursor::new(data), &mut output, &config).unwrap();

    assert!(!output.is_empty());

    // Verify decompression works
    let mut decompressed = Vec::new();
    decompress_file(
        Cursor::new(&output),
        &mut decompressed,
        &CliConfig::default(),
    )
    .unwrap();

    assert_eq!(&decompressed[..], data);
}

/// Test extreme mode is a modifier, not level 9
#[test]
fn extreme_mode_is_modifier_not_level9() {
    use std::io::Cursor;

    let data = b"Lorem ipsum dolor sit amet, consectetur adipiscing elit. ".repeat(50);

    // Compress with -0e (extreme level 0)
    let mut output_0e = Vec::new();
    compress_file(
        Cursor::new(&data),
        &mut output_0e,
        &CliConfig {
            level: Some(0),
            extreme: true,
            ..Default::default()
        },
    )
    .unwrap();

    // Compress with -9e (extreme level 9)
    let mut output_9e = Vec::new();
    compress_file(
        Cursor::new(&data),
        &mut output_9e,
        &CliConfig {
            level: Some(9),
            extreme: true,
            ..Default::default()
        },
    )
    .unwrap();

    // If extreme was just "level 9", both outputs would be byte-identical.
    // Extreme is a modifier of the selected level, so -0e and -9e should differ.
    assert!(output_0e != output_9e);
}

/// Test thread count conversion
#[test]
fn thread_count_edge_cases() {
    use std::io::Cursor;

    let data = b"test";
    let mut output_vec = Vec::new();

    // Test thread count 1
    let config = CliConfig {
        mode: OperationMode::Compress,
        threads: Some(1),
        ..Default::default()
    };

    compress_file(Cursor::new(data), &mut output_vec, &config)
        .expect("Single-threaded compression should work");
}

/// Test memory limit with decompression
#[test]
fn memory_limit_decompression() {
    use std::io::Cursor;

    // First compress some data
    let data = b"test data";
    let mut compressed = Vec::new();
    let compress_config = CliConfig::default();

    compress_file(Cursor::new(data), &mut compressed, &compress_config)
        .expect("Compression should succeed");

    // Then decompress with a reasonable memory limit
    let mut output_vec = Vec::new();
    let decompress_config = CliConfig {
        mode: OperationMode::Decompress,
        memory_limit: Some(64 * 1024 * 1024), // 64MB
        ..Default::default()
    };

    decompress_file(
        Cursor::new(&compressed),
        &mut output_vec,
        &decompress_config,
    )
    .expect("Decompression with memory limit should succeed");

    assert_eq!(output_vec, data);
}

/// Test that zero memory limit is handled correctly
#[test]
fn zero_memory_limit() {
    use std::io::Cursor;

    let data = b"test";
    let mut compressed = Vec::new();

    compress_file(Cursor::new(data), &mut compressed, &CliConfig::default())
        .expect("Compression should succeed");

    let mut output = Vec::new();
    let config = CliConfig {
        mode: OperationMode::Decompress,
        memory_limit: Some(0), // Zero limit - should be ignored
        ..Default::default()
    };

    decompress_file(Cursor::new(&compressed), &mut output, &config)
        .expect("Zero memory limit should not cause failure");
}

/// Test constants are defined correctly
#[test]
fn constants_have_expected_values() {
    assert_eq!(XZ_EXTENSION, "xz");
    assert_eq!(LZMA_EXTENSION, "lzma");
    assert_eq!(DEFAULT_BUFFER_SIZE, 512 * 1024);
}

fn compress_to_xz_bytes(plain: &[u8]) -> Vec<u8> {
    let opts = CompressionOptions::default();
    let mut out = Vec::new();
    match compress(plain, &mut out, &opts) {
        Ok(summary) => {
            assert!(summary.bytes_written > 0);
        }
        Err(err) => panic!("compress failed: {err:?}"),
    }
    out
}

/// Default CLI behavior (without `--single-stream`) decodes concatenated `.xz` streams fully.
#[test]
fn default_decodes_concatenated_xz_streams() {
    let plain_a = b"hello from stream A\n";
    let plain_b = b"and this is stream B\n";

    let xz_a = compress_to_xz_bytes(plain_a);
    let xz_b = compress_to_xz_bytes(plain_b);

    let mut concatenated = Vec::with_capacity(xz_a.len() + xz_b.len());
    concatenated.extend_from_slice(&xz_a);
    concatenated.extend_from_slice(&xz_b);

    let config = CliConfig {
        single_stream: false, // default, but make it explicit for test clarity
        ..Default::default()
    };

    let mut decoded = Vec::new();
    match decompress_file(Cursor::new(concatenated), &mut decoded, &config) {
        Ok(warnings) => assert!(warnings.is_empty(), "{warnings:?}"),
        Err(err) => panic!("decompress_file(default) failed: {err:?}"),
    }

    let mut expected = Vec::with_capacity(plain_a.len() + plain_b.len());
    expected.extend_from_slice(plain_a);
    expected.extend_from_slice(plain_b);
    assert_eq!(decoded, expected);
}

/// `--single-stream` stops after the first stream and ignores remaining input without error.
#[test]
fn single_stream_ignores_trailing_stream() {
    let plain_a = b"hello from stream A\n";
    let plain_b = b"and this is stream B\n";

    let xz_a = compress_to_xz_bytes(plain_a);
    let xz_b = compress_to_xz_bytes(plain_b);

    let mut concatenated = Vec::with_capacity(xz_a.len() + xz_b.len());
    concatenated.extend_from_slice(&xz_a);
    concatenated.extend_from_slice(&xz_b);

    let config = CliConfig {
        single_stream: true,
        ..Default::default()
    };

    let mut decoded = Vec::new();
    match decompress_file(Cursor::new(concatenated), &mut decoded, &config) {
        Ok(warnings) => assert!(warnings.is_empty(), "{warnings:?}"),
        Err(err) => panic!("decompress_file(--single-stream) failed: {err:?}"),
    }

    assert_eq!(decoded, plain_a);
}

/// `.xz` file of the upstream test suite whose Check ID 0x02 isn't supported by liblzma.
const UNSUPPORTED_CHECK_XZ: &[u8] =
    include_bytes!("../lzma-safe/liblzma-sys/xz/tests/files/unsupported-check.xz");

/// `.xz` file of the upstream test suite whose CRC32 doesn't match its uncompressed contents.
const BAD_CRC32_CHECK_XZ: &[u8] =
    include_bytes!("../lzma-safe/liblzma-sys/xz/tests/files/bad-1-check-crc32.xz");

/// Test that decompressing warns once per Stream whose integrity check isn't supported,
/// except with `--ignore-check`, and only about the decoded Streams, also with the
/// multi-threaded decoder. Like upstream, `--no-warn` doesn't hide the warnings: it only
/// keeps them from affecting the exit status, which `run_cli_with_listed_files` takes care
/// of.
#[test]
fn decompress_warns_once_per_unsupported_check_stream() {
    let input = [UNSUPPORTED_CHECK_XZ, UNSUPPORTED_CHECK_XZ].concat();
    let cases = [
        (CliConfig::default(), 2),
        (
            CliConfig {
                single_stream: true,
                ..Default::default()
            },
            1,
        ),
        (
            CliConfig {
                ignore_check: true,
                ..Default::default()
            },
            0,
        ),
        (
            CliConfig {
                no_warn: true,
                ..Default::default()
            },
            2,
        ),
    ];

    for (config, count) in cases {
        for threads in [1, 2] {
            let config = CliConfig {
                threads: Some(threads),
                ..config.clone()
            };
            let mut output = Vec::new();
            let warnings = decompress_file(input.as_slice(), &mut output, &config).unwrap();

            assert_eq!(
                warnings,
                vec![Warning::UnsupportedCheck; count],
                "{config:?}"
            );
            let streams = if config.single_stream { 1 } else { 2 };
            assert_eq!(output, b"Hello\nWorld!\n".repeat(streams), "{config:?}");
        }
    }
}

/// What [`decompress_reports_unsupported_check_before_later_output`] records.
#[derive(Debug, PartialEq)]
enum DecompressionEvent {
    /// Data written to the output
    Output(Vec<u8>),
    /// A warning, with the position passed with it if it is produced while the data is
    /// processed
    Warning(Warning, Option<StreamSummary>),
}

/// Records the warnings and the output of decompression in order.
#[derive(Clone, Default)]
struct DecompressionEvents(std::rc::Rc<std::cell::RefCell<Vec<DecompressionEvent>>>);

impl WarningSink for DecompressionEvents {
    fn warn(&mut self, warning: Warning) {
        self.0
            .borrow_mut()
            .push(DecompressionEvent::Warning(warning, None));
    }

    fn warn_while_processing(&mut self, warning: Warning, position: StreamSummary) {
        self.0
            .borrow_mut()
            .push(DecompressionEvent::Warning(warning, Some(position)));
    }
}

impl std::io::Write for DecompressionEvents {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut events = self.0.borrow_mut();
        match events.last_mut() {
            Some(DecompressionEvent::Output(data)) => data.extend_from_slice(buf),
            _ => events.push(DecompressionEvent::Output(buf.to_vec())),
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Test that, like upstream warns as soon as it reaches the Stream Header of a Stream whose
/// integrity check isn't supported, the warning is passed on before the data decompressed
/// after it is written, also with the multi-threaded decoder. The warning about the first
/// Stream comes before the data is processed, and the later ones are passed with the input
/// consumed up to the end of the Stream Header and the output produced before it. Like with
/// upstream, the data that the decoder has produced in the step that reaches the Stream
/// Header, here that of the first Stream, follows the warning.
#[test]
fn decompress_reports_unsupported_check_before_later_output() {
    let input = [UNSUPPORTED_CHECK_XZ, UNSUPPORTED_CHECK_XZ].concat();
    let hello = b"Hello\nWorld!\n";
    let expected = [
        DecompressionEvent::Warning(Warning::UnsupportedCheck, None),
        DecompressionEvent::Warning(
            Warning::UnsupportedCheck,
            Some(StreamSummary {
                bytes_read: (UNSUPPORTED_CHECK_XZ.len() + xz_core::XZ_STREAM_HEADER_SIZE) as u64,
                bytes_written: hello.len() as u64,
            }),
        ),
        DecompressionEvent::Output(hello.repeat(2)),
    ];

    for threads in [1, 2] {
        let config = CliConfig {
            threads: Some(threads),
            ..CliConfig::default()
        };
        let events = DecompressionEvents::default();

        operations::decompress_file_with_warnings(
            input.as_slice(),
            events.clone(),
            &config,
            &mut events.clone(),
        )
        .unwrap();

        assert_eq!(*events.0.borrow(), expected, "{threads} threads");
    }
}

/// Test that the warnings about the Streams whose integrity check isn't supported are kept
/// when decompression fails afterwards, like upstream reports them before the error.
#[test]
fn decompress_keeps_unsupported_check_warnings_on_error() {
    let input = [UNSUPPORTED_CHECK_XZ, BAD_CRC32_CHECK_XZ].concat();
    let mut warnings = Vec::new();

    let err = operations::decompress_file_with_warnings(
        input.as_slice(),
        std::io::sink(),
        &CliConfig::default(),
        &mut warnings,
    )
    .unwrap_err();

    assert!(
        matches!(&err, DiagnosticCause::Error(Error::Decompression { message })
            if message == "Compressed data is corrupt"),
        "{err:?}"
    );
    assert_eq!(warnings, [Warning::UnsupportedCheck]);
}

/// Test that warnings about the output file are reported for the output path, like upstream.
#[test]
fn diagnostic_for_output_warning_names_output_file() {
    let warning = Warning::CannotSetPermissions {
        path: PathBuf::from("dir/file.xz"),
        reason: "Operation not permitted".to_string(),
    };

    let diagnostic = Diagnostic::new(
        DiagnosticCause::from(warning),
        "xz",
        Some(Path::new("dir/file")),
    );

    assert_eq!(
        diagnostic.to_string(),
        "xz: dir/file.xz: Cannot set the file permissions: Operation not permitted"
    );
}

/// A writer that fails with an error of `kind`.
#[derive(Clone, Copy)]
struct FailingWriter {
    kind: std::io::ErrorKind,
}

impl std::io::Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(self.kind.into())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Err(self.kind.into())
    }
}

/// A reader that fails with an error of `kind`.
#[derive(Clone, Copy)]
struct FailingReader {
    kind: std::io::ErrorKind,
}

impl std::io::Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(self.kind.into())
    }
}

/// Like upstream, failing to write the output is a write error about standard output, which
/// a broken pipe is kept as too, so that it can be handled like upstream `xz` and `xzdec` do.
#[test]
fn write_errors_are_reported_about_stdout() {
    let compressed = compress_to_xz_bytes(b"data");
    let compress_config = CliConfig {
        mode: OperationMode::Compress,
        ..Default::default()
    };

    for kind in [
        std::io::ErrorKind::BrokenPipe,
        std::io::ErrorKind::PermissionDenied,
    ] {
        let writer = FailingWriter { kind };
        for err in [
            compress_file(&b"data"[..], writer, &compress_config).unwrap_err(),
            decompress_file(&compressed[..], writer, &CliConfig::default()).unwrap_err(),
        ] {
            let source_kind = match err.as_error() {
                Some(Error::WriteCodedOutput { source }) => source.kind(),
                _ => panic!("unexpected error: {err:?}"),
            };
            assert_eq!(source_kind, kind);
            let message = Diagnostic::new(err, "xz", Some(Path::new("file.xz"))).to_string();
            assert!(
                message.starts_with("xz: (stdout): Write error: ") && !message.contains("os error"),
                "unexpected message: {message}"
            );
        }
    }
}

/// Like upstream, failing to read the input is a read error about the input.
#[test]
fn read_errors_are_reported_about_input() {
    let reader = FailingReader {
        kind: std::io::ErrorKind::PermissionDenied,
    };
    let compress_config = CliConfig {
        mode: OperationMode::Compress,
        ..Default::default()
    };

    for err in [
        compress_file(reader, Vec::new(), &compress_config).unwrap_err(),
        decompress_file(reader, Vec::new(), &CliConfig::default()).unwrap_err(),
    ] {
        assert!(
            matches!(err.as_error(), Some(Error::ReadInput { .. })),
            "unexpected error: {err:?}"
        );
        let message = Diagnostic::new(err, "xz", Some(Path::new("file.xz"))).to_string();
        assert!(
            message.starts_with("xz: file.xz: Read error: ") && !message.contains("os error"),
            "unexpected message: {message}"
        );
    }

    let err = decompress_file(reader, Vec::new(), &CliConfig::default()).unwrap_err();
    let message = Diagnostic::new(err, "xz", None).to_string();
    assert!(
        message.starts_with("xz: (stdin): Read error: "),
        "unexpected message: {message}"
    );
}

/// Test that `decompress_like_xz_cdfqq` decompresses like `xz -cdfqQ`: data in an unknown
/// format is copied unchanged, the data decompressed before an error is kept, and only
/// errors, not warnings, make it fail.
#[test]
fn decompress_like_xz_cdfqq_matches_upstream() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, contents: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, contents).unwrap();
        path
    };
    let compressed = write("compressed.xz", &compress_to_xz_bytes(b"compressed data"));
    let plain = write("plain.xz", b"plain data");
    let corrupt = write("corrupt.xz", BAD_CRC32_CHECK_XZ);
    let unsupported = write("unsupported.xz", UNSUPPORTED_CHECK_XZ);
    let missing = dir.path().join("missing.xz");

    let mut cases: Vec<(&Path, bool, &[u8])> = vec![
        (&compressed, true, b"compressed data"),
        (&plain, true, b"plain data"),
        (&corrupt, false, b"Hello\nWorld!\n"),
        // `-Q` keeps the warning about the unsupported check from causing a failure.
        (&unsupported, true, b"Hello\nWorld!\n"),
        (&missing, false, b""),
    ];
    // Upstream skips a directory with a warning. Opening a directory fails on Windows.
    if cfg!(unix) {
        cases.push((dir.path(), true, b""));
    }
    for (file, success, expected) in cases {
        let mut output = Vec::new();
        assert_eq!(
            decompress_like_xz_cdfqq(file, &mut output),
            success,
            "{file:?}"
        );
        assert_eq!(output, expected, "{file:?}");
    }
}
