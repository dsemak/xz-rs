use crate::decoder::options::Flags;
use crate::encoder::options::{Compression, IntegrityCheck, Lzma1Options, Options};
use crate::{Action, Error, RawDecoder, Stream};

use super::*;

const TEST_DATA: &[u8] = b"The quick brown fox jumps over the lazy dog";

fn encode_all(encoder: &mut Encoder, data: &[u8]) -> Vec<u8> {
    let mut output = vec![0u8; 4096];
    let mut compressed = Vec::new();
    let mut remaining_data = data;

    // Process all input data
    while !remaining_data.is_empty() {
        let (read, written) = encoder
            .process(remaining_data, &mut output, Action::Run)
            .unwrap();

        if read == 0 && written == 0 {
            // No progress at all; avoid spinning forever
            break;
        }

        remaining_data = &remaining_data[read..];
        compressed.extend_from_slice(&output[..written]);
    }

    // Finish the stream, allowing liblzma to emit remaining blocks across calls.
    while !encoder.is_finished() {
        let (_, written_finish) = encoder.process(&[], &mut output, Action::Finish).unwrap();

        if written_finish == 0 {
            // Nothing emitted yet; try again until liblzma signals completion.
            continue;
        }

        compressed.extend_from_slice(&output[..written_finish]);
    }

    compressed
}

fn encode_all_alone(encoder: &mut AloneEncoder, data: &[u8]) -> Vec<u8> {
    let mut output = vec![0u8; 4096];
    let mut compressed = Vec::new();
    let mut remaining_data = data;

    while !remaining_data.is_empty() {
        let (read, written) = encoder
            .process(remaining_data, &mut output, Action::Run)
            .unwrap();

        if read == 0 && written == 0 {
            break;
        }

        remaining_data = &remaining_data[read..];
        compressed.extend_from_slice(&output[..written]);
    }

    while !encoder.is_finished() {
        let (_, written_finish) = encoder.process(&[], &mut output, Action::Finish).unwrap();
        if written_finish == 0 {
            continue;
        }
        compressed.extend_from_slice(&output[..written_finish]);
    }

    compressed
}

/// Test basic encoder round-trip compression and decompression.
#[test]
fn easy_encoder_round_trip() {
    let mut encoder = Stream::default()
        .easy_encoder(Compression::Level6, IntegrityCheck::Crc32)
        .unwrap();

    let compressed = encode_all(&mut encoder, TEST_DATA);
    assert!(encoder.is_finished());
    assert_eq!(encoder.total_in(), TEST_DATA.len() as u64);
    assert!(encoder.total_out() > 0);

    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();

    let mut output = vec![0u8; TEST_DATA.len() * 2];
    let (read, written) = decoder
        .process(&compressed, &mut output, Action::Finish)
        .unwrap();

    assert_eq!(read, compressed.len());
    assert_eq!(written, TEST_DATA.len());
    assert_eq!(&output[..written], TEST_DATA);
    assert!(decoder.is_finished());
}

/// Test `.lzma` encoder round-trip via `.lzma` decoder.
#[test]
fn alone_encoder_round_trip() {
    let options = Lzma1Options::from_preset(Compression::Level6).unwrap();
    let mut encoder = Stream::default().alone_encoder(options).unwrap();

    let compressed = encode_all_alone(&mut encoder, TEST_DATA);
    assert!(encoder.is_finished());
    assert_eq!(encoder.total_in(), TEST_DATA.len() as u64);
    assert!(encoder.total_out() > 0);

    let mut decoder = Stream::default().alone_decoder(u64::MAX).unwrap();
    let mut output = vec![0u8; TEST_DATA.len() * 2];
    let (_, written) = decoder
        .process(&compressed, &mut output, Action::Finish)
        .unwrap();
    assert_eq!(written, TEST_DATA.len());
    assert_eq!(&output[..written], TEST_DATA);
}

/// Test `.lzma` encoder rejects unsupported actions.
#[test]
fn alone_encoder_rejects_flush_actions() {
    let options = Lzma1Options::from_preset(Compression::Level1).unwrap();
    let mut encoder = Stream::default().alone_encoder(options).unwrap();
    let mut output = vec![0u8; 128];

    let err = encoder
        .process(TEST_DATA, &mut output, Action::SyncFlush)
        .unwrap_err();
    assert_eq!(err, Error::ProgError);
}

