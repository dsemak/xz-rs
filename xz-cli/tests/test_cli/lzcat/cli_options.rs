use crate::add_test;
use crate::common::{generated_text, BinaryType, Fixture, SAMPLE_TEXT};

// Test that `--threads`/`-T` is accepted for compatibility but ignored for `.lzma` files.
add_test!(threads_ignored, async {
    const FILE_NAME: &str = "threads.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let lzma_path = fixture.lzma_path(FILE_NAME);

    // Create .lzma file.
    let output = fixture.run_cargo("lzma", &["-k", &file_path]).await;
    assert!(output.status.success(), "lzma failed: {}", output.stderr);

    // `--threads` is accepted for CLI compatibility but ignored for `.lzma`.
    let output = fixture.run_cargo("lzcat", &["-T", "4", &lzma_path]).await;
    assert!(output.status.success(), "lzcat failed: {}", output.stderr);
    assert!(output.stdout_raw == data);
});

// Test that memory usage limits and numbers of threads are parsed like upstream, including
// percentages and `max`, that the last of options given more than once wins, and that
// invalid values are reported like upstream, the first invalid one on the command line.
add_test!(memory_limits_and_threads_are_parsed, async {
    let data = generated_text();
    let mut fixture = Fixture::with_file("input", b"");
    let compressed = fixture
        .run_with_stdin_raw(
            BinaryType::cargo("xz"),
            &["--format=lzma", "-T1", "-c"],
            &data,
        )
        .await
        .stdout_raw;

    for args in [
        &["-M", "50%"][..],
        &["-M", "max", "-T", "max"],
        &["--memlimit=1Gi", "-T", "+2"],
        &["-M", "1KiB", "--memlimit=0", "-T", "1", "-T", "2"],
    ] {
        let output = fixture
            .run_cargo_like_upstream("lzcat", &[args, &["-"]].concat(), &compressed)
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert!(output.stdout_raw == data, "{args:?}");
    }

    for (args, expected) in [
        (
            &["-M", "bogus"][..],
            "lzcat: bogus: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-M", "bogus", "-M", "1Gi"],
            "lzcat: bogus: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-T", "x", "-M", "y"],
            "lzcat: x: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-M", "y", "-T", "x"],
            "lzcat: y: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-T", "16385"],
            "lzcat: Value of the option 'threads' must be in the range [0, 16384]\n",
        ),
    ] {
        let output = fixture
            .run_cargo_like_upstream("lzcat", &[args, &["-"]].concat(), &compressed)
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout_raw.is_empty(), "{args:?}");
        assert_eq!(output.stderr, expected, "{args:?}");
    }
});
