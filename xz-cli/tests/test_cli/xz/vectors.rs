use crate::add_test;
#[cfg(unix)]
use crate::common::BinaryType;
use crate::common::{Fixture, Vector};

const HELLO_WORLD: &[u8] = b"Hello\nWorld!\n";
const LOREM_PREFIX: &[u8] = b"Lorem ipsum dolor sit amet, cons";
const TIFF_PREFIX: &[u8] = b"II*\0";
const ARM64_PREFIX: &[u8] = b"\x00\x00\x00\x94\xff\xff\xff\x97";

// Test good `.xz` vectors with exact known output.
add_test!(good_xz_vectors_decode_expected_output, async {
    let exact_vectors = vec![
        Vector::bundled("good-0-empty.xz"),
        Vector::bundled("good-0pad-empty.xz"),
        Vector::bundled("good-0cat-empty.xz"),
        Vector::bundled("good-0catpad-empty.xz"),
        Vector::bundled("good-1-check-none.xz"),
        Vector::bundled("good-1-check-crc32.xz"),
        Vector::bundled("good-1-check-crc64.xz"),
        Vector::bundled("good-1-check-sha256.xz"),
        Vector::bundled("good-2-lzma2.xz"),
        Vector::bundled("good-1-block_header-1.xz"),
        Vector::bundled("good-1-block_header-2.xz"),
        Vector::bundled("good-1-block_header-3.xz"),
        Vector::bundled("good-1-empty-bcj-lzma2.xz"),
        Vector::bundled("good-1-lzma2-5.xz"),
    ];
    let expected_output = vec![
        b"".as_slice(),
        b"".as_slice(),
        b"".as_slice(),
        b"".as_slice(),
        HELLO_WORLD,
        HELLO_WORLD,
        HELLO_WORLD,
        HELLO_WORLD,
        HELLO_WORLD,
        HELLO_WORLD,
        HELLO_WORLD,
        HELLO_WORLD,
        b"".as_slice(),
        b"".as_slice(),
    ];

    let mut fixture = Fixture::with_vectors(&exact_vectors);

    for (vector, expected_output) in exact_vectors.iter().zip(expected_output.iter()) {
        let vector_path = fixture.path(vector.name());
        let output = fixture.run_cargo("xz", &["-d", "-c", &vector_path]).await;
        assert!(
            output.status.success(),
            "expected success for {}: {}",
            vector.name(),
            output.stderr
        );
        assert_eq!(
            output.stdout_raw.as_slice(),
            *expected_output,
            "unexpected stdout for {}",
            vector.name(),
        );
    }
});

// Test complex `.xz` vectors that exercise filter chains and larger outputs.
add_test!(good_xz_vectors_decode_complex_payloads, async {
    let lorem_vectors = [
        Vector::bundled("good-1-3delta-lzma2.xz"),
        Vector::bundled("good-1-lzma2-1.xz"),
        Vector::bundled("good-1-lzma2-2.xz"),
        Vector::bundled("good-1-lzma2-3.xz"),
        Vector::bundled("good-1-lzma2-4.xz"),
    ];

    let mut fixture = Fixture::with_vectors(&lorem_vectors);

    let mut lorem_reference: Option<Vec<u8>> = None;
    for vector in &lorem_vectors {
        let vector_path = fixture.path(vector.name());
        let output = fixture.run_cargo("xz", &["-d", "-c", &vector_path]).await;
        assert!(
            output.status.success(),
            "expected success for {}: {}",
            vector.name(),
            output.stderr
        );
        assert_eq!(
            output.stdout_raw.len(),
            457,
            "unexpected stdout length for {}",
            vector.name(),
        );
        assert!(
            output.stdout_raw.starts_with(LOREM_PREFIX),
            "unexpected prefix for {}",
            vector.name(),
        );
        if let Some(reference) = &lorem_reference {
            assert_eq!(
                &output.stdout_raw,
                reference,
                "expected identical output for {}",
                vector.name(),
            );
        } else {
            lorem_reference = Some(output.stdout_raw);
        }
    }

    let arm64_vectors = [
        Vector::bundled("good-1-arm64-lzma2-1.xz"),
        Vector::bundled("good-1-arm64-lzma2-2.xz"),
    ];
    let mut arm64_reference: Option<Vec<u8>> = None;
    for vector in &arm64_vectors {
        let vector_path = vector.source_path();
        let vector_path = vector_path.to_string_lossy().into_owned();
        let output = fixture.run_cargo("xz", &["-d", "-c", &vector_path]).await;
        assert!(
            output.status.success(),
            "expected success for {}: {}",
            vector.name(),
            output.stderr
        );
        assert_eq!(
            output.stdout_raw.len(),
            8576,
            "unexpected stdout length for {}",
            vector.name(),
        );
        assert!(
            output.stdout_raw.starts_with(ARM64_PREFIX),
            "unexpected prefix for {}",
            vector.name(),
        );
        if let Some(reference) = &arm64_reference {
            assert_eq!(
                &output.stdout_raw,
                reference,
                "expected identical output for {}",
                vector.name(),
            );
        } else {
            arm64_reference = Some(output.stdout_raw);
        }
    }

    let tiff_vector = Vector::bundled("good-1-delta-lzma2.tiff.xz");
    let vector_path = tiff_vector.source_path();
    let vector_path = vector_path.to_string_lossy().into_owned();
    let output = fixture.run_cargo("xz", &["-d", "-c", &vector_path]).await;
    assert!(
        output.status.success(),
        "expected success for good-1-delta-lzma2.tiff.xz: {}",
        output.stderr,
    );
    assert_eq!(output.stdout_raw.len(), 929_138);
    assert!(output.stdout_raw.starts_with(TIFF_PREFIX));
});