/// Test encoder state tracking and finish behavior.
#[test]
fn encoder_tracks_totals_and_finish_behavior() {
    let stream = Stream::default();
    let mut encoder = Encoder::new(Compression::Level5, IntegrityCheck::None, stream).unwrap();

    let mut buffer = vec![0u8; 2048];
    let (bytes_read, first_written) = encoder
        .process(TEST_DATA, &mut buffer, Action::Run)
        .unwrap();
    assert_eq!(bytes_read, TEST_DATA.len());
    assert!(!encoder.is_finished());
    assert_eq!(encoder.total_in(), bytes_read as u64);
    assert_eq!(encoder.total_out(), first_written as u64);

    let (_, second_written) = encoder.process(&[], &mut buffer, Action::Finish).unwrap();
    assert!(encoder.is_finished());
    assert_eq!(encoder.total_in(), TEST_DATA.len() as u64);
    assert_eq!(encoder.total_out(), (first_written + second_written) as u64);

    let err = encoder
        .process(&[], &mut buffer, Action::Finish)
        .unwrap_err();
    assert_eq!(err, Error::ProgError);

    for action in [Action::Run, Action::SyncFlush, Action::FullFlush] {
        let err = encoder.process(TEST_DATA, &mut buffer, action).unwrap_err();
        assert_eq!(err, Error::ProgError, "{action:?}");
    }
}

/// Test that the `.lzma` encoder rejects every call once the stream has finished.
#[test]
fn alone_encoder_process_after_finish_errors() {
    let options = Lzma1Options::from_preset(Compression::Level1).unwrap();
    let mut encoder = Stream::default().alone_encoder(options).unwrap();

    encode_all_alone(&mut encoder, TEST_DATA);
    assert!(encoder.is_finished());

    let mut output = vec![0u8; 128];
    for action in [Action::Run, Action::Finish] {
        let err = encoder.process(TEST_DATA, &mut output, action).unwrap_err();
        assert_eq!(err, Error::ProgError, "{action:?}");
    }
}

/// Test that the raw encoder rejects every call once the stream has finished.
#[test]
fn raw_encoder_process_after_finish_errors() {
    let options = Lzma1Options::from_preset(Compression::Level1).unwrap();
    let mut encoder = RawEncoder::new_lzma1(options, Stream::default()).unwrap();

    let mut output = vec![0u8; 4096];
    let (read, _) = encoder
        .process(TEST_DATA, &mut output, Action::Finish)
        .unwrap();
    assert_eq!(read, TEST_DATA.len());
    assert!(encoder.is_finished());

    for action in [Action::Run, Action::Finish] {
        let err = encoder.process(TEST_DATA, &mut output, action).unwrap_err();
        assert_eq!(err, Error::ProgError, "{action:?}");
    }
}

/// Test multithreaded encoder produces valid compressed stream.
#[test]
fn multithreaded_encoder_produces_valid_stream() {
    let options = Options {
        level: Compression::Level3,
        check: IntegrityCheck::Crc32,
        threads: 2,
        block_size: 64 * 1024,
        timeout: 10,
        filters: Vec::new(),
    };

    let stream = Stream::default();
    let mut encoder = Encoder::new_mt(options, stream).unwrap();

    let compressed = encode_all(&mut encoder, TEST_DATA);
    assert!(encoder.is_finished());
    assert_eq!(encoder.threads(), 2);
    assert_eq!(encoder.check(), IntegrityCheck::Crc32);

    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut output = vec![0u8; TEST_DATA.len() * 2];
    let (_, written) = decoder
        .process(&compressed, &mut output, Action::Finish)
        .unwrap();
    assert_eq!(written, TEST_DATA.len());
    assert_eq!(&output[..written], TEST_DATA);
}

/// Test zero threads are promoted to one for multithreaded encoder.
#[test]
fn multithreaded_encoder_from_stream_promotes_zero_threads() {
    let mut encoder = Stream::default()
        .multithreaded_encoder(Compression::Level4, IntegrityCheck::Crc32, 0)
        .unwrap();
    assert_eq!(encoder.threads(), 1);

    let compressed = encode_all(&mut encoder, TEST_DATA);
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut output = vec![0u8; TEST_DATA.len() * 2];
    let (_, written) = decoder
        .process(&compressed, &mut output, Action::Finish)
        .unwrap();
    assert_eq!(written, TEST_DATA.len());
    assert_eq!(&output[..written], TEST_DATA);
}

