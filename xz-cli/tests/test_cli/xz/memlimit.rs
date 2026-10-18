use crate::add_test;
use crate::common::{generated_text, BinaryType, Fixture, Output, Vector};

/// Warning about the dictionary size of `-9` adjusted to `--memlimit-compress=50MiB`.
const ADJUSTED_LZMA2_50_MIB: &str = "xz: Adjusted LZMA2 dictionary size from 64 MiB to 4 MiB to \
                                     not exceed the memory usage limit of 50 MiB\n";

/// Warning about switching from the multi-threaded encoder to the single-threaded one to meet
/// `--memlimit-compress=50MiB`.
const SINGLE_THREADED_50_MIB: &str = "xz: Switching to single-threaded mode to not exceed the \
                                      memory usage limit of 50 MiB\n";

/// Returns whether `-T0` and `-T4` select more than one thread on this host.
///
/// Our `xz` caps the number of threads to the CPUs left after reserving some for the system,
/// so on hosts with at most two CPUs it uses the single-threaded encoder. Upstream uses the
/// multi-threaded encoder there, which needs more memory and reports switching to
/// single-threaded mode, so the diagnostics can only be compared with upstream on larger
/// hosts.
fn uses_multiple_threads() -> bool {
    std::thread::available_parallelism().is_ok_and(|cpus| cpus.get() > 2)
}

/// Runs our `xz` with `args` and `stdin`, also comparing the result with upstream if this
/// host makes our `xz` select the same encoder as upstream (see [`uses_multiple_threads`]).
async fn run_xz_like_upstream_if_multithreaded(
    fixture: &mut Fixture,
    args: &[&str],
    stdin: &[u8],
) -> Output {
    if uses_multiple_threads() {
        fixture.run_cargo_like_upstream("xz", args, stdin).await
    } else {
        fixture
            .run_with_stdin_raw(BinaryType::cargo("xz"), args, stdin)
            .await
    }
}

// Test that `--no-adjust` makes compression fail before reading any input if the memory usage
// limit cannot be met without changing the compressed output, like upstream.
add_test!(no_adjust_fails_if_limit_is_too_low, async {
    let mut fixture = Fixture::with_file("input", b"");

    let output = run_xz_like_upstream_if_multithreaded(
        &mut fixture,
        &[
            "--no-adjust",
            "-T4",
            "--memlimit-compress=10MiB",
            "-9",
            "-c",
        ],
        &generated_text(),
    )
    .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw.is_empty());
    // The multi-threaded encoder with one thread needs more memory than the single-threaded
    // one.
    let required = if uses_multiple_threads() { 1250 } else { 674 };
    assert_eq!(
        output.stderr,
        format!(
            "xz: Memory usage limit is too low for the given filter setup.\n\
             xz: {required} MiB of memory is required. The limit is 10 MiB.\n"
        )
    );

    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &[
                "-T1",
                "--no-adjust",
                "-9",
                "--memlimit-compress=50MiB",
                "-c",
            ],
            &generated_text(),
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        "xz: Memory usage limit is too low for the given filter setup.\n\
         xz: 674 MiB of memory is required. The limit is 50 MiB.\n"
    );
});

// Test that the settings are checked before any file is processed, so no output file is
// created.
add_test!(too_low_limit_fails_before_processing_files, async {
    const FILE_NAME: &str = "input.txt";

    let data = generated_text();
    let mut fixture = Fixture::with_file(FILE_NAME, &data);
    let file_path = fixture.path(FILE_NAME);

    let output = fixture
        .run_cargo("xz", &["-T1", "-9", "--memlimit-compress=1MiB", &file_path])
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        "xz: Memory usage limit is too low for the given filter setup.\n\
         xz: 13 MiB of memory is required. The limit is 1 MiB.\n"
    );
    assert!(!fixture.file_exists(&format!("{FILE_NAME}.xz")));
    fixture.assert_files(&[FILE_NAME], &[&data]);
});

