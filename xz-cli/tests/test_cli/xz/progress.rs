//! The progress indicator of `xz --verbose` when compressing, decompressing and testing,
//! compared with that of upstream `xz` 5.8.
//!
//! Standard error is not a terminal, so like upstream, only the final statistics of each file
//! are shown, after the name of the file. The files are small enough to be processed within
//! a second, after which upstream would also show the elapsed time. The number of threads
//! is given explicitly, so that the statistics don't depend on the number of processors.

use crate::add_test;
use crate::common::{Fixture, Vector};

/// Data of the file `hello`, which upstream `xz -T1` compresses to 72 bytes.
const HELLO: &[u8] = b"Hello\nWorld!\n";

/// Creates a fixture with the bundled test vectors `good-1-check-crc32.xz` and
/// `unsupported-check.xz` (68 bytes of `.xz` data decompressing to 13 bytes each, the latter
/// with an integrity check that isn't supported) and `good-0-empty.xz` (32 bytes of `.xz`
/// data decompressing to nothing), together with the file `hello` holding [`HELLO`], `bad.xz` in
/// no known format and `trunc.xz`, which is `good-1-check-crc32.xz` without its last byte.
fn fixture() -> Fixture {
    let vectors = [
        Vector::bundled("good-1-check-crc32.xz"),
        Vector::bundled("good-0-empty.xz"),
        Vector::bundled("unsupported-check.xz"),
    ];
    let fixture = Fixture::with_vectors(&vectors);
    let dir = fixture.root_dir_path();
    let good = std::fs::read(dir.join("good-1-check-crc32.xz")).unwrap();
    std::fs::write(dir.join("trunc.xz"), &good[..good.len() - 1]).unwrap();
    std::fs::write(dir.join("hello"), HELLO).unwrap();
    std::fs::write(dir.join("bad.xz"), b"not xz\n").unwrap();
    fixture
}

/// Runs `xz` with `options` followed by the files `names` of `fixture` like upstream in the
/// C locale with `stdin` as standard input, and returns its exit code and diagnostics with
/// the directory of the fixture removed from the file names.
async fn run_xz(
    fixture: &mut Fixture,
    options: &[&str],
    names: &[&str],
    stdin: &[u8],
) -> (Option<i32>, String) {
    let paths: Vec<String> = names.iter().map(|name| fixture.path(name)).collect();
    let args: Vec<&str> = options
        .iter()
        .copied()
        .chain(paths.iter().map(String::as_str))
        .collect();
    let output = fixture
        .run_cargo_like_upstream_with_env("xz", &args, stdin, &[("LC_ALL", "C")])
        .await;
    let dir = format!("{}/", fixture.root_dir_path().display());
    (output.status.code(), output.stderr.replace(&dir, ""))
}

// Like upstream, testing with --verbose shows the sizes and the ratio of each file, where a
// ratio above 9.999 or of nothing is shown as "> 9.999", and nothing more with -vv or -Q.
add_test!(verbose_test_shows_final_statistics, async {
    let mut fixture = fixture();
    let names = ["good-1-check-crc32.xz", "good-0-empty.xz"];
    for options in [
        &["-tv", "-T1"][..],
        &["-t", "-v", "-v", "-T1"],
        &["-tvQ", "-T1"],
    ] {
        let (code, stderr) = run_xz(&mut fixture, options, &names, b"").await;
        assert_eq!(code, Some(0), "{options:?}");
        assert_eq!(
            stderr,
            concat!(
                "good-1-check-crc32.xz: 68 B / 13 B = 5.231\n",
                "good-0-empty.xz: 32 B / 0 B > 9.999\n",
            ),
            "{options:?}"
        );
    }

    // The warnings produced while decompressing come before the statistics.
    let names = ["unsupported-check.xz", "good-1-check-crc32.xz"];
    let (code, stderr) = run_xz(&mut fixture, &["-tv", "-T1"], &names, b"").await;
    assert_eq!(code, Some(2));
    assert_eq!(
        stderr,
        concat!(
            "xz: unsupported-check.xz: Unsupported type of integrity check; not verifying file ",
            "integrity\n",
            "unsupported-check.xz: 68 B / 13 B = 5.231\n",
            "good-1-check-crc32.xz: 68 B / 13 B = 5.231\n",
        )
    );

    // Input that can't be decompressed at all has no statistics.
    let names = ["good-1-check-crc32.xz", "bad.xz"];
    let (code, stderr) = run_xz(&mut fixture, &["-tvQ", "-T1"], &names, b"").await;
    assert_eq!(code, Some(1));
    assert_eq!(
        stderr,
        concat!(
            "good-1-check-crc32.xz: 68 B / 13 B = 5.231\n",
            "xz: bad.xz: File format not recognized\n",
        )
    );

    let (code, stderr) = run_xz(&mut fixture, &["-tvq", "-T1"], &names, b"").await;
    assert_eq!(code, Some(1));
    assert_eq!(stderr, "xz: bad.xz: File format not recognized\n");
});