/// Test all compression levels produce valid output.
#[test]
fn all_compression_levels_work() {
    let levels = [
        Compression::Level0,
        Compression::Level1,
        Compression::Level2,
        Compression::Level3,
        Compression::Level4,
        Compression::Level5,
        Compression::Level6,
        Compression::Level7,
        Compression::Level8,
        Compression::Level9,
    ];

    for level in levels {
        let mut encoder = Stream::default()
            .easy_encoder(level, IntegrityCheck::Crc32)
            .unwrap();
        assert_eq!(encoder.compression_level(), level);

        let compressed = encode_all(&mut encoder, TEST_DATA);
        assert!(!compressed.is_empty());
        assert!(encoder.is_finished());

        // Verify decompression works
        let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
        let mut output = vec![0u8; TEST_DATA.len() * 2];
        let (_, written) = decoder
            .process(&compressed, &mut output, Action::Finish)
            .unwrap();
        assert_eq!(written, TEST_DATA.len());
        assert_eq!(&output[..written], TEST_DATA);
    }
}

/// Test all integrity check types work correctly.
#[test]
fn all_integrity_checks_work() {
    let checks = [
        IntegrityCheck::None,
        IntegrityCheck::Crc32,
        IntegrityCheck::Crc64,
        IntegrityCheck::Sha256,
    ];

    for check in checks {
        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level3, check)
            .unwrap();
        assert_eq!(encoder.check(), check);

        let compressed = encode_all(&mut encoder, TEST_DATA);
        assert!(!compressed.is_empty());
        assert!(encoder.is_finished());

        // Verify decompression works
        let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
        let mut output = vec![0u8; TEST_DATA.len() * 2];
        let (_, written) = decoder
            .process(&compressed, &mut output, Action::Finish)
            .unwrap();
        assert_eq!(written, TEST_DATA.len());
        assert_eq!(&output[..written], TEST_DATA);
    }
}

/// Test error handling for insufficient output buffer.
#[test]
fn encoder_handles_insufficient_output_buffer() {
    let mut encoder = Stream::default()
        .easy_encoder(Compression::Level1, IntegrityCheck::None)
        .unwrap();

    // Try with a very small output buffer
    let mut small_buffer = vec![0u8; 1];
    let result = encoder.process(TEST_DATA, &mut small_buffer, Action::Run);

    // Should succeed but process only partial data
    assert!(result.is_ok());
    let (bytes_read, bytes_written) = result.unwrap();
    assert!(bytes_read <= TEST_DATA.len());
    assert!(bytes_written <= small_buffer.len());
}

/// Test encoder works with output buffers smaller than the compressed stream.
#[test]
fn encoder_small_output_buffer_progress() {
    let mut encoder = Stream::default()
        .easy_encoder(Compression::Level1, IntegrityCheck::Crc32)
        .unwrap();

    let mut remaining = TEST_DATA;
    let mut scratch = vec![0u8; 8];
    let mut compressed = Vec::new();

    while !remaining.is_empty() {
        let (read, written) = encoder
            .process(remaining, &mut scratch, Action::Run)
            .unwrap();
        compressed.extend_from_slice(&scratch[..written]);
        remaining = &remaining[read..];

        if read == 0 && written == 0 {
            break;
        }
    }

    while !encoder.is_finished() {
        let (read, written) = encoder.process(&[], &mut scratch, Action::Finish).unwrap();
        compressed.extend_from_slice(&scratch[..written]);

        if read == 0 && written == 0 {
            assert!(encoder.is_finished());
        }
    }

    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut output = vec![0u8; TEST_DATA.len() * 2];
    let (read, written) = decoder
        .process(&compressed, &mut output, Action::Finish)
        .unwrap();

    assert_eq!(read, compressed.len());
    assert_eq!(written, TEST_DATA.len());
    assert_eq!(&output[..written], TEST_DATA);
}

/// Test encoder behavior with empty input data.
#[test]
fn encoder_handles_empty_input() {
    let mut encoder = Stream::default()
        .easy_encoder(Compression::Level1, IntegrityCheck::Crc32)
        .unwrap();

    let empty_data = b"";
    let mut output = vec![0u8; 1024];

    // Process empty data
    let (read, written) = encoder
        .process(empty_data, &mut output, Action::Run)
        .unwrap();
    assert_eq!(read, 0);

    // Finish the stream
    let (_, written_finish) = encoder
        .process(&[], &mut output[written..], Action::Finish)
        .unwrap();

    assert!(encoder.is_finished());
    assert!(written_finish > 0); // Should still have header/footer

    // Verify the compressed empty stream can be decompressed
    let compressed = &output[..written + written_finish];
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut decompressed = vec![0u8; 100];
    let (_, decompressed_len) = decoder
        .process(compressed, &mut decompressed, Action::Finish)
        .unwrap();
    assert_eq!(decompressed_len, 0);
}