// Test that a limit below one MiB is shown in bytes like upstream.
add_test!(limit_below_one_mib_is_shown_in_bytes, async {
    let mut fixture = Fixture::with_file("input", b"");

    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &["-T1", "-0", "--memlimit-compress=1000", "-c"],
            b"data",
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        "xz: Memory usage limit is too low for the given filter setup.\n\
         xz: 3 MiB of memory is required. The limit is 1000 B.\n"
    );
});

// Test that the LZMA2 dictionary size is reduced to meet the limit like upstream, producing
// the same output as the reduced dictionary size given explicitly.
add_test!(dictionary_size_is_adjusted_to_limit, async {
    let data = generated_text();
    let mut fixture = Fixture::with_file("input", b"");

    let adjusted = run_xz_like_upstream_if_multithreaded(
        &mut fixture,
        &["-9", "--memlimit-compress=50MiB", "-c"],
        &data,
    )
    .await;
    assert!(adjusted.status.success(), "{}", adjusted.stderr);
    let switched = if uses_multiple_threads() {
        SINGLE_THREADED_50_MIB
    } else {
        ""
    };
    assert_eq!(
        adjusted.stderr,
        format!("{switched}{ADJUSTED_LZMA2_50_MIB}")
    );

    let single_threaded = fixture
        .run_cargo_like_upstream("xz", &["-T1", "-9", "-M", "50MiB", "-c"], &data)
        .await;
    assert!(
        single_threaded.status.success(),
        "{}",
        single_threaded.stderr
    );
    assert_eq!(single_threaded.stderr, ADJUSTED_LZMA2_50_MIB);
    assert!(single_threaded.stdout_raw == adjusted.stdout_raw);

    let explicit = fixture
        .run_with_stdin_raw(
            BinaryType::cargo("xz"),
            &["-T1", "--lzma2=preset=9,dict=4MiB", "-c"],
            &data,
        )
        .await;
    assert!(explicit.status.success(), "{}", explicit.stderr);
    assert!(explicit.stdout_raw == adjusted.stdout_raw);

    let decompressed = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-dc"], &adjusted.stdout_raw)
        .await;
    assert!(decompressed.stdout_raw == data);
});

// Test that `--quiet` suppresses the warnings about adjusting the settings, which don't affect
// the exit status either way.
add_test!(quiet_suppresses_adjustment_warnings, async {
    let mut fixture = Fixture::with_file("input", b"");

    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &["-q", "-9", "--memlimit-compress=50MiB", "-c"],
            b"data",
        )
        .await;
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
});

/// Compresses `data` with our `xz` and `args`.
async fn compress_with(fixture: &mut Fixture, args: &[&str], data: &[u8]) -> Vec<u8> {
    let output = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), args, data)
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    output.stdout_raw
}

// Test that reaching the memory usage limit for decompression is reported with the memory
// that is required, like upstream.
add_test!(decompression_limit_reports_required_memory, async {
    let mut fixture = Fixture::with_file("input", b"");
    let compressed = compress_with(&mut fixture, &["--format=lzma", "-9", "-c"], b"data").await;

    for (args, limit) in [
        (&["-dc", "--memlimit-decompress=1KiB"][..], "1024 B"),
        (&["-dc", "--format=lzma", "--memlimit=3000KiB"], "3 MiB"),
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", args, &compressed)
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout_raw.is_empty(), "{args:?}");
        assert_eq!(
            output.stderr,
            format!(
                "xz: (stdin): Memory usage limit reached\n\
                 xz: 65 MiB of memory is required. The limit is {limit}.\n"
            ),
            "{args:?}"
        );
    }
});

// Test that the multi-threaded decoder fails at the memory usage limit for decompression
// instead of only using fewer threads, like upstream.
add_test!(multi_threaded_decompression_enforces_limit, async {
    let mut fixture = Fixture::with_file("input", b"");
    let compressed = compress_with(&mut fixture, &["-T1", "-c"], b"data").await;

    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &["-dc", "--format=xz", "-T2", "--memlimit-decompress=1KiB"],
            &compressed,
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw.is_empty());
    // The multi-threaded decoder reports only the memory it used before failing.
    assert_eq!(
        output.stderr,
        "xz: (stdin): Memory usage limit reached\n\
         xz: 1 MiB of memory is required. The limit is 1024 B.\n"
    );

    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &["-dc", "--format=xz", "-T2", "--memlimit-decompress=10MiB"],
            &compressed,
        )
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(output.stdout_raw, b"data");
});

