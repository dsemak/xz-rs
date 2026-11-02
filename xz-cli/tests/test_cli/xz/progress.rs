//! The progress indicator of `xz --verbose` when compressing, decompressing and testing,
//! compared with that of upstream `xz` 5.8.
//!
//! Standard error is not a terminal, so like upstream, only the final statistics of each file
//! are shown, after the name of the file. The files are small enough to be processed within
//! a second, after which upstream would also show the elapsed time. The number of threads
//! is given explicitly, so that the statistics don't depend on the number of processors.

use crate::add_test;
#[cfg(unix)]
use crate::common::{find_upstream_binary, generated_random, strip_program_names, BinaryType};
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

// Like upstream, which prints the memory needed after the error "Memory usage limit
// reached" as a message of its own, the statistics so far are shown before each line, as
// they are before every message while a file is processed. The first Stream of `m09.xz`
// needs less memory than the limit, the second one more.
//
// Upstream 5.8.4 shows the compressed size of the statistics instead of the memory needed
// on the second line ("5332 B MiB of memory is required"), as `progress_sizes()` overwrites
// the static buffer of `message_mem_needed()` that holds the formatted number. That bug
// isn't copied: the memory needed is shown as without `--verbose`. So upstream may show
// either line, in case a later version fixes the bug.
#[cfg(unix)]
add_test!(verbose_shows_statistics_before_each_line_of_error, async {
    let mut fixture = fixture();
    let data: String = (0..2000_u32)
        .map(|i| format!("line {} of the test data\n", i * i % 7919))
        .collect();
    std::fs::write(fixture.root_dir_path().join("m09"), data).unwrap();
    let input = fixture.path("m09");
    let mut compressed = Vec::new();
    for preset in ["-1", "-9"] {
        let output = fixture
            .run_cargo("xz", &["-zc", preset, "-T1", &input])
            .await;
        assert_eq!(output.status.code(), Some(0));
        compressed.extend(output.stdout_raw);
    }
    std::fs::write(fixture.root_dir_path().join("m09.xz"), compressed).unwrap();

    let path = fixture.path("m09.xz");
    let args = ["-tv", "-T1", "-M5MiB", &path];
    let dir = format!("{}/", fixture.root_dir_path().display());
    let expected = concat!(
        "m09.xz: 55.2 %, 5332 B / 52.4 KiB = 0.099\n",
        "m09.xz: Memory usage limit reached\n",
        "m09.xz: 55.2 %, 5332 B / 52.4 KiB = 0.099\n",
        "2 MiB of memory is required. The limit is 5 MiB.\n",
        "m09.xz: 55.2 %, 5332 B / 52.4 KiB = 0.099",
    );
    let upstream_bug = expected.replace("2 MiB of memory", "5332 B MiB of memory");
    let runs = [
        Some((BinaryType::cargo("xz"), vec![expected])),
        find_upstream_binary("xz")
            .map(|_| (BinaryType::system("xz"), vec![expected, &upstream_bug])),
    ];
    for (binary, accepted) in runs.into_iter().flatten() {
        let program = binary.get_path();
        let output = fixture
            .run_with_stdin_raw_env(binary, &args, b"", &[("LC_ALL", "C")])
            .await;
        assert_eq!(output.status.code(), Some(1), "{program}");
        let stderr = strip_program_names(&output.stderr.replace(&dir, ""), &[&program, "xz"]);
        assert!(accepted.contains(&stderr.as_str()), "{program}: {stderr:?}");
    }
});