/// Test different Action types during encoding.
#[test]
fn encoder_handles_different_actions() {
    // Test Action::SyncFlush
    {
        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level2, IntegrityCheck::Crc32)
            .unwrap();

        let mut output = vec![0u8; 4096];
        let (read, _written) = encoder
            .process(&[], &mut output, Action::SyncFlush)
            .unwrap();
        assert_eq!(read, 0);
        // SyncFlush should succeed without error
    }

    // Test Action::FullFlush
    {
        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level2, IntegrityCheck::Crc32)
            .unwrap();

        let mut output = vec![0u8; 4096];
        let (read, _written) = encoder
            .process(&[], &mut output, Action::FullFlush)
            .unwrap();
        assert_eq!(read, 0);
        // FullFlush should succeed without error
    }

    // Test normal encoding with Action::Run and Action::Finish
    {
        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level2, IntegrityCheck::Crc32)
            .unwrap();

        let compressed = encode_all(&mut encoder, TEST_DATA);
        assert!(encoder.is_finished());
        assert_eq!(encoder.total_in(), TEST_DATA.len() as u64);

        // Verify the compressed stream can be decompressed
        let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
        let mut decompressed = vec![0u8; TEST_DATA.len() * 2];
        let (_, decompressed_len) = decoder
            .process(&compressed, &mut decompressed, Action::Finish)
            .unwrap();
        assert_eq!(decompressed_len, TEST_DATA.len());
        assert_eq!(&decompressed[..decompressed_len], TEST_DATA);
    }
}

/// Test encoder with large data input.
#[test]
fn encoder_handles_large_data() {
    let large_data = vec![42u8; 1024 * 1024]; // 1MB of data
    let mut encoder = Stream::default()
        .easy_encoder(Compression::Level1, IntegrityCheck::Crc32)
        .unwrap();

    let compressed = encode_all(&mut encoder, &large_data);
    assert!(!compressed.is_empty());
    assert!(encoder.is_finished());
    assert_eq!(encoder.total_in(), large_data.len() as u64);

    // Verify decompression
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut decompressed = vec![0u8; large_data.len() + 1024];
    let (_, decompressed_len) = decoder
        .process(&compressed, &mut decompressed, Action::Finish)
        .unwrap();
    assert_eq!(decompressed_len, large_data.len());
    assert_eq!(&decompressed[..decompressed_len], &large_data[..]);
}

/// Test encoder options builder methods.
#[test]
fn encoder_options_builder_methods() {
    let options = Options::default()
        .with_level(Compression::Level5)
        .with_check(IntegrityCheck::Sha256)
        .with_threads(4)
        .with_block_size(128 * 1024)
        .with_timeout(500);

    let stream = Stream::default();
    let mut encoder = Encoder::new_mt(options, stream).unwrap();

    assert_eq!(encoder.compression_level(), Compression::Level5);
    assert_eq!(encoder.check(), IntegrityCheck::Sha256);
    assert_eq!(encoder.threads(), 4);

    let compressed = encode_all(&mut encoder, TEST_DATA);
    assert!(!compressed.is_empty());

    // Verify decompression works
    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut output = vec![0u8; TEST_DATA.len() * 2];
    let (_, written) = decoder
        .process(&compressed, &mut output, Action::Finish)
        .unwrap();
    assert_eq!(written, TEST_DATA.len());
    assert_eq!(&output[..written], TEST_DATA);
}

/// Test encoder state after multiple operations.
#[test]
fn encoder_state_consistency() {
    let mut encoder = Stream::default()
        .easy_encoder(Compression::Level3, IntegrityCheck::Crc64)
        .unwrap();

    // Initial state
    assert!(!encoder.is_finished());
    assert_eq!(encoder.total_in(), 0);
    assert_eq!(encoder.total_out(), 0);

    let mut output = vec![0u8; 2048];

    // First chunk
    let chunk1 = &TEST_DATA[..10];
    let (read1, written1) = encoder.process(chunk1, &mut output, Action::Run).unwrap();
    assert_eq!(read1, chunk1.len());
    assert_eq!(encoder.total_in(), chunk1.len() as u64);
    assert_eq!(encoder.total_out(), written1 as u64);
    assert!(!encoder.is_finished());

    // Second chunk
    let chunk2 = &TEST_DATA[10..];
    let (read2, written2) = encoder
        .process(chunk2, &mut output[written1..], Action::Run)
        .unwrap();
    assert_eq!(read2, chunk2.len());
    assert_eq!(encoder.total_in(), TEST_DATA.len() as u64);
    assert_eq!(encoder.total_out(), (written1 + written2) as u64);
    assert!(!encoder.is_finished());

    // Finish
    let (read3, written3) = encoder
        .process(&[], &mut output[written1 + written2..], Action::Finish)
        .unwrap();
    assert_eq!(read3, 0);
    assert_eq!(encoder.total_in(), TEST_DATA.len() as u64);
    assert_eq!(encoder.total_out(), (written1 + written2 + written3) as u64);
    assert!(encoder.is_finished());
}