// Test that automatic format detection decodes `.xz` input with the multi-threaded decoder,
// like upstream, which reports only the memory it used before failing, whatever the number
// of threads and the limit for multi-threaded decompression are.
add_test!(auto_format_decodes_xz_with_multi_threaded_decoder, async {
    let mut fixture = Fixture::with_file("input", b"");

    for level in ["-1", "-6", "-9"] {
        let compressed = compress_with(&mut fixture, &["-T1", level, "-c"], b"data").await;

        for (args, limit) in [
            (&["-M1"][..], "1 B"),
            (&["--memlimit-decompress=1MiB"], "1 MiB"),
            (&["-T1", "--memlimit=1KiB"], "1024 B"),
            (&["-T+1", "-M1"], "1 B"),
            (&["-T2", "-M1"], "1 B"),
            (&["-T2", "--memlimit-mt-decompress=1KiB", "-M1"], "1 B"),
            (&["-T1", "--single-stream", "-M1"], "1 B"),
            (&["-T2", "-vv", "-M1"], "1 B"),
        ] {
            let args = [&["-dc"][..], args].concat();
            let output = fixture
                .run_cargo_like_upstream("xz", &args, &compressed)
                .await;
            assert_eq!(output.status.code(), Some(1), "{level} {args:?}");
            assert!(output.stdout_raw.is_empty(), "{level} {args:?}");
            assert_eq!(
                output.stderr,
                format!(
                    "xz: (stdin): Memory usage limit reached\n\
                     xz: 1 MiB of memory is required. The limit is {limit}.\n"
                ),
                "{level} {args:?}"
            );
        }
    }

    // The dictionary of `-6` needs 9 MiB, which only the hard limit has to allow.
    let compressed = compress_with(&mut fixture, &["-T1", "-6", "-c"], b"data").await;
    for args in [
        &["-dc", "-T2", "--memlimit-mt-decompress=1KiB", "-M5MiB"][..],
        &["-dc", "-T1", "--memlimit-mt-decompress=1KiB", "-M5MiB"],
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", args, &compressed)
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            output.stderr,
            "xz: (stdin): Memory usage limit reached\n\
             xz: 1 MiB of memory is required. The limit is 5 MiB.\n",
            "{args:?}"
        );
    }
    for args in [
        &["-dc", "-T2", "--memlimit-mt-decompress=1KiB", "-M10MiB"][..],
        &["-dc", "-T2", "--memlimit-mt-decompress=1KiB"],
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", args, &compressed)
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout_raw, b"data", "{args:?}");
    }
});

// Test that automatic format detection decodes `.lzma` and `.lz` input with the decoder of
// the format, which reports the memory that the dictionary needs, whatever the number of
// threads is, like upstream. This guards the choice of the decoder of each detected format.
add_test!(
    auto_format_decodes_lzma_and_lzip_with_their_decoders,
    async {
        let mut fixture = Fixture::with_file("input", b"");
        let lzma = compress_with(&mut fixture, &["--format=lzma", "-9", "-c"], b"data").await;
        let lzip = Vector::bundled("good-2-v1-v1.lz");

        for (compressed, required) in [(&lzma[..], "65 MiB"), (lzip.data(), "1 MiB")] {
            for threads in ["-T1", "-T+1", "-T2"] {
                let args = ["-dc", threads, "--memlimit-mt-decompress=1KiB", "-M1"];
                let output = fixture
                    .run_cargo_like_upstream("xz", &args, compressed)
                    .await;
                assert_eq!(output.status.code(), Some(1), "{args:?}");
                assert_eq!(
                    output.stderr,
                    format!(
                        "xz: (stdin): Memory usage limit reached\n\
                         xz: {required} of memory is required. The limit is 1 B.\n"
                    ),
                    "{args:?}"
                );
            }
        }
    }
);