// Test corrupt `.xz` vectors are rejected during integrity checks.
add_test!(bad_xz_vectors_are_rejected, async {
    let bad_vectors = [
        Vector::bundled("bad-0-backward_size.xz"),
        Vector::bundled("bad-0-empty-truncated.xz"),
        Vector::bundled("bad-0-footer_magic.xz"),
        Vector::bundled("bad-0-header_magic.xz"),
        Vector::bundled("bad-0-index-1.xz"),
        Vector::bundled("bad-0-nonempty_index.xz"),
        Vector::bundled("bad-0cat-alone.xz"),
        Vector::bundled("bad-0cat-header_magic.xz"),
        Vector::bundled("bad-0catpad-empty.xz"),
        Vector::bundled("bad-0pad-empty.xz"),
        Vector::bundled("bad-1-block_header-1.xz"),
        Vector::bundled("bad-1-block_header-2.xz"),
        Vector::bundled("bad-1-block_header-3.xz"),
        Vector::bundled("bad-1-block_header-4.xz"),
        Vector::bundled("bad-1-block_header-5.xz"),
        Vector::bundled("bad-1-block_header-6.xz"),
        Vector::bundled("bad-1-check-crc32-2.xz"),
        Vector::bundled("bad-1-check-crc32.xz"),
        Vector::bundled("bad-1-check-crc64.xz"),
        Vector::bundled("bad-1-check-sha256.xz"),
        Vector::bundled("bad-1-index-huge-uncomp.xz"),
        Vector::bundled("bad-1-lzma2-1.xz"),
        Vector::bundled("bad-1-lzma2-10.xz"),
        Vector::bundled("bad-1-lzma2-11.xz"),
        Vector::bundled("bad-1-lzma2-2.xz"),
        Vector::bundled("bad-1-lzma2-3.xz"),
        Vector::bundled("bad-1-lzma2-4.xz"),
        Vector::bundled("bad-1-lzma2-5.xz"),
        Vector::bundled("bad-1-lzma2-6.xz"),
        Vector::bundled("bad-1-lzma2-7.xz"),
        Vector::bundled("bad-1-lzma2-8.xz"),
        Vector::bundled("bad-1-lzma2-9.xz"),
        Vector::bundled("bad-1-stream_flags-1.xz"),
        Vector::bundled("bad-1-stream_flags-2.xz"),
        Vector::bundled("bad-1-stream_flags-3.xz"),
        Vector::bundled("bad-1-vli-1.xz"),
        Vector::bundled("bad-1-vli-2.xz"),
        Vector::bundled("bad-2-compressed_data_padding.xz"),
        Vector::bundled("bad-2-index-1.xz"),
        Vector::bundled("bad-2-index-2.xz"),
        Vector::bundled("bad-2-index-3.xz"),
        Vector::bundled("bad-2-index-4.xz"),
        Vector::bundled("bad-2-index-5.xz"),
        Vector::bundled("bad-3-index-uncomp-overflow.xz"),
    ];

    let mut fixture = Fixture::with_vectors(&bad_vectors);

    for vector in &bad_vectors {
        let vector_path = fixture.path(vector.name());
        let output = fixture.run_cargo("xz", &["-t", &vector_path]).await;
        assert!(
            !output.status.success(),
            "expected rejection for {}",
            vector.name()
        );
        assert!(
            !output.stderr.is_empty(),
            "expected diagnostics for {}",
            vector.name()
        );
    }
});