/// Test that finishing with empty input does not consume the leftover of a previous call.
///
/// The previous slice is only borrowed for that call; afterwards the caller may reuse or free
/// it, so the stream must contain exactly the bytes reported as consumed.
#[test]
fn encoder_does_not_retain_previous_input() {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut data: Vec<u8> = (0..2 * 1024 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect();

    let mut encoder = Stream::default()
        .easy_encoder(Compression::Level0, IntegrityCheck::Crc64)
        .unwrap();
    let mut output = vec![0u8; 64];
    let (consumed, written) = encoder.process(&data, &mut output, Action::Run).unwrap();
    assert!(consumed < data.len(), "test needs partial consumption");
    let mut compressed = output[..written].to_vec();
    let expected = data[..consumed].to_vec();

    // Reuse the caller's buffer; the encoder must not look at it any more.
    data.fill(0xFF);
    drop(data);

    let mut output = vec![0u8; 64 * 1024];
    while !encoder.is_finished() {
        let (read, written) = encoder.process(&[], &mut output, Action::Finish).unwrap();
        assert_eq!(read, 0);
        compressed.extend_from_slice(&output[..written]);
    }
    assert_eq!(encoder.total_in(), consumed as u64);

    let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
    let mut decoded = vec![0u8; expected.len() + 1];
    let (_, decoded_len) = decoder
        .process(&compressed, &mut decoded, Action::Finish)
        .unwrap();
    assert!(decoder.is_finished());
    assert_eq!(&decoded[..decoded_len], expected.as_slice());
}

/// Test that completing a flushing action keeps the stream open, so that encoding continues
/// after it, and that only completing [`Action::Finish`] ends the stream.
#[test]
fn flushing_actions_keep_the_stream_open() {
    for flush in [Action::SyncFlush, Action::FullFlush, Action::FullBarrier] {
        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level1, IntegrityCheck::Crc64)
            .unwrap();
        let mut output = vec![0u8; 4096];
        let mut compressed = Vec::new();

        // The same input is passed until the flush has been completed.
        let mut input = TEST_DATA;
        loop {
            let progress = encoder
                .process_with_status(input, &mut output, flush)
                .unwrap();
            input = &input[progress.bytes_read..];
            compressed.extend_from_slice(&output[..progress.bytes_written]);
            if progress.completed {
                break;
            }
        }
        assert!(input.is_empty(), "{flush:?}");
        assert!(!encoder.is_finished(), "{flush:?}");

        compressed.extend(encode_all(&mut encoder, TEST_DATA));
        assert!(encoder.is_finished(), "{flush:?}");

        let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
        let mut decoded = vec![0u8; 4 * TEST_DATA.len()];
        let (_, written) = decoder
            .process(&compressed, &mut decoded, Action::Finish)
            .unwrap();
        assert!(decoder.is_finished(), "{flush:?}");
        assert_eq!(
            &decoded[..written],
            [TEST_DATA, TEST_DATA].concat(),
            "{flush:?}"
        );
    }
}

/// Runs `encoder` with `action` and the same `input` until the action has been completed,
/// appending the output to `compressed`.
fn complete_action(encoder: &mut Encoder, input: &[u8], action: Action, compressed: &mut Vec<u8>) {
    let mut output = vec![0u8; 4096];
    let mut input = input;
    loop {
        let progress = encoder
            .process_with_status(input, &mut output, action)
            .unwrap();
        input = &input[progress.bytes_read..];
        compressed.extend_from_slice(&output[..progress.bytes_written]);
        if progress.completed {
            break;
        }
    }
}

/// Returns the LZMA2 filter with the options of `preset`.
fn lzma2(preset: Compression) -> options::FilterConfig {
    let lzma1 = Lzma1Options::from_preset(preset).unwrap();
    options::FilterConfig {
        filter_type: options::FilterType::Lzma2,
        options: Some(options::FilterOptions::Lzma(options::LzmaOptions::from(
            &lzma1,
        ))),
    }
}

/// Returns the Delta filter with the distance `distance`.
fn delta(distance: u32) -> options::FilterConfig {
    options::FilterConfig {
        filter_type: options::FilterType::Delta,
        options: Some(options::FilterOptions::Delta(options::DeltaOptions {
            distance,
        })),
    }
}