// Test that decompression has no memory usage limit by default, like upstream.
add_test!(decompression_has_no_limit_by_default, async {
    let mut fixture = Fixture::with_file("input", b"");
    let mut compressed = compress_with(&mut fixture, &["--format=lzma", "-0", "-c"], b"data").await;
    // Declare a 384 MiB dictionary, the smallest size above the 256 MiB default limit of
    // `xz-core` that the `.lzma` decoder accepts. The decoder needs to allocate (but not to
    // use) it to decode the data.
    compressed[1..5].copy_from_slice(&(384u32 << 20).to_le_bytes());

    let output = fixture
        .run_cargo_like_upstream("xz", &["-dc", "--format=lzma"], &compressed)
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(output.stdout_raw, b"data");
});

// Test that the memory usage limit for multi-threaded decompression only limits the number
// of threads, while `--memlimit` limits multi-threaded decompression too, like upstream.
add_test!(mt_decompression_limit_does_not_fail_decompression, async {
    let mut fixture = Fixture::with_file("input", b"");
    let compressed = compress_with(&mut fixture, &["-T1", "-c"], b"data").await;

    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &["-dc", "--format=xz", "-T2", "--memlimit-mt-decompress=1KiB"],
            &compressed,
        )
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(output.stdout_raw, b"data");

    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &[
                "-dc",
                "--format=xz",
                "-T2",
                "--memlimit-mt-decompress=1KiB",
                "--memlimit=1KiB",
            ],
            &compressed,
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw.is_empty());
});

// Test that the memory usage of the raw decoder is checked against the limit for
// decompression before any file is processed, like upstream.
add_test!(
    raw_decompression_limit_is_checked_before_processing_files,
    async {
        const FILE_NAME: &str = "input.raw";

        let data = generated_text();
        let mut fixture = Fixture::with_file("input", b"");
        let compressed = compress_with(
            &mut fixture,
            &["--format=raw", "--lzma1=preset=9", "-c"],
            &data,
        )
        .await;
        let mut fixture = Fixture::with_file(FILE_NAME, &compressed);
        let file_path = fixture.path(FILE_NAME);

        let output = fixture
            .run_cargo(
                "xz",
                &[
                    "-t",
                    "--format=raw",
                    "--lzma1=preset=9",
                    "--memlimit-decompress=1KiB",
                    &file_path,
                    &file_path,
                ],
            )
            .await;
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            output.stderr,
            "xz: Memory usage limit is too low for the given filter setup.\n\
         xz: 65 MiB of memory is required. The limit is 1024 B.\n"
        );

        let args = ["-dc", "--format=raw", "--lzma1=preset=9"];
        let output = fixture
            .run_cargo_like_upstream(
                "xz",
                &[&args[..], &["--memlimit=1KiB"]].concat(),
                &compressed,
            )
            .await;
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout_raw.is_empty());

        let output = fixture
            .run_cargo_like_upstream(
                "xz",
                &[&args[..], &["--memlimit=66MiB"]].concat(),
                &compressed,
            )
            .await;
        assert!(output.status.success(), "{}", output.stderr);
        assert!(output.stdout_raw == data);
    }
);

// Test that memory usage limits are accepted as a percentage of the physical memory, as
// `max`, and with every spelling of the multiplier suffixes that upstream accepts.
add_test!(limits_accept_upstream_syntax, async {
    let mut fixture = Fixture::with_file("input", b"");
    let data = generated_text();
    let compressed = compress_with(&mut fixture, &["-T1", "-6", "-c"], &data).await;

    for limit in [
        "30%",
        "100%",
        "max%",
        "max",
        "0",
        " 1G",
        "5Gi",
        "1GB",
        "1gB",
        "1048576kB",
        "1048576Ki",
        "1024Mi",
        "1024MiB",
    ] {
        for option in ["-M", "--memlimit", "--memlimit-compress"] {
            let output = fixture
                .run_cargo_like_upstream("xz", &["-T1", "-6", option, limit, "-c"], &data)
                .await;
            assert!(
                output.status.success(),
                "{option} {limit:?}: {}",
                output.stderr
            );
            assert!(
                output.stderr.is_empty(),
                "{option} {limit:?}: {}",
                output.stderr
            );
            assert!(output.stdout_raw == compressed, "{option} {limit:?}");
        }
        for option in ["--memlimit-decompress", "--memlimit-mt-decompress"] {
            let output = fixture
                .run_cargo_like_upstream("xz", &["-dc", option, limit], &compressed)
                .await;
            assert!(
                output.status.success(),
                "{option} {limit:?}: {}",
                output.stderr
            );
            assert!(output.stdout_raw == data, "{option} {limit:?}");
        }
    }
});