// The Indexes of the test files added in XZ Utils 5.8.4 are rejected like upstream, after
// the data before them has been written, whether decompressing, testing or listing.
add_test!(bad_index_vectors_are_rejected_like_upstream, async {
    let cases: [(&str, &[&str], &str); 5] = [
        ("bad-0-index-1.xz", &["-dc"], ""),
        ("bad-0-index-1.xz", &["-t"], ""),
        ("bad-0-index-1.xz", &["-l"], ""),
        ("bad-1-index-huge-uncomp.xz", &["-dc"], "Hello\nWorld!\n"),
        ("bad-1-index-huge-uncomp.xz", &["-t"], ""),
    ];

    for (name, options, stdout) in cases {
        let vector = Vector::bundled(name);
        let mut fixture = Fixture::with_vector(&vector);
        let path = fixture.path(name);
        let args = [options, &[path.as_str()]].concat();
        let output = fixture
            .run_cargo_like_upstream_with_env("xz", &args, b"", &[("LC_ALL", "C")])
            .await;
        assert_eq!(output.status.code(), Some(1), "{name} {options:?}");
        assert_eq!(output.stdout, stdout, "{name} {options:?}");
        assert_eq!(
            output.stderr,
            format!("xz: {path}: Compressed data is corrupt\n"),
            "{name} {options:?}"
        );
    }
});

// Test `xz -l` rejects the index uncompressed-size overflow vector.
add_test!(bad_xz_index_uncomp_overflow_rejected_in_list_mode, async {
    let vector = Vector::bundled("bad-3-index-uncomp-overflow.xz");
    let mut fixture = Fixture::with_vector(&vector);
    let vector_path = fixture.path(vector.name());
    let output = fixture.run_cargo("xz", &["-l", &vector_path]).await;
    assert!(!output.status.success());
    assert!(!output.stderr.is_empty());
});

// Test unsupported `.xz` vectors that must fail cleanly.
add_test!(unsupported_xz_vectors_fail_cleanly, async {
    let rejected_vectors = [
        Vector::bundled("unsupported-block_header.xz"),
        Vector::bundled("unsupported-filter_flags-1.xz"),
        Vector::bundled("unsupported-filter_flags-2.xz"),
        Vector::bundled("unsupported-filter_flags-3.xz"),
    ];

    let mut fixture = Fixture::with_vectors(&rejected_vectors);

    for vector in &rejected_vectors {
        let vector_path = vector.source_path();
        let vector_path = vector_path.to_string_lossy().into_owned();
        let output = fixture.run_cargo("xz", &["-t", &vector_path]).await;
        assert_eq!(
            output.status.code(),
            Some(1),
            "expected exit code 1 for {}",
            vector.name(),
        );
        assert!(
            output.stderr.contains("Unsupported"),
            "expected unsupported diagnostic for {}: {}",
            vector.name(),
            output.stderr,
        );
    }
});

// Test unsupported integrity check `.xz` vectors warn with exit code 2.
add_test!(unsupported_xz_integrity_check_warns, async {
    let vector = Vector::bundled("unsupported-check.xz");
    let mut fixture = Fixture::with_vector(&vector);
    let vector_path = fixture.path(vector.name());
    let output = fixture.run_cargo("xz", &["-d", "-c", &vector_path]).await;
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout_raw.as_slice(), HELLO_WORLD);
    assert!(
        output
            .stderr
            .contains("Unsupported type of integrity check"),
        "expected unsupported integrity check warning: {}",
        output.stderr,
    );
});

// Test `-qQ` suppresses unsupported-check warning while decoding successfully.
add_test!(
    unsupported_xz_integrity_check_q_q_succeeds_without_warning,
    async {
        let vector = Vector::bundled("unsupported-check.xz");
        let mut fixture = Fixture::with_vector(&vector);
        let vector_path = fixture.path(vector.name());
        let output = fixture
            .run_cargo("xz", &["-d", "-c", "-qQ", &vector_path])
            .await;
        assert!(output.status.success());
        assert_eq!(output.stdout_raw.as_slice(), HELLO_WORLD);
        assert!(output.stderr.is_empty());
    }
);