/// Runs the `xz` at `program` with `options` followed by the file `name` of `fixture` in
/// the C locale like [`run_xz`], with standard output written to the file `out` of
/// `fixture`, and with the size of the files it writes limited to `limit` bytes and `SIGXFSZ`
/// ignored, so that writing more fails with `EFBIG`.
///
/// Returns the exit code and the diagnostics with the directory of the fixture and the
/// program name removed.
#[cfg(unix)]
async fn run_with_file_size_limit(
    program: &str,
    fixture: &Fixture,
    options: &[&str],
    name: &str,
    limit: libc::rlim_t,
) -> (Option<i32>, String) {
    let stdout = std::fs::File::create(fixture.path("out")).unwrap();
    let mut command = tokio::process::Command::new(program);
    command
        .args(options)
        .arg(fixture.path(name))
        .env_remove("XZ_DEFAULTS")
        .env_remove("XZ_OPT")
        .env_remove("POSIXLY_CORRECT")
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(stdout)
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // SAFETY: signal(), getrlimit() and setrlimit() are async-signal-safe, and `rlimit` is
    // valid for writing. Only the soft limit is set, since lowering the hard limit isn't
    // needed.
    unsafe {
        command.pre_exec(move || {
            let mut rlimit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::signal(libc::SIGXFSZ, libc::SIG_IGN) == libc::SIG_ERR
                || libc::getrlimit(libc::RLIMIT_FSIZE, &mut rlimit) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            rlimit.rlim_cur = limit;
            if libc::setrlimit(libc::RLIMIT_FSIZE, &rlimit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = command.spawn().unwrap().wait_with_output().await.unwrap();
    let dir = format!("{}/", fixture.root_dir_path().display());
    let stderr = String::from_utf8_lossy(&output.stderr).replace(&dir, "");
    (
        output.status.code(),
        strip_program_names(&stderr, &["xz", program]),
    )
}

// Like upstream, the statistics shown before and after an error writing the output count the
// output until the write that failed and the input processed to produce it, not output that
// a buffer would have held when it was lost. Writing fails once the output reaches the file
// size limit. Like upstream, the encoder and the decoder write their output in chunks of
// 8 KiB, whether to a file or to standard output.
#[cfg(unix)]
add_test!(
    verbose_statistics_after_write_error_count_output_written,
    async {
        let mut fixture = Fixture::with_file("random", &generated_random());
        let data: String = (0..10_000_u32)
            .map(|i| format!("line {} of the test data\n", i * i % 997))
            .collect();
        let input = fixture.path("text");
        std::fs::write(&input, data).unwrap();
        let output = fixture.run_cargo("xz", &["-zc", "-T1", &input]).await;
        assert_eq!(output.status.code(), Some(0));
        std::fs::write(fixture.path("text.xz"), output.stdout_raw).unwrap();
        fixture.remove_file("text");

        let xz = BinaryType::cargo("xz").get_path();
        let upstream = find_upstream_binary("xz");
        let decompressing = "text.xz: 96.9 %, 1939 B / 104.0 KiB = 0.018";
        let compressing = "random: 71.3 %, 208.0 KiB / 344.0 KiB = 0.605";
        for (options, name, limit, output, statistics) in [
            (&["-dkv", "-T1"][..], "text.xz", 100, "text", decompressing),
            (
                &["-dcv", "-T1"][..],
                "text.xz",
                100,
                "(stdout)",
                decompressing,
            ),
            (
                &["-kv", "-0", "-T1"][..],
                "random",
                200,
                "random.xz",
                compressing,
            ),
            (
                &["-cv", "-0", "-T1"][..],
                "random",
                200,
                "(stdout)",
                compressing,
            ),
        ] {
            let expected = (
                Some(1),
                format!("{statistics}\n{output}: Write error: File too large\n{statistics}"),
            );
            for program in std::iter::once(&xz).chain(upstream.as_ref()) {
                let result =
                    run_with_file_size_limit(program, &fixture, options, name, limit * 1024).await;
                assert_eq!(result, expected, "{program} {options:?}");
                assert!(!fixture.file_exists("text"), "{program} {options:?}");
                assert!(!fixture.file_exists("random.xz"), "{program} {options:?}");
            }
        }
    }
);

// Like upstream, the decoder writes its output only once it fills a buffer of 8 KiB, rather
// than after each step of the decoder, so that the output it has produced when writing fails
// is the output written before and the 8 KiB that failed to be written. The file size limit
// is a multiple of 8 KiB, so that the write that fails is the first one past it.
#[cfg(unix)]
add_test!(
    verbose_statistics_after_write_error_count_full_output_buffers,
    async {
        let mut fixture = Fixture::with_file("text", b"");
        let data: String = (0..400_000_u64)
            .map(|i| format!("{} ", (i * i + 7 * i) % 100_003))
            .collect();
        let input = fixture.path("text");
        std::fs::write(&input, data).unwrap();
        let output = fixture.run_cargo("xz", &["-zc", "-T1", &input]).await;
        assert_eq!(output.status.code(), Some(0));
        std::fs::write(fixture.path("text.xz"), output.stdout_raw).unwrap();

        let xz = BinaryType::cargo("xz").get_path();
        let upstream = find_upstream_binary("xz");
        let statistics = "text.xz: 99.8 %, 210.2 KiB / 1008.0 KiB = 0.208";
        let expected = (
            Some(1),
            format!("{statistics}\n(stdout): Write error: File too large\n{statistics}"),
        );
        for program in std::iter::once(&xz).chain(upstream.as_ref()) {
            let options = ["-dcv", "-T1"];
            let result =
                run_with_file_size_limit(program, &fixture, &options, "text.xz", 1000 * 1024).await;
            assert_eq!(result, expected, "{program}");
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