// Test that a limit given as a percentage of the physical memory takes effect: like
// upstream, a small percentage makes `-9e` reduce the dictionary size to the limit, which the
// warning reports in mebibytes.
add_test!(percentage_limit_adjusts_settings_like_upstream, async {
    let mut fixture = Fixture::with_file("input", b"");

    for option in ["-M", "--memlimit-compress"] {
        let output = fixture
            .run_cargo_like_upstream("xz", &["-T1", "-9e", option, "1%", "-c"], &generated_text())
            .await;
        assert!(output.status.success(), "{option}: {}", output.stderr);
    }
});

// Test that invalid memory usage limits and numbers of threads are reported like upstream,
// with the exit status 1, before anything is processed.
add_test!(invalid_limits_are_reported_like_upstream, async {
    const SUFFIXES: &str = "xz: Valid suffixes are 'KiB' (2^10), 'MiB' (2^20), and 'GiB' (2^30).\n";

    let mut fixture = Fixture::with_file("input", b"");
    let not_integer =
        |value: &str| format!("xz: {value}: Value is not a non-negative decimal integer\n");
    let out_of_range = |name: &str, max: &str| {
        format!("xz: Value of the option '{name}' must be in the range {max}\n")
    };

    for (args, expected) in [
        (&["-M", "bogus"][..], not_integer("bogus")),
        (&["-M", "-1"], not_integer("-1")),
        (&["--memlimit", ""], not_integer("")),
        (&["--memory=abc%"], not_integer("abc")),
        (
            &["-M", "5T"],
            format!("xz: T: Invalid multiplier suffix\n{SUFFIXES}"),
        ),
        (
            &["--memlimit-compress=5Kib"],
            format!("xz: Kib: Invalid multiplier suffix\n{SUFFIXES}"),
        ),
        (
            &["-M", "18446744073709551616"],
            out_of_range("memlimit", "[0, 18446744073709551615]"),
        ),
        (
            &["-M", "17179869184G"],
            out_of_range("memlimit", "[0, 18446744073709551615]"),
        ),
        (&["-M", "0%"], out_of_range("memlimit%", "[1, 100]")),
        (
            &["--memlimit-compress=7K%"],
            out_of_range("memlimit-compress%", "[1, 100]"),
        ),
        (
            &["--memlimit-decompress=101%"],
            out_of_range("memlimit-decompress%", "[1, 100]"),
        ),
        (
            &["--memlimit-mt-decompress=0%"],
            out_of_range("memlimit-mt-decompress%", "[1, 100]"),
        ),
        (&["-T", "16385"], out_of_range("threads", "[0, 16384]")),
        (&["--threads=17K"], out_of_range("threads", "[0, 16384]")),
        (&["-T", "++1"], not_integer("+1")),
        (&["-T", "-1"], not_integer("-1")),
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", &[args, &["-c"]].concat(), &generated_text())
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout_raw.is_empty(), "{args:?}");
        assert_eq!(output.stderr, expected, "{args:?}");
    }
});

// Test that the number of threads accepts a leading `+`, `max` and multiplier suffixes like
// upstream.
add_test!(threads_accept_upstream_syntax, async {
    let mut fixture = Fixture::with_file("input", b"");
    let data = generated_text();

    for threads in ["0", "+0", "2", "+2", "max", "+max", "16K", " 3"] {
        let output =
            run_xz_like_upstream_if_multithreaded(&mut fixture, &["-T", threads, "-c"], &data)
                .await;
        assert!(output.status.success(), "{threads:?}: {}", output.stderr);
        let output = fixture
            .run_with_stdin_raw(BinaryType::cargo("xz"), &["-dc"], &output.stdout_raw)
            .await;
        assert!(output.stdout_raw == data, "{threads:?}");
    }
});

