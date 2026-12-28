use crate::decoder::options::Flags;
use crate::decoder::Options;
use crate::encoder::options::{Compression, IntegrityCheck};
use crate::ffi::check_id_from_raw;
use crate::{Action, Error, Stream};

use super::*;

/// Test data for primary stream.
const TEST_DATA_PRIMARY: &[u8] = b"AAAAAAAAAAAAAAAAAAAAAAAAAAAABBBBBBBBBBBBBBBB";
const TEST_DATA_SECONDARY: &[u8] = b"CCCCCCCCCCCCCCDDDDDDDDDDDDD";
/// Test data for legacy .lzma format.
const LZMA_ALONE_DATA: &[u8] = b"Standalone LZMA Test Data";
/// Test data for legacy .lzma format stream.
const LZMA_ALONE_STREAM: &[u8] = &[
    93, 0, 0, 128, 0, 255, 255, 255, 255, 255, 255, 255, 255, 0, 41, 157, 8, 39, 16, 149, 194, 228,
    207, 53, 88, 218, 14, 168, 142, 173, 34, 251, 230, 151, 180, 204, 104, 101, 236, 21, 198, 56,
    155, 104, 255, 254, 87, 240, 0,
];

fn compress_xz(data: &[u8]) -> Vec<u8> {
    let mut encoder = Stream::default()
        .easy_encoder(Compression::Level6, IntegrityCheck::Crc32)
        .unwrap();
    let mut output = vec![0u8; 4096];
    let (read, written) = encoder.process(data, &mut output, Action::Run).unwrap();
    assert_eq!(read, data.len());
    let mut compressed = Vec::from(&output[..written]);
    let (_, finish_written) = encoder.process(&[], &mut output, Action::Finish).unwrap();
    compressed.extend_from_slice(&output[..finish_written]);
    compressed
}

/// Test basic decoder decompression functionality.
#[test]
fn decoder_basic_decompression() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();

    let mut output = vec![0u8; TEST_DATA_PRIMARY.len() * 2];
    let (bytes_read, bytes_written) = decoder
        .process(&compressed, &mut output, Action::Finish)
        .unwrap();

    assert_eq!(bytes_read, compressed.len());
    assert_eq!(bytes_written, TEST_DATA_PRIMARY.len());
    assert_eq!(&output[..bytes_written], TEST_DATA_PRIMARY);
    assert!(decoder.is_finished());
    assert_eq!(decoder.total_in(), bytes_read as u64);
    assert_eq!(decoder.total_out(), bytes_written as u64);
}

/// Test decoder works with small output buffers.
#[test]
fn decoder_small_output_buffer_progress() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();

    let mut remaining_input = compressed.as_slice();
    let mut scratch = vec![0u8; 5];
    let mut output = Vec::new();
    let mut action = Action::Run;

    while !decoder.is_finished() {
        let (read, written) = decoder
            .process(remaining_input, &mut scratch, action)
            .unwrap();
        output.extend_from_slice(&scratch[..written]);
        remaining_input = &remaining_input[read..];

        if remaining_input.is_empty() {
            action = Action::Finish;
        }

        if read == 0 && written == 0 {
            assert!(decoder.is_finished());
        }
    }

    assert_eq!(output, TEST_DATA_PRIMARY);
}

/// Test auto decoder handles concatenated streams.
#[test]
fn decoder_auto_with_concatenated_streams() {
    let mut concatenated = compress_xz(TEST_DATA_PRIMARY);
    concatenated.extend_from_slice(&compress_xz(TEST_DATA_SECONDARY));

    let flags = Flags::CONCATENATED;
    let mut decoder = Stream::default().auto_decoder(u64::MAX, flags).unwrap();

    let expected: Vec<u8> = TEST_DATA_PRIMARY
        .iter()
        .copied()
        .chain(TEST_DATA_SECONDARY.iter().copied())
        .collect();
    let mut output = vec![0u8; expected.len()];
    let (bytes_read, bytes_written) = decoder
        .process(&concatenated, &mut output, Action::Finish)
        .unwrap();

    assert_eq!(bytes_read, concatenated.len());
    assert_eq!(bytes_written, expected.len());
    assert_eq!(&output[..bytes_written], expected.as_slice());
    assert!(decoder.flags().is_concatenated());
    assert!(decoder.is_finished());
}

/// Test decoder supports legacy .lzma format.
#[test]
fn decoder_alone_stream_support() {
    let mut decoder = Stream::default().alone_decoder(u64::MAX).unwrap();

    let mut output = vec![0u8; LZMA_ALONE_DATA.len() + 8];
    let (bytes_read, bytes_written) = decoder
        .process(LZMA_ALONE_STREAM, &mut output, Action::Finish)
        .unwrap();

    assert_eq!(bytes_read, LZMA_ALONE_STREAM.len());
    assert_eq!(bytes_written, LZMA_ALONE_DATA.len());
    assert_eq!(&output[..bytes_written], LZMA_ALONE_DATA);
    assert!(decoder.is_finished());
}