// Test that `-Q` alone keeps the unsupported-check warning from affecting the exit status
// but still reports it, like upstream.
add_test!(unsupported_xz_integrity_check_no_warn_still_warns, async {
    let vector = Vector::bundled("unsupported-check.xz");
    let mut fixture = Fixture::with_vector(&vector);
    let vector_path = fixture.path(vector.name());
    let output = fixture
        .run_cargo("xz", &["-d", "-c", "-Q", &vector_path])
        .await;
    assert_eq!(output.status.code(), Some(0), "{}", output.stderr);
    assert_eq!(output.stdout_raw.as_slice(), HELLO_WORLD);
    assert!(
        output
            .stderr
            .contains("Unsupported type of integrity check"),
        "expected unsupported integrity check warning: {}",
        output.stderr,
    );
});

/// Warning that upstream `xz` reports for every Stream whose integrity check isn't supported.
const UNSUPPORTED_CHECK_WARNING: &str =
    "(stdin): Unsupported type of integrity check; not verifying file integrity";

// Test that `xz -dc` and `xz -t` warn about every concatenated Stream whose integrity check
// isn't supported, not only about the first Stream, like upstream.
add_test!(unsupported_check_warns_for_every_stream, async {
    let supported = Vector::bundled("good-1-check-crc32.xz");
    let unsupported = Vector::bundled("unsupported-check.xz");
    let cases = [
        ([supported.data(), unsupported.data()].concat(), 1),
        ([unsupported.data(), supported.data()].concat(), 1),
        ([unsupported.data(), unsupported.data()].concat(), 2),
    ];
    let mut fixture = Fixture::with_vectors(&[]);

    for (input, warnings) in &cases {
        for args in [
            &["-dc"][..],
            &["-dc", "-T2"],
            &["-dc", "--format=xz", "-T2"],
            &["-t"],
        ] {
            let output = fixture.run_cargo_like_upstream("xz", args, input).await;
            assert_eq!(output.status.code(), Some(2), "{args:?}: {}", output.stderr);
            assert_eq!(
                output.stderr.matches(UNSUPPORTED_CHECK_WARNING).count(),
                *warnings,
                "{args:?}: {}",
                output.stderr,
            );
            if args[0] == "-dc" {
                assert_eq!(output.stdout_raw, HELLO_WORLD.repeat(2), "{args:?}");
            }
        }
    }
});

// Test that the warning about a Stream whose integrity check isn't supported is still
// reported, before the error, when a later Stream is corrupt, like upstream.
add_test!(unsupported_check_warning_precedes_later_error, async {
    let unsupported = Vector::bundled("unsupported-check.xz");
    let corrupt = Vector::bundled("bad-1-check-crc32.xz");
    let input = [unsupported.data(), corrupt.data()].concat();
    let expected_stderr =
        format!("xz: {UNSUPPORTED_CHECK_WARNING}\nxz: (stdin): Compressed data is corrupt\n");
    let mut fixture = Fixture::with_vectors(&[]);

    for args in [
        &["-dc"][..],
        &["-dc", "-T2"],
        &["-dc", "--format=xz", "-T2"],
        &["-t"],
    ] {
        let output = fixture.run_cargo_like_upstream("xz", args, &input).await;
        assert_eq!(output.status.code(), Some(1), "{args:?}: {}", output.stderr);
        assert_eq!(output.stderr, expected_stderr, "{args:?}");
    }
});