// Test that `-T+1` uses the multi-threaded encoder with one thread like upstream, which makes
// the output differ from that of `-T1`.
add_test!(threads_plus_one_uses_multithreaded_encoder, async {
    let mut fixture = Fixture::with_file("input", b"");
    let data = generated_text();

    let single = fixture
        .run_cargo_like_upstream("xz", &["-T1", "-c"], &data)
        .await;
    assert!(single.status.success(), "{}", single.stderr);
    for args in [&["-T", "+1"][..], &["--threads=+1"], &["-T+1"]] {
        let output = fixture
            .run_cargo_like_upstream("xz", &[args, &["-c"]].concat(), &data)
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert!(output.stdout_raw != single.stdout_raw, "{args:?}");
        let decompressed = fixture
            .run_with_stdin_raw(BinaryType::cargo("xz"), &["-dc"], &output.stdout_raw)
            .await;
        assert!(decompressed.stdout_raw == data, "{args:?}");
    }

    // The multi-threaded encoder needs more memory, so a limit that only the single-threaded
    // one meets makes it switch to the latter, or fail with `--no-adjust`.
    let output = fixture
        .run_cargo_like_upstream("xz", &["-T+1", "-9", "--memlimit=700MiB", "-c"], &data)
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(
        output.stderr,
        "xz: Switching to single-threaded mode to not exceed the memory usage limit of 700 MiB\n"
    );
    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &["-T+1", "-9", "--no-adjust", "--memlimit=700MiB", "-c"],
            &data,
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw.is_empty());
});

// Test that `--memlimit` and the options that set one memory usage limit are applied in
// command line order, so that the last option that sets a limit wins, like upstream.
add_test!(last_memlimit_option_wins, async {
    let data = generated_text();
    let mut fixture = Fixture::with_file("input", b"");

    for args in [
        &["--memlimit-compress=1MiB", "-M", "50MiB"][..],
        &["-M", "1MiB", "--memlimit=50MiB"],
        &["-M", "1MiB", "--memlimit-compress=50MiB"],
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", &[&["-T1", "-9", "-c"], args].concat(), &data)
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(output.stderr, ADJUSTED_LZMA2_50_MIB, "{args:?}");
    }

    for (args, limit) in [
        (&["-M", "50MiB", "--memlimit-compress=1MiB"][..], "1 MiB"),
        (&["--memlimit=50MiB", "-M", "1MiB"], "1 MiB"),
        // Upstream reports a limit below 1 KiB in bytes.
        (&["--memlimit-compress=max", "-M", "1"], "1 B"),
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", &[&["-T1", "-9", "-c"], args].concat(), &data)
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            output.stderr,
            format!(
                "xz: Memory usage limit is too low for the given filter setup.\n\
                 xz: 13 MiB of memory is required. The limit is {limit}.\n"
            ),
            "{args:?}"
        );
    }

    // Zero restores the default limits.
    for args in [
        &["--memlimit-compress=1MiB", "-M", "0"][..],
        &["-M", "1MiB", "-M", "0"],
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", &[&["-T1", "-9", "-c"], args].concat(), b"data")
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert!(output.stderr.is_empty(), "{args:?}: {}", output.stderr);
    }

    let compressed = compress_with(&mut fixture, &["--format=lzma", "-9", "-c"], b"data").await;
    for args in [
        &["--memlimit-decompress=1KiB", "-M", "0"][..],
        &["--memlimit-decompress=1", "-M", "max"],
        &["-M", "1KiB", "--memlimit-decompress=0"],
        &["-M", "1KiB", "-M", "0"],
        &["--memlimit-decompress=1", "--memlimit-decompress=max"],
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", &[&["-dc"], args].concat(), &compressed)
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout_raw, b"data", "{args:?}");
    }
    let compressed_xz = compress_with(&mut fixture, &["-T1", "-c"], b"data").await;
    for args in [
        &["--memlimit-decompress=1", "-M", "max"][..],
        &["-M", "1", "--memlimit-decompress=max"],
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", &[&["-dc"], args].concat(), &compressed_xz)
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout_raw, b"data", "{args:?}");
    }
    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &["-dc", "-M", "0", "--memlimit-decompress=1KiB"],
            &compressed,
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        "xz: (stdin): Memory usage limit reached\n\
         xz: 65 MiB of memory is required. The limit is 1024 B.\n"
    );
});