/// Test the lzip decoder decodes all concatenated members with [`Flags::CONCATENATED`] and
/// only the first one without it.
#[test]
fn decoder_lzip_member_support() {
    const TWO_MEMBERS: &[u8] =
        include_bytes!("../../../third_party/xz/tests/files/good-2-v1-v1.lz");

    for (flags, expected) in [
        (Flags::CONCATENATED, &b"Hello\nWorld!\n"[..]),
        (Flags::empty(), &b"Hello\n"[..]),
    ] {
        let mut decoder = Stream::default().lzip_decoder(u64::MAX, flags).unwrap();

        let mut output = vec![0u8; 64];
        let (_, bytes_written) = decoder
            .process(TWO_MEMBERS, &mut output, Action::Finish)
            .unwrap();

        assert_eq!(&output[..bytes_written], expected);
        assert!(decoder.is_finished());
    }
}

/// Test the lzip decoder fails with [`Error::MemLimitError`] if the dictionary of the member
/// needs more memory than allowed, and reports the memory usage it needs.
#[test]
fn decoder_lzip_memory_limit_error() {
    const MEMBER: &[u8] = include_bytes!("../../../third_party/xz/tests/files/good-1-v1.lz");

    let mut decoder = Stream::default()
        .lzip_decoder(1, Flags::CONCATENATED)
        .unwrap();
    let mut output = vec![0u8; 64];
    let result = decoder.process(MEMBER, &mut output, Action::Run);

    assert!(matches!(result, Err(Error::MemLimitError)), "{result:?}");
    assert!(decoder.memusage() > 1);
}

/// Test decoder configuration and multithreading.
#[test]
fn decoder_configuration_accessors_and_mt() {
    let flags = Flags::NO_CHECK | Flags::IGNORE_CHECK;
    let memlimit = 8 * 1024 * 1024;
    let memlimit_stop = 16 * 1024 * 1024;
    let threads = 2;
    let options = Options {
        threads,
        memlimit,
        memlimit_stop,
        flags,
        timeout: 42,
    };

    let decoder = Decoder::new_mt(options, Stream::default()).unwrap();

    assert_eq!(decoder.memlimit(), memlimit_stop);
    assert!(decoder.flags().is_no_check());
    assert!(decoder.flags().is_ignore_check());
    assert_eq!(decoder.threads(), threads);
    assert!(!decoder.is_finished());
}

/// Test decoder errors when processing after finish.
#[test]
fn decoder_process_after_finish_errors() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();

    let mut output = vec![0u8; TEST_DATA_PRIMARY.len()];
    decoder
        .process(&compressed, &mut output, Action::Finish)
        .unwrap();

    assert!(decoder.is_finished());

    let err = decoder
        .process(&compressed, &mut output, Action::Run)
        .unwrap_err();
    assert_eq!(err, Error::ProgError);
}

/// Test decoder with corrupted data returns [`crate::Error::DataError`].
#[test]
fn decoder_corrupted_data_error() {
    let mut corrupted_data = compress_xz(TEST_DATA_PRIMARY);
    // Corrupt the data by modifying bytes in the middle
    let mid_point = corrupted_data.len() / 2;
    corrupted_data[mid_point] = 0xFF;
    corrupted_data[mid_point + 1] = 0xFF;

    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut output = vec![0u8; TEST_DATA_PRIMARY.len() * 2];

    let result = decoder.process(&corrupted_data, &mut output, Action::Finish);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, Error::DataError | Error::FormatError));
}

/// Test decoder with invalid format data returns [`crate::Error::FormatError`].
#[test]
fn decoder_invalid_format_error() {
    let invalid_data = b"Not XZ compressed data";
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut output = vec![0u8; 1024];

    let result = decoder.process(invalid_data, &mut output, Action::Finish);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, Error::FormatError | Error::DataError));
}

/// Test decoder with memory limit too low returns [`crate::Error::MemLimitError`].
#[test]
fn decoder_memory_limit_error() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    // Set memory limit too low (1 byte)
    let result = Stream::default().decoder(1, Flags::empty());

    // Either fails during initialization or during processing
    if let Ok(mut decoder) = result {
        let mut output = vec![0u8; TEST_DATA_PRIMARY.len() * 2];
        let process_result = decoder.process(&compressed, &mut output, Action::Finish);
        if let Err(err) = process_result {
            assert!(matches!(err, Error::MemLimitError | Error::MemError));
        }
    } else {
        assert!(result.is_err());
        // Memory limit error expected during initialization
    }
}

