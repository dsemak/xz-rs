use crate::add_test;
use crate::common::{generate_random_data, generated_text, BinaryType, Fixture, SAMPLE_TEXT};
use crate::MB;

// Test `--threads` / `-T` option (ignored for `.lzma`).
add_test!(threads_ignored, async {
    const FILE_NAME: &str = "threads.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let lzma_path = fixture.lzma_path(FILE_NAME);

    // Create .lzma file.
    let output = fixture.run_cargo("lzma", &["-k", &file_path]).await;
    assert!(output.status.success(), "lzma failed: {}", output.stderr);

    fixture.remove_file(FILE_NAME);

    // `--threads` is accepted for CLI compatibility but ignored for `.lzma`.
    let output = fixture
        .run_cargo("unlzma", &["-T", "4", "-k", &lzma_path])
        .await;
    assert!(output.status.success(), "unlzma failed: {}", output.stderr);
    fixture.assert_files(&[FILE_NAME], &[data]);
});

// Test `--memory` / `--memlimit` / `-M` option.
add_test!(memlimit_too_small_is_reported, async {
    const FILE_NAME: &str = "memlimit.txt";

    // Large enough to ensure decompression needs more than a tiny limit.
    let data = generate_random_data(MB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let lzma_path = fixture.lzma_path(FILE_NAME);

    // Use explicit lzma1 dict to ensure predictable memory requirements.
    let out = fixture
        .run_cargo(
            "xz",
            &[
                "--format=lzma",
                "--lzma1=dict=16MiB,lc=3,lp=0,pb=2,mode=normal,mf=bt4,nice=128,depth=0",
                "-k",
                &file_path,
            ],
        )
        .await;
    assert!(out.status.success(), "xz failed: {}", out.stderr);

    fixture.remove_file(FILE_NAME);

    // Decompress with a very small limit.
    let out = fixture.run_cargo("unlzma", &["-M", "1K", &lzma_path]).await;
    assert!(!out.status.success(), "unlzma unexpectedly succeeded");
    assert!(
        out.stderr.contains("Memory usage limit reached"),
        "unexpected stderr: {}",
        out.stderr
    );
});

// Test `--suffix` option.
add_test!(custom_suffix_option, async {
    const FILE_NAME: &str = "suffix.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    // Create .foo using lzma.
    let out = fixture
        .run_cargo("lzma", &["--suffix=.foo", "-k", &file_path])
        .await;
    assert!(out.status.success(), "lzma failed: {}", out.stderr);
    assert!(fixture.file_exists("suffix.txt.foo"));

    fixture.remove_file(FILE_NAME);

    let foo_path = format!("{}.foo", fixture.path(FILE_NAME));
    let out = fixture
        .run_cargo("unlzma", &["--suffix=.foo", &foo_path])
        .await;
    assert!(out.status.success(), "unlzma failed: {}", out.stderr);
    fixture.assert_files(&[FILE_NAME], &[data]);
});

// Test that a `--suffix` without a leading dot is appended and removed as it is, like
// upstream.
add_test!(custom_suffix_without_dot, async {
    const FILE_NAME: &str = "suffix_no_dot.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    let out = fixture
        .run_cargo("lzma", &["--suffix=foo", "-k", &file_path])
        .await;
    assert!(out.status.success(), "lzma failed: {}", out.stderr);
    assert!(fixture.file_exists("suffix_no_dot.txtfoo"));

    fixture.remove_file(FILE_NAME);

    let foo_path = format!("{}foo", fixture.path(FILE_NAME));
    let out = fixture
        .run_cargo("unlzma", &["--suffix=foo", &foo_path])
        .await;
    assert!(out.status.success(), "unlzma failed: {}", out.stderr);
    fixture.assert_files(&[FILE_NAME], &[data]);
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
            .run_cargo_like_upstream("unlzma", &[args, &["-c"]].concat(), &compressed)
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert!(output.stdout_raw == data, "{args:?}");
    }

    for (args, expected) in [
        (
            &["-M", "bogus"][..],
            "unlzma: bogus: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-M", "bogus", "-M", "1Gi"],
            "unlzma: bogus: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-T", "x", "-M", "y"],
            "unlzma: x: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-M", "y", "-T", "x"],
            "unlzma: y: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-T", "x", "-S", "a/"],
            "unlzma: x: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-S", "a/", "-T", "x"],
            "unlzma: a/: Invalid filename suffix\n",
        ),
        (
            &["-T", "16385"],
            "unlzma: Value of the option 'threads' must be in the range [0, 16384]\n",
        ),
    ] {
        let output = fixture
            .run_cargo_like_upstream("unlzma", &[args, &["-c"]].concat(), &compressed)
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout_raw.is_empty(), "{args:?}");
        assert_eq!(output.stderr, expected, "{args:?}");
    }
});