// Test that every value of a memory usage limit option given more than once must be valid,
// like upstream.
add_test!(repeated_memlimit_options_are_all_checked, async {
    let mut fixture = Fixture::with_file("input", b"");

    for args in [
        &["-M", "foo", "-M", "1MiB"][..],
        &["--memlimit-compress=foo", "--memlimit-compress=1MiB"],
        &["-T", "foo", "-T", "1"],
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", &[args, &["-c"]].concat(), b"data")
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            output.stderr, "xz: foo: Value is not a non-negative decimal integer\n",
            "{args:?}"
        );
    }
});

// Test that the last of more than one `-T` wins, like upstream, so that `-T+1` uses the
// multi-threaded encoder only if no `-T` follows it.
add_test!(last_threads_option_wins, async {
    let data = generated_text();
    let mut fixture = Fixture::with_file("input", b"");

    let single = fixture
        .run_cargo_like_upstream("xz", &["-T1", "-c"], &data)
        .await;
    assert!(single.status.success(), "{}", single.stderr);
    let multi = fixture
        .run_cargo_like_upstream("xz", &["-T+1", "-c"], &data)
        .await;
    assert!(multi.status.success(), "{}", multi.stderr);
    assert!(single.stdout_raw != multi.stdout_raw);

    for (args, expected) in [
        (&["-T+1", "-T1"][..], &single),
        (&["-T4", "--threads=1"], &single),
        (&["-T1", "-T+1"], &multi),
        (&["--threads=0", "-T+1"], &multi),
    ] {
        let output = fixture
            .run_cargo_like_upstream("xz", &[args, &["-c"]].concat(), &data)
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert!(output.stdout_raw == expected.stdout_raw, "{args:?}");
    }
});

/// Resource limit of the process that bounds its memory usage.
#[cfg(all(unix, not(target_os = "openbsd")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemoryResource {
    /// `RLIMIT_DATA`
    Data,
    /// `RLIMIT_AS`
    AddressSpace,
}

#[cfg(all(unix, not(target_os = "openbsd")))]
impl MemoryResource {
    /// The resource limits that upstream `xz` takes into account.
    const ALL: [Self; 2] = [Self::Data, Self::AddressSpace];

    /// Returns the current limits of this resource for the test process.
    fn get(self) -> libc::rlimit {
        let mut rlimit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `rlimit` is valid for writing.
        let result = unsafe { libc::getrlimit(self.id() as _, &mut rlimit) };
        assert_eq!(result, 0, "getrlimit({self:?}) failed");
        rlimit
    }

    /// Returns the libc identifier of this resource, whose type differs between platforms.
    #[allow(clippy::unnecessary_cast)]
    fn id(self) -> i32 {
        (match self {
            Self::Data => libc::RLIMIT_DATA,
            Self::AddressSpace => libc::RLIMIT_AS,
        }) as i32
    }
}

/// Resolves the soft limits `limits`, in bytes, into limits for all of
/// [`MemoryResource::ALL`]: a resource that `limits` leaves out gets its hard limit as the
/// soft limit, so that a lower soft limit inherited by the test process doesn't apply.
///
/// Returns `None` if a limit doesn't fit in `rlim_t`.
#[cfg(all(unix, not(target_os = "openbsd")))]
fn resolve_soft_limits(
    limits: &[(MemoryResource, u64)],
) -> Option<Vec<(MemoryResource, libc::rlimit)>> {
    MemoryResource::ALL
        .into_iter()
        .map(|resource| {
            let mut rlimit = resource.get();
            rlimit.rlim_cur = match limits.iter().find(|&&(other, _)| other == resource) {
                Some(&(_, limit)) => libc::rlim_t::try_from(limit).ok()?,
                None => rlimit.rlim_max,
            };
            Some((resource, rlimit))
        })
        .collect()
}