/// Test that the filter chain can be changed between Blocks of the single-threaded and the
/// multi-threaded encoder, which is reflected in the Block Header of the next Block, and that
/// an invalid chain or a finished encoder is rejected.
#[test]
fn update_filters_between_blocks() {
    let mt_options = Options::default()
        .with_threads(2)
        .with_filters(vec![lzma2(Compression::Level1)]);
    let encoders = [
        Encoder::new_with_filters(
            vec![lzma2(Compression::Level1)],
            IntegrityCheck::Crc64,
            Stream::default(),
        )
        .unwrap(),
        Encoder::new_mt(mt_options, Stream::default()).unwrap(),
    ];
    for mut encoder in encoders {
        let threads = encoder.threads();
        let mut compressed = Vec::new();
        complete_action(
            &mut encoder,
            TEST_DATA,
            Action::FullBarrier,
            &mut compressed,
        );

        // LZMA2 must be the last filter.
        assert_eq!(
            encoder.update_filters(&[lzma2(Compression::Level1), delta(4)]),
            Err(Error::OptionsError),
            "{threads}"
        );
        encoder
            .update_filters(&[delta(4), lzma2(Compression::Level1)])
            .unwrap();
        compressed.extend(encode_all(&mut encoder, TEST_DATA));
        assert_eq!(
            encoder.update_filters(&[lzma2(Compression::Level1)]),
            Err(Error::ProgError),
            "{threads}"
        );

        // The Filter Flags of Delta with a distance of 4 followed by LZMA2 are in the Block
        // Header of the second Block only.
        let delta_flags = [0x03, 0x01, 0x03, 0x21];
        let headers = compressed
            .windows(delta_flags.len())
            .filter(|window| *window == delta_flags)
            .count();
        assert_eq!(headers, 1, "{threads}");

        let mut decoder = Stream::default().decoder(u64::MAX, Flags::empty()).unwrap();
        let mut decoded = vec![0u8; 4 * TEST_DATA.len()];
        let (_, written) = decoder
            .process(&compressed, &mut decoded, Action::Finish)
            .unwrap();
        assert!(decoder.is_finished(), "{threads}");
        assert_eq!(
            &decoded[..written],
            [TEST_DATA, TEST_DATA].concat(),
            "{threads}"
        );
    }
}

/// Test that the preset dictionary of a filter chain given to [`Encoder::update_filters`]
/// stays valid for all the following Blocks of the single-threaded and the multi-threaded
/// encoder after the caller's chain has been dropped, so that every Block decodes with it.
#[test]
fn update_filters_keeps_the_preset_dictionary_alive() {
    // Pseudo-random bytes don't compress, so the Blocks are small only if they use the
    // preset dictionary.
    let mut state = 1u32;
    let dict: Vec<u8> = (0..1 << 18)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) as u8
        })
        .collect();
    let input = &dict[1 << 16..1 << 17];
    let lzma2_with_dict = || {
        let mut config = lzma2(Compression::Level1);
        if let Some(options::FilterOptions::Lzma(lzma)) = config.options.as_mut() {
            lzma.preset_dict = Some(dict.clone());
        }
        config
    };

    let mt_options = Options::default()
        .with_threads(2)
        .with_filters(vec![lzma2(Compression::Level1)]);
    let encoders = [
        Encoder::new_with_filters(
            vec![lzma2(Compression::Level1)],
            IntegrityCheck::Crc64,
            Stream::default(),
        )
        .unwrap(),
        Encoder::new_mt(mt_options, Stream::default()).unwrap(),
    ];
    for mut encoder in encoders {
        let threads = encoder.threads();
        let mut first_block = Vec::new();
        complete_action(&mut encoder, input, Action::FullFlush, &mut first_block);

        let chain = vec![lzma2_with_dict()];
        encoder.update_filters(&chain).unwrap();
        drop(chain);
        // Reuse the memory a freed copy of the dictionary would have occupied, so that the
        // Blocks don't decode if liblzma read the dictionary from there. An allocator that
        // unmaps the freed memory makes the encoder crash instead.
        let overwrites: Vec<Vec<u8>> = (0..4).map(|_| vec![0x55; dict.len()]).collect();

        // Unlike `Action::FullBarrier`, `Action::FullFlush` waits for all the output of the
        // Block also in the multi-threaded encoder. Each Block starts with its Block Header,
        // whose size is stored in its first byte, followed by the LZMA2 data of the Block.
        for block_number in 2..=4 {
            let mut block = Vec::new();
            complete_action(&mut encoder, input, Action::FullFlush, &mut block);
            assert!(
                block.len() < input.len() / 8,
                "threads {threads}, Block {block_number}"
            );

            let header_size = (usize::from(block[0]) + 1) * 4;
            let mut decoder = RawDecoder::new(
                u64::MAX,
                Flags::empty(),
                &[lzma2_with_dict()],
                Stream::default(),
            )
            .unwrap();
            let mut decoded = vec![0u8; 2 * input.len()];
            let (_, written) = decoder
                .process(&block[header_size..], &mut decoded, Action::Run)
                .unwrap();
            assert!(
                decoder.is_finished(),
                "threads {threads}, Block {block_number}"
            );
            assert_eq!(
                &decoded[..written],
                input,
                "threads {threads}, Block {block_number}"
            );
        }
        drop(overwrites);
    }
}