// Like upstream, a warning about a Stream whose integrity check isn't supported that is
// reached after data has been processed follows the statistics so far, which are shown
// again once the file has been processed.
add_test!(
    verbose_shows_statistics_before_later_unsupported_check,
    async {
        let mut fixture = fixture();
        let dir = fixture.root_dir_path();
        let good = std::fs::read(dir.join("good-1-check-crc32.xz")).unwrap();
        let unsupported = std::fs::read(dir.join("unsupported-check.xz")).unwrap();
        std::fs::write(dir.join("later.xz"), [good, unsupported].concat()).unwrap();

        let names = ["later.xz", "good-1-check-crc32.xz"];
        for options in [&["-tv", "-T1"][..], &["-dcv", "-T1"], &["-tvQ", "-T1"]] {
            let (code, stderr) = run_xz(&mut fixture, options, &names, b"").await;
            let expected_code = if options[0] == "-tvQ" { 0 } else { 2 };
            assert_eq!(code, Some(expected_code), "{options:?}");
            assert_eq!(
                stderr,
                concat!(
                    "later.xz: 58.8 %, 80 B / 13 B = 6.154\n",
                    "xz: later.xz: Unsupported type of integrity check; not verifying file ",
                    "integrity\n",
                    "later.xz: 136 B / 26 B = 5.231\n",
                    "good-1-check-crc32.xz: 68 B / 13 B = 5.231\n",
                ),
                "{options:?}"
            );
        }
    }
);

// Like upstream, the statistics of data processed before an error are shown before the
// error and again after it, with the completion percentage of the file, in the order of the
// files.
add_test!(verbose_shows_statistics_around_errors, async {
    let mut fixture = fixture();
    let names = ["trunc.xz", "missing.xz", "good-1-check-crc32.xz"];
    let (code, stderr) = run_xz(&mut fixture, &["-tvv", "-T1"], &names, b"").await;
    assert_eq!(code, Some(1));
    assert_eq!(
        stderr,
        concat!(
            "trunc.xz: 99.9 %, 67 B / 13 B = 5.154\n",
            "xz: trunc.xz: Unexpected end of input\n",
            "trunc.xz: 99.9 %, 67 B / 13 B = 5.154\n",
            "xz: missing.xz: No such file or directory\n",
            "good-1-check-crc32.xz: 68 B / 13 B = 5.231\n",
        )
    );
});

// Like upstream, the statistics of the multi-threaded decoder after an error count the
// input and output that its threads have processed, as with one thread, rather than the
// input passed to the decoder and the output it has returned. Both Blocks of `multi.xz`
// have their sizes in their headers, so they are decoded by threads, and the second one is
// corrupt, so the progress of the threads when decoding fails doesn't depend on timing.
// The expected sizes are those of the output of the vendored liblzma encoder.
add_test!(
    verbose_statistics_of_multithreaded_decoder_after_error,
    async {
        let mut fixture = Fixture::with_vectors(&[Vector::bundled("bad-1-lzma2-9.xz")]);
        let data: String = (0..8000_u32)
            .map(|i| format!("line {} of the test data\n", i * i % 7919))
            .collect();
        std::fs::write(fixture.root_dir_path().join("multi"), data).unwrap();
        let input = fixture.path("multi");
        let output = fixture
            .run_cargo("xz", &["-zc", "-T2", "--block-size=150000", &input])
            .await;
        assert_eq!(output.status.code(), Some(0));
        let mut compressed = output.stdout_raw;
        // The first Block takes 11788 bytes after the 12-byte Stream Header.
        assert_eq!(compressed.len(), 16932);
        compressed[11800 + 1500] ^= 0x40;
        std::fs::write(fixture.root_dir_path().join("multi.xz"), compressed).unwrap();

        for threads in ["-T1", "-T2"] {
            let (code, stderr) = run_xz(&mut fixture, &["-tv", threads], &["multi.xz"], b"").await;
            assert_eq!(code, Some(1), "{threads}");
            assert_eq!(
                stderr,
                concat!(
                    "multi.xz: 79.0 %, 13.1 KiB / 163.9 KiB = 0.080\n",
                    "xz: multi.xz: Compressed data is corrupt\n",
                    "multi.xz: 79.0 %, 13.1 KiB / 163.9 KiB = 0.080\n",
                ),
                "{threads}"
            );

            let names = ["bad-1-lzma2-9.xz"];
            let (code, stderr) = run_xz(&mut fixture, &["-tv", threads], &names, b"").await;
            assert_eq!(code, Some(1), "{threads}");
            assert_eq!(
                stderr,
                concat!(
                    "bad-1-lzma2-9.xz: 65.2 %, 47 B / 13 B = 3.615\n",
                    "xz: bad-1-lzma2-9.xz: Compressed data is corrupt\n",
                    "bad-1-lzma2-9.xz: 65.2 %, 47 B / 13 B = 3.615\n",
                ),
                "{threads}"
            );
        }
    }
);