/// Runs `program` with `--robot --info-memory` and the resource limits `limits`, and returns
/// its standard output.
///
/// Returns `None` if the system refuses to set the limits, as macOS does for lowering them.
#[cfg(all(unix, not(target_os = "openbsd")))]
fn robot_info_memory_with_limits(
    program: &str,
    limits: &[(MemoryResource, libc::rlimit)],
) -> Option<String> {
    use std::os::unix::process::CommandExt;

    let limits: Vec<_> = limits
        .iter()
        .map(|&(resource, rlimit)| (resource.id(), rlimit))
        .collect();
    let mut command = std::process::Command::new(program);
    command
        .args(["--robot", "--info-memory"])
        .env_remove("XZ_DEFAULTS")
        .env_remove("XZ_OPT")
        .stdin(std::process::Stdio::null());
    // SAFETY: setrlimit() is async-signal-safe, and the limits were prepared before forking.
    // No soft limit exceeds its hard limit, so setting them needs no privileges.
    unsafe {
        command.pre_exec(move || {
            for (resource, rlimit) in &limits {
                if libc::setrlimit(*resource as _, rlimit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let output = match command.output() {
        Ok(output) => output,
        Err(err) if err.raw_os_error() == Some(libc::EINVAL) => return None,
        Err(err) => panic!("failed to run {program}: {err}"),
    };
    assert!(output.status.success(), "{program} failed: {output:?}");
    Some(String::from_utf8(output.stdout).unwrap())
}

// Like upstream since 5.8.2, the default memory usage limit of multi-threaded coding, shown
// for `--memlimit-mt-decompress` and `-T0`, stays 64 MiB below the soft limits of the data
// segment and the address space, but is at least one byte.
#[cfg(all(unix, not(target_os = "openbsd")))]
add_test!(default_mt_memlimit_fits_resource_limits, async {
    const MIB: u64 = 1 << 20;
    const MARGIN: u64 = 64 * MIB;
    let xz = BinaryType::cargo("xz").get_path();
    let upstream = crate::common::find_upstream_binary("xz");

    for (limits, available) in [
        (&[(MemoryResource::Data, 512 * MIB)][..], 448 * MIB),
        (
            &[
                (MemoryResource::Data, 1024 * MIB),
                (MemoryResource::AddressSpace, 768 * MIB),
            ],
            704 * MIB,
        ),
        (&[(MemoryResource::Data, 48 * MIB)], 1),
    ] {
        let Some(resolved) = resolve_soft_limits(limits) else {
            eprintln!("skipping {limits:?}: the limits don't fit in rlim_t");
            continue;
        };
        let Some(ours) = robot_info_memory_with_limits(&xz, &resolved) else {
            eprintln!("skipping: the system refuses to lower the resource limits");
            return;
        };
        let fields: Vec<u64> = ours
            .trim_end()
            .split('\t')
            .map(|field| field.parse().unwrap())
            .collect();
        let mut expected = (fields[0] / 4).min(available);
        if cfg!(target_pointer_width = "32") {
            expected = expected.min(1400 * MIB);
        }
        // The hard limits that the test process inherits for the other resources apply too.
        for (_, rlimit) in &resolved {
            if rlimit.rlim_cur != libc::RLIM_INFINITY {
                #[allow(clippy::unnecessary_cast)]
                let limit = rlimit.rlim_cur as u64;
                expected = expected.min(limit.saturating_sub(MARGIN).max(1));
            }
        }
        assert_eq!(fields[3..5], [expected, expected], "{limits:?}: {ours}");

        if let Some(upstream) = &upstream {
            let theirs = robot_info_memory_with_limits(upstream, &resolved);
            assert_eq!(theirs.as_deref(), Some(ours.as_str()), "{limits:?}");
        }
    }
});