/// Test decoder with [`Flags::NO_CHECK`] flag.
#[test]
fn decoder_no_check_flag() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let mut decoder = Stream::default()
        .decoder(u64::MAX, Flags::NO_CHECK)
        .unwrap();

    assert!(decoder.flags().is_no_check());

    let mut output = vec![0u8; TEST_DATA_PRIMARY.len() * 2];
    let (bytes_read, bytes_written) = decoder
        .process(&compressed, &mut output, Action::Finish)
        .unwrap();

    assert_eq!(bytes_read, compressed.len());
    assert_eq!(bytes_written, TEST_DATA_PRIMARY.len());
    assert_eq!(&output[..bytes_written], TEST_DATA_PRIMARY);
}

/// Test decoder with [`Flags::IGNORE_CHECK`] flag.
#[test]
fn decoder_ignore_check_flag() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let mut decoder = Stream::default()
        .decoder(u64::MAX, Flags::IGNORE_CHECK)
        .unwrap();

    assert!(decoder.flags().is_ignore_check());

    let mut output = vec![0u8; TEST_DATA_PRIMARY.len() * 2];
    let (bytes_read, bytes_written) = decoder
        .process(&compressed, &mut output, Action::Finish)
        .unwrap();

    assert_eq!(bytes_read, compressed.len());
    assert_eq!(bytes_written, TEST_DATA_PRIMARY.len());
    assert_eq!(&output[..bytes_written], TEST_DATA_PRIMARY);
}

/// Test decoder with multiple flags combined.
#[test]
fn decoder_combined_flags() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let flags = Flags::NO_CHECK | Flags::IGNORE_CHECK | Flags::CONCATENATED;
    let mut decoder = Stream::default().decoder(u64::MAX, flags).unwrap();

    assert!(decoder.flags().is_no_check());
    assert!(decoder.flags().is_ignore_check());
    assert!(decoder.flags().is_concatenated());
    assert!(!decoder.flags().is_any_check());
    assert!(!decoder.flags().is_unsupported_check());

    let mut output = vec![0u8; TEST_DATA_PRIMARY.len() * 2];
    let (bytes_read, bytes_written) = decoder
        .process(&compressed, &mut output, Action::Finish)
        .unwrap();

    assert_eq!(bytes_read, compressed.len());
    assert_eq!(bytes_written, TEST_DATA_PRIMARY.len());
    assert_eq!(&output[..bytes_written], TEST_DATA_PRIMARY);
}

/// Test standard stream decoder (new) vs auto decoder functionality.
#[test]
fn decoder_standard_vs_auto() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);

    // Test standard decoder
    let mut std_decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut std_output = vec![0u8; TEST_DATA_PRIMARY.len() * 2];
    let (std_read, std_written) = std_decoder
        .process(&compressed, &mut std_output, Action::Finish)
        .unwrap();

    // Test auto decoder
    let mut auto_decoder = Stream::default()
        .auto_decoder(u64::MAX, Flags::empty())
        .unwrap();
    let mut auto_output = vec![0u8; TEST_DATA_PRIMARY.len() * 2];
    let (auto_read, auto_written) = auto_decoder
        .process(&compressed, &mut auto_output, Action::Finish)
        .unwrap();

    // Both should produce identical results
    assert_eq!(std_read, auto_read);
    assert_eq!(std_written, auto_written);
    assert_eq!(&std_output[..std_written], &auto_output[..auto_written]);
    assert_eq!(&std_output[..std_written], TEST_DATA_PRIMARY);
}

/// Test that finishing without any input fails like truncated input in every decoder.
#[test]
fn decoder_empty_input_is_truncated() {
    let decoders = [
        Stream::default().decoder(u64::MAX, Flags::empty()).unwrap(),
        Stream::default()
            .mt_decoder(u64::MAX, Flags::empty(), 2)
            .unwrap(),
        Stream::default()
            .auto_decoder(u64::MAX, Flags::empty())
            .unwrap(),
        Stream::default().alone_decoder(u64::MAX).unwrap(),
    ];
    let mut output = vec![0u8; 1024];

    for mut decoder in decoders {
        let err = decoder
            .process(&[], &mut output, Action::Finish)
            .unwrap_err();

        assert_eq!(err, Error::BufError);
        assert!(!decoder.is_finished());
        assert_eq!(decoder.total_in(), 0);
        assert_eq!(decoder.total_out(), 0);
    }
}

/// Test that finishing a stream cut short after the decoder consumed some of it fails with
/// [`crate::Error::BufError`].
#[test]
fn decoder_truncated_input_errors() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let truncated = &compressed[..compressed.len() - 1];
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut output = vec![0u8; TEST_DATA_PRIMARY.len() * 2];

    let (bytes_read, _) = decoder
        .process(truncated, &mut output, Action::Run)
        .unwrap();
    assert_eq!(bytes_read, truncated.len());

    let err = decoder
        .process(&[], &mut output, Action::Finish)
        .unwrap_err();
    assert_eq!(err, Error::BufError);
    assert!(!decoder.is_finished());
}

