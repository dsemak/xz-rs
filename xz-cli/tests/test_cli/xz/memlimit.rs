use crate::add_test;
use crate::common::{generated_text, BinaryType, Fixture, Output};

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