// Test that the warning about a Stream whose integrity check isn't supported is printed as
// soon as its Stream Header is reached, like upstream: after the data of the files before,
// but before the data decompressed after it, with stdout and stderr going to the same pipe.
// Like upstream, the data of the Streams before it in the same file, which is small enough,
// is still buffered then.
#[cfg(unix)]
add_test!(unsupported_check_warning_precedes_later_output, async {
    let supported = Vector::bundled("good-1-check-crc32.xz");
    let unsupported = Vector::bundled("unsupported-check.xz");
    let corrupt = Vector::bundled("bad-1-check-crc32.xz");
    let mut fixture = Fixture::with_vectors(&[
        Vector::bundled(supported.name()),
        Vector::bundled(unsupported.name()),
    ]);
    // The shell runs `xz` by its path, which prefixes its messages.
    let xz = BinaryType::cargo("xz").get_path();
    let warning = format!("{xz}: {UNSUPPORTED_CHECK_WARNING}\n");
    let hello = std::str::from_utf8(HELLO_WORLD).unwrap();
    let cases = [
        (
            [supported.data(), unsupported.data()].concat(),
            format!("{warning}{hello}{hello}"),
        ),
        (
            [unsupported.data(), supported.data()].concat(),
            format!("{warning}{hello}{hello}"),
        ),
        (
            [unsupported.data(), corrupt.data()].concat(),
            format!("{warning}{hello}{hello}{xz}: (stdin): Compressed data is corrupt\n"),
        ),
    ];

    for (input, expected) in &cases {
        for threads in ["-T1", "-T2"] {
            let script = format!("exec \"$0\" -dc {threads} 2>&1");
            let output = fixture
                .run_with_stdin_raw(BinaryType::system("sh"), &["-c", &script, &xz], input)
                .await;
            assert_eq!(output.stdout, *expected, "{threads}");
        }
    }

    let files = [
        fixture.path(supported.name()),
        fixture.path(unsupported.name()),
    ];
    let script = "exec \"$0\" -dc -T1 \"$@\" 2>&1";
    let output = fixture
        .run_with_stdin_raw(
            BinaryType::system("sh"),
            &["-c", script, &xz, &files[0], &files[1]],
            b"",
        )
        .await;
    assert_eq!(
        output.stdout,
        format!(
            "{hello}{xz}: {}: Unsupported type of integrity check; not verifying file \
             integrity\n{hello}",
            files[1]
        )
    );
});

// Test that failing to print the warning about a Stream whose integrity check isn't
// supported doesn't stop processing the files, but makes the exit status an error like
// upstream. Writing to stderr fails because it is a file larger than the file size limit.
#[cfg(unix)]
add_test!(unsupported_check_warning_print_failure_is_an_error, async {
    let supported = Vector::bundled("good-1-check-crc32.xz");
    let unsupported = Vector::bundled("unsupported-check.xz");
    let mut fixture = Fixture::with_vectors(&[
        Vector::bundled(unsupported.name()),
        Vector::bundled(supported.name()),
    ]);
    let stderr_path = fixture.path("stderr");
    std::fs::write(&stderr_path, [0; 2048]).unwrap();
    let xz = BinaryType::cargo("xz").get_path();
    let script = "err=$1; shift; trap '' XFSZ; ulimit -f 1; exec \"$0\" -dk \"$@\" 2>>\"$err\"";

    for no_warn in [None, Some("-Q")] {
        let mut args = vec!["-c", script, &xz, &stderr_path];
        args.extend(no_warn);
        let files = [
            fixture.path(unsupported.name()),
            fixture.path(supported.name()),
        ];
        args.extend(files.iter().map(String::as_str));
        let output = fixture
            .run_with_stdin_raw(BinaryType::system("sh"), &args, b"")
            .await;
        assert_eq!(output.status.code(), Some(1), "{no_warn:?}");
        for name in ["unsupported-check", "good-1-check-crc32"] {
            assert!(fixture.file_exists(name), "{name} {no_warn:?}");
            fixture.remove_file(name);
        }
    }
});

// Test that `--single-stream` warns only about the first Stream and that `--ignore-check`
// doesn't warn at all, like upstream.
add_test!(unsupported_check_warning_follows_decoded_streams, async {
    let supported = Vector::bundled("good-1-check-crc32.xz");
    let unsupported = Vector::bundled("unsupported-check.xz");
    let mut fixture = Fixture::with_vectors(&[]);

    let input = [supported.data(), unsupported.data()].concat();
    let output = fixture
        .run_cargo_like_upstream("xz", &["-dc", "--single-stream"], &input)
        .await;
    assert_eq!(output.status.code(), Some(0), "{}", output.stderr);
    assert_eq!(output.stdout_raw.as_slice(), HELLO_WORLD);

    let input = [unsupported.data(), unsupported.data()].concat();
    let output = fixture
        .run_cargo_like_upstream("xz", &["-dc", "--single-stream"], &input)
        .await;
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        output.stderr.matches(UNSUPPORTED_CHECK_WARNING).count(),
        1,
        "{}",
        output.stderr,
    );

    let output = fixture
        .run_cargo_like_upstream("xz", &["-dc", "--ignore-check"], &input)
        .await;
    assert_eq!(output.status.code(), Some(0), "{}", output.stderr);
    assert!(output.stderr.is_empty(), "{}", output.stderr);
    assert_eq!(output.stdout_raw, HELLO_WORLD.repeat(2));
});