/// Test that the raw encoder encodes with a filter chain, flushes with
/// [`Action::SyncFlush`] without ending the stream, and that the raw decoder decodes the
/// output with the same chain.
#[test]
fn raw_filter_chain_round_trip_with_flush() {
    let filters = [delta(2), lzma2(Compression::Level0)];
    let mut encoder = RawEncoder::new(&filters, Stream::default()).unwrap();
    let mut output = vec![0u8; 4096];
    let mut compressed = Vec::new();

    let mut input = TEST_DATA;
    loop {
        let progress = encoder
            .process_with_status(input, &mut output, Action::SyncFlush)
            .unwrap();
        input = &input[progress.bytes_read..];
        compressed.extend_from_slice(&output[..progress.bytes_written]);
        if progress.completed {
            break;
        }
    }
    assert!(!encoder.is_finished());

    // Everything read so far can be decoded from the flushed output.
    let mut decoder =
        RawDecoder::new(u64::MAX, Flags::empty(), &filters, Stream::default()).unwrap();
    let mut decoded = vec![0u8; 4 * TEST_DATA.len()];
    let (_, written) = decoder
        .process(&compressed, &mut decoded, Action::Run)
        .unwrap();
    assert_eq!(&decoded[..written], TEST_DATA);

    while !encoder.is_finished() {
        let (read, written) = encoder
            .process(TEST_DATA, &mut output, Action::Finish)
            .unwrap();
        assert!(read == TEST_DATA.len() || read == 0);
        compressed.extend_from_slice(&output[..written]);
    }

    let mut decoder =
        RawDecoder::new(u64::MAX, Flags::empty(), &filters, Stream::default()).unwrap();
    let (_, written) = decoder
        .process(&compressed, &mut decoded, Action::Finish)
        .unwrap();
    assert!(decoder.is_finished());
    assert_eq!(&decoded[..written], [TEST_DATA, TEST_DATA].concat());
}

/// Test that the raw encoder rejects flushing with a filter that can't flush.
#[test]
fn raw_encoder_rejects_flush_with_bcj() {
    let x86 = options::FilterConfig {
        filter_type: options::FilterType::X86,
        options: None,
    };
    let mut encoder =
        RawEncoder::new(&[x86, lzma2(Compression::Level0)], Stream::default()).unwrap();
    let mut output = vec![0u8; 4096];
    assert_eq!(
        encoder
            .process(TEST_DATA, &mut output, Action::SyncFlush)
            .unwrap_err(),
        Error::OptionsError
    );
    assert_eq!(
        encoder
            .process(TEST_DATA, &mut output, Action::FullBarrier)
            .unwrap_err(),
        Error::ProgError
    );
}

/// Test that a failing call reports the output it has produced before the error: the
/// Stream Header that the multi-threaded `.xz` encoder writes before the options of the
/// first Block turn out to be unsupported, like upstream `xz -T2 --arm=start=2 --lzma2`
/// writes. The single-threaded encoder rejects such options when it is created.
#[test]
fn failure_reports_output_before_error() {
    let filters = options::parse_filter_chain("arm:start=2 lzma2:preset=0", false).unwrap();
    let options = Options {
        check: IntegrityCheck::Crc64,
        threads: 2,
        // liblzma can't determine the default Block size with this chain.
        block_size: 1 << 20,
        filters,
        ..Default::default()
    };
    let mut encoder = Encoder::new_mt(options, Stream::default()).unwrap();

    // The worker threads report the error once they have started, so the encoder may return
    // without an error before.
    let mut compressed = Vec::new();
    let mut input = TEST_DATA;
    let mut output = vec![0u8; 4096];
    let failure = loop {
        match encoder.process_with_status(input, &mut output, Action::Finish) {
            Ok(progress) => {
                input = &input[progress.bytes_read..];
                compressed.extend_from_slice(&output[..progress.bytes_written]);
            }
            Err(failure) => break failure,
        }
    };
    compressed.extend_from_slice(&output[..failure.bytes_written]);

    assert_eq!(failure.error, Error::OptionsError);
    assert_eq!(
        compressed,
        [0xFD, b'7', b'z', b'X', b'Z', 0, 0, 4, 0xE6, 0xD6, 0xB4, 0x46]
    );
}