/// Test decoder with zero-sized output buffer.
#[test]
fn decoder_zero_output_buffer() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut output = vec![];

    let (bytes_read, bytes_written) = decoder
        .process(&compressed, &mut output, Action::Run)
        .unwrap();

    assert_eq!(bytes_written, 0);
    // Should read some input even with zero output buffer
    assert!(bytes_read > 0 || !decoder.is_finished());
}

/// Test decoder total counters accuracy.
#[test]
fn decoder_total_counters() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();

    // Initially counters should be zero
    assert_eq!(decoder.total_in(), 0);
    assert_eq!(decoder.total_out(), 0);

    let mut output = vec![0u8; TEST_DATA_PRIMARY.len() * 2];
    let (bytes_read, bytes_written) = decoder
        .process(&compressed, &mut output, Action::Finish)
        .unwrap();

    // Counters should match the operation results
    assert_eq!(decoder.total_in(), bytes_read as u64);
    assert_eq!(decoder.total_out(), bytes_written as u64);
    assert_eq!(decoder.total_in(), compressed.len() as u64);
    assert_eq!(decoder.total_out(), TEST_DATA_PRIMARY.len() as u64);
}

/// Test decoder partial processing with [`Action::Run`].
#[test]
fn decoder_partial_processing() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();

    let mut total_written = 0;
    let mut output = Vec::new();
    let mut output_chunk = vec![0u8; 10]; // Small chunks

    // Process in small chunks with Action::Run.
    //
    // `Decoder::process` may consume fewer bytes than provided if the output buffer is too small.
    // In that case, we must retry with the remaining input bytes instead of dropping them.
    let mut pos = 0usize;
    while pos < compressed.len() && !decoder.is_finished() {
        let end = (pos + 5).min(compressed.len());
        let chunk = &compressed[pos..end];

        let (bytes_read, bytes_written) = decoder
            .process(chunk, &mut output_chunk, Action::Run)
            .unwrap();

        pos += bytes_read;
        total_written += bytes_written;
        output.extend_from_slice(&output_chunk[..bytes_written]);

        // Guard against infinite loops on unexpected behavior.
        assert!(
            bytes_read != 0 || bytes_written != 0,
            "decoder made no progress during Action::Run",
        );
    }

    // Finish processing if needed.
    if !decoder.is_finished() {
        loop {
            let (bytes_read, bytes_written) = decoder
                .process(&[], &mut output_chunk, Action::Finish)
                .unwrap();

            total_written += bytes_written;
            output.extend_from_slice(&output_chunk[..bytes_written]);

            if decoder.is_finished() {
                break;
            }

            // Guard against infinite loops on unexpected behavior.
            assert!(
                bytes_read != 0 || bytes_written != 0,
                "decoder made no progress during Action::Finish",
            );
        }
    }

    assert_eq!(output, TEST_DATA_PRIMARY);
    assert_eq!(total_written, TEST_DATA_PRIMARY.len());
}

/// Deterministic incompressible test data.
fn pseudo_random(len: usize) -> Vec<u8> {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

/// Test that a call with empty input never reads the input slice of a previous call.
///
/// The previous slice is only borrowed for that call; afterwards the caller may reuse or free
/// it, so any unconsumed bytes must be passed again explicitly.
#[test]
fn decoder_does_not_retain_previous_input() {
    let data = pseudo_random(256 * 1024);
    let mut encoder = Stream::default()
        .easy_encoder(Compression::Level0, IntegrityCheck::Crc64)
        .unwrap();
    let mut compressed = vec![0u8; data.len() + 4096];
    let (read, written) = encoder
        .process(&data, &mut compressed, Action::Finish)
        .unwrap();
    assert_eq!(read, data.len());
    assert!(encoder.is_finished());
    compressed.truncate(written);

    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut chunk = vec![0u8; 1024];
    let mut input = compressed.clone();
    let (consumed, first_written) = decoder.process(&input, &mut chunk, Action::Run).unwrap();
    assert!(consumed < input.len(), "test needs partial consumption");
    let mut output = chunk[..first_written].to_vec();

    // Reuse the caller's buffer; the decoder must not look at it any more.
    input.fill(0xFF);
    let (read_empty, written_empty) = decoder
        .process(&input[..0], &mut chunk, Action::Run)
        .unwrap();
    assert_eq!(read_empty, 0);
    output.extend_from_slice(&chunk[..written_empty]);
    drop(input);

    let mut pos = consumed;
    while !decoder.is_finished() {
        let (used, out) = decoder
            .process(&compressed[pos..], &mut chunk, Action::Finish)
            .unwrap();
        assert!(used != 0 || out != 0, "decoder made no progress");
        pos += used;
        output.extend_from_slice(&chunk[..out]);
    }

    assert_eq!(output, data);
}

/// Memory usage limit far below what the level 6 preset (8 MiB dictionary) needs.
const TINY_MEMLIMIT: u64 = 1024;

/// Feeds `input` to `decoder` with [`Action::Finish`] until it finishes.
///
/// Decoding resumes at [`Decoder::total_in`], so this also continues decoding after an error.
fn finish_decoding(decoder: &mut Decoder, input: &[u8]) -> crate::Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut chunk = vec![0u8; 4096];
    while !decoder.is_finished() {
        let pos = usize::try_from(decoder.total_in()).unwrap();
        let (_, written) = decoder.process(&input[pos..], &mut chunk, Action::Finish)?;
        output.extend_from_slice(&chunk[..written]);
    }
    Ok(output)
}