// Like upstream, compressing shows the compressed size first too, data in an unknown format
// copied with -dcf is counted as such, and standard input is named "(stdin)".
add_test!(verbose_shows_statistics_of_each_operation, async {
    let mut fixture = fixture();
    let (code, stderr) = run_xz(&mut fixture, &["-zcv", "-T1"], &["hello"], b"").await;
    assert_eq!(code, Some(0));
    assert_eq!(stderr, "hello: 72 B / 13 B = 5.538\n");

    let (code, stderr) = run_xz(&mut fixture, &["-dcvf"], &["hello"], b"").await;
    assert_eq!(code, Some(0));
    assert_eq!(stderr, "hello: 13 B / 13 B = 1.000\n");

    let good = std::fs::read(fixture.root_dir_path().join("good-1-check-crc32.xz")).unwrap();
    let (code, stderr) = run_xz(&mut fixture, &["-tv", "-T1"], &[], &good).await;
    assert_eq!(code, Some(0));
    assert_eq!(stderr, "(stdin): 68 B / 13 B = 5.231\n");
});

// Like upstream, nothing more than the statistics is shown when the output is written to a
// file and the input is removed. Upstream isn't run too, as the input is gone by then.
add_test!(verbose_shows_only_statistics_when_removing_input, async {
    let mut fixture = Fixture::with_file("hello", HELLO);
    let dir = format!("{}/", fixture.root_dir_path().display());
    let input = fixture.path("hello");
    let output = fixture
        .run_cargo_with_env(
            "xz",
            &["-zv", "-T1", "-S", ".x", &input],
            &[("LC_ALL", "C")],
        )
        .await;
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        output.stderr.replace(&dir, ""),
        "hello: 72 B / 13 B = 5.538\n"
    );
    assert!(!fixture.file_exists("hello"));

    let compressed = fixture.path("hello.x");
    let output = fixture
        .run_cargo_with_env(
            "xz",
            &["-dv", "-T1", "-S", ".x", &compressed],
            &[("LC_ALL", "C")],
        )
        .await;
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        output.stderr.replace(&dir, ""),
        "hello.x: 72 B / 13 B = 5.538\n"
    );
    assert!(!fixture.file_exists("hello.x"));
    assert_eq!(
        std::fs::read(fixture.root_dir_path().join("hello")).unwrap(),
        HELLO
    );
});

// Like upstream, --robot is refused before any file is processed unless listing.
add_test!(robot_is_refused_unless_listing, async {
    let mut fixture = fixture();
    for options in [
        &["--robot", "-t"][..],
        &["--robot", "-zc"],
        &["-dc", "--robot"],
    ] {
        let (code, stderr) = run_xz(&mut fixture, options, &["missing.xz"], b"").await;
        assert_eq!(code, Some(1), "{options:?}");
        assert_eq!(
            stderr, "xz: Compression and decompression with --robot are not supported yet.\n",
            "{options:?}"
        );
    }

    let (code, stderr) = run_xz(&mut fixture, &["-qq", "--robot", "-t"], &["x"], b"").await;
    assert_eq!(code, Some(1));
    assert_eq!(stderr, "");
});