/// Test that filter chain strings are parsed like `xz --filters` does, including presets,
/// `--` separators and the options of each filter.
#[test]
fn parse_filter_chain_strings() {
    let chain =
        options::parse_filter_chain("x86:start=16--delta=dist=3 lzma2:preset=1", false).unwrap();
    let types: Vec<_> = chain.iter().map(|filter| filter.filter_type).collect();
    assert_eq!(
        types,
        [
            options::FilterType::X86,
            options::FilterType::Delta,
            options::FilterType::Lzma2
        ]
    );
    assert!(matches!(
        &chain[0].options,
        Some(options::FilterOptions::Bcj(bcj)) if bcj.start_offset == 16
    ));
    assert!(matches!(
        &chain[1].options,
        Some(options::FilterOptions::Delta(delta)) if delta.distance == 3
    ));
    let preset =
        options::LzmaOptions::from(&Lzma1Options::from_preset(Compression::Level1).unwrap());
    assert!(matches!(
        &chain[2].options,
        Some(options::FilterOptions::Lzma(lzma))
            if lzma.dict_size == preset.dict_size && lzma.nice_len == preset.nice_len
    ));

    let chain = options::parse_filter_chain("9e", false).unwrap();
    let preset =
        options::LzmaOptions::from(&Lzma1Options::from_preset(Compression::Extreme(9)).unwrap());
    assert!(matches!(
        &chain[..],
        [options::FilterConfig {
            filter_type: options::FilterType::Lzma2,
            options: Some(options::FilterOptions::Lzma(lzma)),
        }] if lzma.dict_size == preset.dict_size && lzma.depth == preset.depth
    ));
}

/// Test that errors in filter chain strings are reported with liblzma's message and the
/// position of the error, and that LZMA1 is accepted only with all filters allowed.
#[test]
fn parse_filter_chain_errors() {
    let err = options::parse_filter_chain("lzma2:foo=1", false).unwrap_err();
    assert_eq!(err.message, "Unknown option name");
    assert_eq!(err.position, 6);
    assert_eq!(err.to_string(), "Unknown option name");

    let err = options::parse_filter_chain("lzma1", false).unwrap_err();
    assert_eq!(err.message, "This filter cannot be used in the .xz format");
    assert_eq!(err.position, 0);

    let chain = options::parse_filter_chain("lzma1:lc=1", true).unwrap();
    assert!(matches!(
        &chain[..],
        [options::FilterConfig {
            filter_type: options::FilterType::Lzma1,
            options: Some(options::FilterOptions::Lzma(lzma)),
        }] if lzma.lc == 1
    ));
}

/// Test that the filters of the encoder are listed with their options like
/// `xz --filters-help` lists them.
#[test]
fn encoder_filters_help_lists_filters() {
    let help = options::encoder_filters_help().unwrap();
    let lines: Vec<_> = help.lines().collect();
    assert!(lines[0].starts_with("lzma2:preset=<0-9[e]>,dict=<4KiB-1536MiB>,"));
    assert!(lines.contains(&"x86:start=<0-4294967295>"));
    assert_eq!(lines.last(), Some(&"delta:dist=<1-256>"));
}

/// Test that the multi-threaded encoder reports the Stream Header it has encoded before it
/// has returned it, and that its progress is its totals once encoding has finished.
#[test]
fn multithreaded_encoder_progress() {
    let options = Options {
        level: Compression::Level1,
        check: IntegrityCheck::Crc32,
        threads: 2,
        ..Default::default()
    };
    let mut encoder = Encoder::new_mt(options, Stream::default()).unwrap();
    assert_eq!((encoder.total_in(), encoder.total_out()), (0, 0));
    assert_eq!(encoder.progress(), (0, crate::stream::HEADER_SIZE as u64));

    let compressed = encode_all(&mut encoder, TEST_DATA);
    assert!(encoder.is_finished());
    assert_eq!(
        encoder.progress(),
        (TEST_DATA.len() as u64, compressed.len() as u64)
    );
}

/// Test that the progress of the single-threaded encoder is its totals.
#[test]
fn encoder_progress_of_single_threaded_encoder_is_totals() {
    let mut encoder = Stream::default()
        .easy_encoder(Compression::Level1, IntegrityCheck::Crc32)
        .unwrap();
    let mut output = vec![0u8; 4096];
    encoder
        .process(TEST_DATA, &mut output, Action::Run)
        .unwrap();
    assert_eq!(
        encoder.progress(),
        (TEST_DATA.len() as u64, encoder.total_out())
    );
}