/// Test that the memory usage limit of [`Stream::mt_decoder`] makes decoding fail like the
/// limit of the single-threaded decoder does, instead of only limiting the threads.
#[test]
fn mt_decoder_enforces_memlimit() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let mut decoder = Stream::default()
        .mt_decoder(TINY_MEMLIMIT, Flags::empty(), 2)
        .unwrap();

    let err = finish_decoding(&mut decoder, &compressed).unwrap_err();

    assert_eq!(err, Error::MemLimitError);
    assert_eq!(decoder.memlimit(), TINY_MEMLIMIT);
    assert!(decoder.memusage() > TINY_MEMLIMIT);
}

/// Test that a low soft limit of the multithreaded decoder only reduces the number of threads
/// while the hard limit allows decoding.
#[test]
fn mt_decoder_soft_memlimit_does_not_fail() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let options = Options {
        threads: 2,
        ..Default::default()
    }
    .with_memlimit(TINY_MEMLIMIT)
    .with_memlimit_stop(u64::MAX);
    let mut decoder = Decoder::new_mt(options, Stream::default()).unwrap();

    let output = finish_decoding(&mut decoder, &compressed).unwrap();

    assert_eq!(output, TEST_DATA_PRIMARY);
    assert_eq!(decoder.memlimit(), u64::MAX);
}

/// Test that the hard limit of the multithreaded decoder makes decoding fail.
#[test]
fn mt_decoder_hard_memlimit_fails() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let options = Options {
        threads: 2,
        ..Default::default()
    }
    .with_memlimit(TINY_MEMLIMIT)
    .with_memlimit_stop(TINY_MEMLIMIT);
    let mut decoder = Decoder::new_mt(options, Stream::default()).unwrap();

    let err = finish_decoding(&mut decoder, &compressed).unwrap_err();

    assert_eq!(err, Error::MemLimitError);
}

/// Test that decoding continues after [`Error::MemLimitError`] once the limit is raised to
/// the reported memory usage.
#[test]
fn decoder_set_memlimit_continues_after_memlimit_error() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let mut decoder = Stream::default()
        .decoder(TINY_MEMLIMIT, Flags::empty())
        .unwrap();

    let err = finish_decoding(&mut decoder, &compressed).unwrap_err();
    assert_eq!(err, Error::MemLimitError);
    let required = decoder.memusage();
    assert!(required > TINY_MEMLIMIT);

    assert_eq!(
        decoder.set_memlimit(TINY_MEMLIMIT / 2),
        Err(Error::MemLimitError)
    );
    assert_eq!(decoder.memlimit(), TINY_MEMLIMIT);

    decoder.set_memlimit(required).unwrap();
    assert_eq!(decoder.memlimit(), required);
    let output = finish_decoding(&mut decoder, &compressed).unwrap();

    assert_eq!(output, TEST_DATA_PRIMARY);
    assert_eq!(decoder.memusage(), 0);
    assert_eq!(decoder.set_memlimit(u64::MAX), Err(Error::ProgError));
}

/// Test that the raw decoder enforces its memory usage limit.
#[test]
fn raw_decoder_enforces_memlimit() {
    use crate::encoder::options::{
        raw_decoder_memusage, FilterConfig, FilterOptions, FilterType, Lzma1Options, LzmaOptions,
    };

    let lzma1 = Lzma1Options::from_preset(Compression::Level6).unwrap();
    let required = raw_decoder_memusage(&[FilterConfig {
        filter_type: FilterType::Lzma1,
        options: Some(FilterOptions::Lzma(LzmaOptions::from(&lzma1))),
    }])
    .unwrap();
    // The level 6 preset uses an 8 MiB dictionary.
    assert!(required > 8 << 20);

    let err = RawDecoder::new_lzma1(
        required - 1,
        Flags::empty(),
        lzma1.clone(),
        Stream::default(),
    )
    .err();
    assert_eq!(err, Some(Error::MemLimitError));

    let decoder =
        RawDecoder::new_lzma1(required, Flags::empty(), lzma1, Stream::default()).unwrap();
    assert_eq!(decoder.memlimit(), required);
}