// Test bad `.lzma` vectors are rejected by `xz -dc`.
add_test!(bad_lzma_vectors_are_rejected_by_xz, async {
    let bad_vectors = [
        Vector::bundled("bad-unknown_size-without_eopm.lzma"),
        Vector::bundled("bad-too_big_size-with_eopm.lzma"),
        Vector::bundled("bad-too_small_size-without_eopm-1.lzma"),
        Vector::bundled("bad-too_small_size-without_eopm-2.lzma"),
        Vector::bundled("bad-too_small_size-without_eopm-3.lzma"),
    ];

    let mut fixture = Fixture::with_vectors(&bad_vectors);

    for vector in &bad_vectors {
        let vector_path = fixture.path(vector.name());
        let output = fixture.run_cargo("xz", &["-d", "-c", &vector_path]).await;
        assert!(!output.status.success());
        assert!(!output.stderr.is_empty());
    }
});

// Test core `.lz` vectors that `xz` auto-detects and decodes successfully.
add_test!(good_lzip_vectors_decode_expected_output, async {
    let good_vectors = [
        Vector::bundled("good-1-v0.lz"),
        Vector::bundled("good-1-v1.lz"),
        Vector::bundled("good-2-v0-v1.lz"),
        Vector::bundled("good-2-v1-v0.lz"),
        Vector::bundled("good-2-v1-v1.lz"),
    ];

    let mut fixture = Fixture::with_vectors(&good_vectors);

    for vector in &good_vectors {
        let vector_path = fixture.path(vector.name());
        let output = fixture.run_cargo("xz", &["-d", "-c", &vector_path]).await;
        assert!(
            output.status.success(),
            "expected success for {}: {}",
            vector.name(),
            output.stderr
        );
        assert_eq!(output.stdout_raw.as_slice(), HELLO_WORLD);
    }
});

// Test `.lz` v0 with trailing bytes must still decode.
add_test!(lzip_v0_trailing_bytes_are_ignored, async {
    let vector = Vector::bundled("good-1-v0-trailing-1.lz");
    let mut fixture = Fixture::with_vector(&vector);
    let vector_path = fixture.path(vector.name());

    let output = fixture.run_cargo("xz", &["-d", "-c", &vector_path]).await;
    assert!(output.status.success());
    assert_eq!(output.stdout_raw.as_slice(), HELLO_WORLD);
});

// Test corrupt and unsupported `.lz` vectors are rejected.
add_test!(bad_and_unsupported_lzip_vectors_are_rejected, async {
    let rejected_vectors = [
        Vector::bundled("bad-1-v0-uncomp-size.lz"),
        Vector::bundled("bad-1-v1-crc32.lz"),
        Vector::bundled("bad-1-v1-dict-1.lz"),
        Vector::bundled("bad-1-v1-dict-2.lz"),
        Vector::bundled("bad-1-v1-magic-1.lz"),
        Vector::bundled("bad-1-v1-magic-2.lz"),
        Vector::bundled("bad-1-v1-member-size.lz"),
        Vector::bundled("bad-1-v1-trailing-magic.lz"),
        Vector::bundled("bad-1-v1-uncomp-size.lz"),
        Vector::bundled("unsupported-1-v234.lz"),
    ];

    let mut fixture = Fixture::with_vectors(&rejected_vectors);

    for vector in &rejected_vectors {
        let vector_path = fixture.path(vector.name());
        let output = fixture.run_cargo("xz", &["-t", &vector_path]).await;
        assert!(
            !output.status.success(),
            "expected rejection for {}",
            vector.name()
        );
        assert!(
            !output.stderr.is_empty(),
            "expected diagnostics for {}",
            vector.name()
        );
    }
});

// Test `xz -d` auto-decodes upstream `.lz` lzip files.
add_test!(lzip_lz_format_via_xz, async {
    const EXPECTED: &[u8] = b"Hello\nWorld!\n";

    let vector = Vector::bundled("good-1-v1.lz");
    let mut fixture = Fixture::with_vector(&vector);
    let lz_path = fixture.path(vector.name());

    let output = fixture
        .run_cargo("xz", &["-d", "--suffix=.lz", &lz_path])
        .await;
    assert!(output.status.success());
    fixture.assert_files(&["good-1-v1"], &[EXPECTED]);
});