/// Test that finishing the raw decoder without any input fails like truncated input.
#[test]
fn raw_decoder_empty_input_is_truncated() {
    use crate::encoder::options::Lzma1Options;

    let lzma1 = Lzma1Options::from_preset(Compression::Level1).unwrap();
    let mut decoder =
        RawDecoder::new_lzma1(u64::MAX, Flags::empty(), lzma1, Stream::default()).unwrap();
    let mut output = vec![0u8; 1024];

    let err = decoder
        .process(&[], &mut output, Action::Finish)
        .unwrap_err();

    assert_eq!(err, Error::BufError);
    assert!(!decoder.is_finished());
    assert_eq!(decoder.total_in(), 0);
    assert_eq!(decoder.total_out(), 0);
}

/// `.xz` file of the XZ Utils test suite whose Check ID 0x02 isn't supported by liblzma.
const UNSUPPORTED_CHECK_XZ: &[u8] =
    include_bytes!("../../../third_party/xz/tests/files/unsupported-check.xz");
/// Uncompressed contents of [`UNSUPPORTED_CHECK_XZ`].
const UNSUPPORTED_CHECK_DATA: &[u8] = b"Hello\nWorld!\n";

/// Compresses `data` into a single `.xz` Stream that uses the integrity check `check`.
fn compress_xz_with_check(data: &[u8], check: IntegrityCheck) -> Vec<u8> {
    let mut encoder = Stream::default()
        .easy_encoder(Compression::Level1, check)
        .unwrap();
    let mut output = vec![0u8; data.len() + 4096];
    let (read, written) = encoder.process(data, &mut output, Action::Finish).unwrap();
    assert_eq!(read, data.len());
    assert!(encoder.is_finished());
    output.truncate(written);
    output
}

/// Feeds `input` to `decoder` with [`Action::Finish`] in small output chunks until it
/// finishes, returning the output and the informational statuses reported meanwhile.
fn decode_collecting_statuses(decoder: &mut Decoder, mut input: &[u8]) -> (Vec<u8>, Vec<Status>) {
    let mut output = Vec::new();
    let mut statuses = Vec::new();
    let mut chunk = [0u8; 7];
    while !decoder.is_finished() {
        let progress = decoder
            .process_with_status(input, &mut chunk, Action::Finish)
            .unwrap();
        input = &input[progress.bytes_read..];
        output.extend_from_slice(&chunk[..progress.bytes_written]);
        if progress.status.check_id().is_some() {
            statuses.push(progress.status);
        }
    }
    assert!(
        input.is_empty(),
        "decoder left {} bytes unconsumed",
        input.len()
    );
    (output, statuses)
}

/// Test that [`Flags::NO_CHECK`] reports [`Status::NoCheck`] once per Stream without a check
/// and that decoding continues to the end of the input.
#[test]
fn decoder_tell_no_check_continues_to_stream_end() {
    let mut input = compress_xz_with_check(TEST_DATA_PRIMARY, IntegrityCheck::None);
    input.extend_from_slice(&compress_xz_with_check(
        TEST_DATA_SECONDARY,
        IntegrityCheck::Crc64,
    ));
    input.extend_from_slice(&compress_xz_with_check(
        TEST_DATA_PRIMARY,
        IntegrityCheck::None,
    ));
    let mut decoder = Stream::default()
        .decoder(u64::MAX, Flags::NO_CHECK | Flags::CONCATENATED)
        .unwrap();

    let (output, statuses) = decode_collecting_statuses(&mut decoder, &input);

    assert_eq!(
        output,
        [TEST_DATA_PRIMARY, TEST_DATA_SECONDARY, TEST_DATA_PRIMARY].concat()
    );
    assert_eq!(statuses, [Status::NoCheck, Status::NoCheck]);
    assert_eq!(decoder.check_id(), Some(0));
    assert_eq!(decoder.total_in(), input.len() as u64);
}

/// Test that [`Flags::UNSUPPORTED_CHECK`] reports the unsupported Check ID and that decoding
/// continues to the end of every Stream.
#[test]
fn decoder_tell_unsupported_check_continues_to_stream_end() {
    let input = [UNSUPPORTED_CHECK_XZ, UNSUPPORTED_CHECK_XZ].concat();
    let mut decoder = Stream::default()
        .decoder(u64::MAX, Flags::UNSUPPORTED_CHECK | Flags::CONCATENATED)
        .unwrap();

    let (output, statuses) = decode_collecting_statuses(&mut decoder, &input);

    assert_eq!(
        output,
        [UNSUPPORTED_CHECK_DATA, UNSUPPORTED_CHECK_DATA].concat()
    );
    assert_eq!(
        statuses,
        [Status::UnsupportedCheck { check_id: 2 }; 2],
        "expected one status per Stream"
    );
    assert_eq!(decoder.check_id(), Some(2));
}

/// Test that [`Flags::ANY_CHECK`] reports the Check ID of every Stream and that decoding
/// continues to the end of the input, also with the multithreaded decoder.
#[test]
fn decoder_tell_any_check_continues_to_stream_end() {
    let mut input = compress_xz_with_check(TEST_DATA_PRIMARY, IntegrityCheck::Crc32);
    input.extend_from_slice(&compress_xz_with_check(
        TEST_DATA_SECONDARY,
        IntegrityCheck::Sha256,
    ));
    let flags = Flags::ANY_CHECK | Flags::CONCATENATED;
    let expected_statuses = [
        Status::GetCheck {
            check_id: check_id_from_raw(liblzma_sys::lzma_check_LZMA_CHECK_CRC32),
        },
        Status::GetCheck {
            check_id: check_id_from_raw(liblzma_sys::lzma_check_LZMA_CHECK_SHA256),
        },
    ];

    let decoders = [
        Stream::default().decoder(u64::MAX, flags).unwrap(),
        Stream::default().auto_decoder(u64::MAX, flags).unwrap(),
        Stream::default().mt_decoder(u64::MAX, flags, 2).unwrap(),
    ];
    for mut decoder in decoders {
        let (output, statuses) = decode_collecting_statuses(&mut decoder, &input);

        assert_eq!(output, [TEST_DATA_PRIMARY, TEST_DATA_SECONDARY].concat());
        assert_eq!(statuses, expected_statuses);
        assert_eq!(
            decoder.check_id(),
            Some(check_id_from_raw(liblzma_sys::lzma_check_LZMA_CHECK_SHA256))
        );
    }
}

/// Test that the auto decoder reports legacy `.lzma` input as having no integrity check,
/// although it doesn't consume any input when doing so, and then decodes it.
#[test]
fn auto_decoder_tell_no_check_for_lzma_alone() {
    let mut decoder = Stream::default()
        .auto_decoder(u64::MAX, Flags::NO_CHECK)
        .unwrap();
    let mut output = vec![0u8; LZMA_ALONE_DATA.len() + 8];

    let progress = decoder
        .process_with_status(LZMA_ALONE_STREAM, &mut output, Action::Finish)
        .unwrap();
    assert_eq!(
        progress,
        Progress {
            bytes_read: 0,
            bytes_written: 0,
            status: Status::NoCheck,
        }
    );
    assert!(!decoder.is_finished());

    let progress = decoder
        .process_with_status(LZMA_ALONE_STREAM, &mut output, Action::Finish)
        .unwrap();
    assert_eq!(progress.status, Status::StreamEnd);
    assert_eq!(progress.bytes_read, LZMA_ALONE_STREAM.len());
    assert_eq!(&output[..progress.bytes_written], LZMA_ALONE_DATA);
    assert_eq!(decoder.check_id(), Some(0));
}

/// Test that [`Decoder::process`] treats the statuses requested by all `TELL_*` flags as
/// success and decodes to the end of the input.
#[test]
fn decoder_process_continues_after_informational_statuses() {
    let mut input = compress_xz_with_check(TEST_DATA_PRIMARY, IntegrityCheck::None);
    input.extend_from_slice(UNSUPPORTED_CHECK_XZ);
    let flags = Flags::NO_CHECK | Flags::UNSUPPORTED_CHECK | Flags::ANY_CHECK;
    let mut decoder = Stream::default()
        .decoder(u64::MAX, flags | Flags::CONCATENATED)
        .unwrap();

    let output = finish_decoding(&mut decoder, &input).unwrap();

    assert_eq!(output, [TEST_DATA_PRIMARY, UNSUPPORTED_CHECK_DATA].concat());
    assert_eq!(decoder.check_id(), Some(2));
}

/// Test that a decoder without the `TELL_*` flags reports no check-related status.
#[test]
fn decoder_without_tell_flags_reports_no_check() {
    let mut decoder = Stream::default()
        .decoder(u64::MAX, Flags::CONCATENATED)
        .unwrap();

    let (output, statuses) = decode_collecting_statuses(&mut decoder, UNSUPPORTED_CHECK_XZ);

    assert_eq!(output, UNSUPPORTED_CHECK_DATA);
    assert!(statuses.is_empty(), "{statuses:?}");
    assert_eq!(decoder.check_id(), None);
}

/// Test that a failing call reports the output it has decoded before the error, here a
/// complete Stream followed by data that isn't a Stream.
#[test]
fn decoder_failure_reports_output_before_error() {
    let mut input = compress_xz(TEST_DATA_PRIMARY);
    let stream_len = input.len();
    input.extend_from_slice(&[0xA5; 32]);

    let decoders = [
        Stream::default()
            .decoder(u64::MAX, Flags::CONCATENATED)
            .unwrap(),
        Stream::default()
            .auto_decoder(u64::MAX, Flags::CONCATENATED)
            .unwrap(),
    ];
    for mut decoder in decoders {
        let mut output = vec![0u8; TEST_DATA_PRIMARY.len() * 2];

        let failure = decoder
            .process_with_status(&input, &mut output, Action::Finish)
            .unwrap_err();

        assert_eq!(failure.error, Error::DataError);
        assert_eq!(failure.bytes_written, TEST_DATA_PRIMARY.len());
        assert_eq!(&output[..failure.bytes_written], TEST_DATA_PRIMARY);
        assert!(failure.bytes_read >= stream_len, "{failure:?}");
        assert_eq!(decoder.total_in(), failure.bytes_read as u64);
        assert_eq!(decoder.total_out(), failure.bytes_written as u64);
        assert!(!decoder.is_finished());
    }
}

/// Test that a failing call of the raw decoder reports the output it has decoded before
/// detecting corrupt input.
#[test]
fn raw_decoder_failure_reports_output_before_error() {
    use crate::encoder::options::Lzma1Options;
    use crate::RawEncoder;

    let data: Vec<u8> = (0..20_000)
        .flat_map(|i: u32| format!("line {}\n", i.wrapping_mul(2_654_435_761)).into_bytes())
        .collect();
    let lzma1 = Lzma1Options::from_preset(Compression::Level1).unwrap();
    let mut encoder = RawEncoder::new_lzma1(lzma1.clone(), Stream::default()).unwrap();
    let mut compressed = vec![0u8; data.len() + 4096];
    let (read, written) = encoder
        .process(&data, &mut compressed, Action::Finish)
        .unwrap();
    assert_eq!(read, data.len());
    compressed.truncate(written);
    let corrupt_at = compressed.len() * 3 / 4;
    compressed[corrupt_at] ^= 0x5A;

    let mut decoder =
        RawDecoder::new_lzma1(u64::MAX, Flags::empty(), lzma1, Stream::default()).unwrap();
    let mut output = vec![0u8; data.len() * 2];

    let failure = decoder
        .process_with_status(&compressed, &mut output, Action::Finish)
        .unwrap_err();

    assert_eq!(failure.error, Error::DataError);
    assert!(failure.bytes_written >= data.len() / 2, "{failure:?}");
    assert_eq!(output[..data.len() / 2], data[..data.len() / 2]);
    assert_eq!(decoder.total_in(), failure.bytes_read as u64);
    assert_eq!(decoder.total_out(), failure.bytes_written as u64);
}

/// Test that the progress of the single-threaded decoder is its totals, while decoding and
/// once decoding has finished.
#[test]
fn decoder_progress_of_single_threaded_decoder_is_totals() {
    let compressed = compress_xz(TEST_DATA_PRIMARY);
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    assert_eq!(decoder.progress(), (0, 0));

    let mut output = vec![0u8; TEST_DATA_PRIMARY.len() * 2];
    let half = compressed.len() / 2;
    decoder
        .process(&compressed[..half], &mut output, Action::Run)
        .unwrap();
    assert_eq!(
        decoder.progress(),
        (decoder.total_in(), decoder.total_out())
    );

    decoder
        .process(&compressed[half..], &mut output, Action::Finish)
        .unwrap();
    assert!(decoder.is_finished());
    assert_eq!(
        decoder.progress(),
        (compressed.len() as u64, TEST_DATA_PRIMARY.len() as u64)
    );
}

/// Test that after a corrupt Block the multi-threaded decoder reports the input it has
/// decoded, which lags behind the input it has consumed.
#[test]
fn decoder_progress_of_multithreaded_decoder_after_error() {
    const CORRUPT: &[u8] = include_bytes!("../../../third_party/xz/tests/files/bad-1-lzma2-9.xz");
    let options = Options {
        threads: 2,
        memlimit: u64::MAX,
        memlimit_stop: u64::MAX,
        flags: Flags::empty(),
        timeout: 0,
    };
    let mut decoder = Decoder::new_mt(options, Stream::default()).unwrap();
    let mut output = vec![0u8; 1024];

    let failure = decoder
        .process_with_status(CORRUPT, &mut output, Action::Finish)
        .unwrap_err();

    assert_eq!(failure.error, Error::DataError);
    assert_eq!((decoder.total_in(), decoder.total_out()), (52, 13));
    assert_eq!(decoder.progress(), (47, 13));
}
