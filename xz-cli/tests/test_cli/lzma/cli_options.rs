use crate::add_test;
use crate::common::{generated_text, BinaryType, Fixture, SAMPLE_TEXT};

// Test `--lzma1` option.
add_test!(lzma1_option, async {
    const FILE_NAME: &str = "test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let lzma_path = fixture.lzma_path(FILE_NAME);

    let opts = "dict=1MiB,lc=4,lp=0,pb=2,mode=fast,mf=hc4,nice=64,depth=128";
    let output = fixture
        .run_cargo("lzma", &[&format!("--lzma1={opts}"), "-k", &file_path])
        .await;
    assert!(output.status.success(), "lzma failed: {}", output.stderr);
    assert!(fixture.file_exists("test.txt.lzma"));

    fixture.remove_file(FILE_NAME);

    let output = fixture.run_cargo("unlzma", &[&lzma_path]).await;
    assert!(output.status.success(), "unlzma failed: {}", output.stderr);
    fixture.assert_files(&[FILE_NAME], &[data]);
});

// Test invalid `--lzma1` option.
add_test!(lzma1_options_invalid_rejected, async {
    const FILE_NAME: &str = "test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    let output = fixture
        .run_cargo("lzma", &["--lzma1=lc=9", "-k", &file_path])
        .await;
    assert!(!output.status.success());
    assert!(
        output.stderr.contains("lzma1") || output.stderr.contains("lc"),
        "unexpected stderr: {}",
        output.stderr
    );
});

// Test `--threads` / `-T` option (ignored for `.lzma`).
add_test!(threads_ignored, async {
    const FILE_NAME: &str = "test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    // `--threads` is accepted for CLI compatibility but ignored for `.lzma`.
    let output = fixture
        .run_cargo("lzma", &["-T", "4", "-k", &file_path])
        .await;
    assert!(output.status.success(), "lzma failed: {}", output.stderr);
});

// Test `--suffix` option.
add_test!(custom_suffix_option, async {
    const FILE_NAME: &str = "test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    let out = fixture
        .run_cargo("lzma", &["--suffix=.foo", "-k", &file_path])
        .await;
    assert!(out.status.success(), "lzma failed: {}", out.stderr);
    assert!(fixture.file_exists("test.txt.foo"));
});

// Test that a `--suffix` without a leading dot is appended as it is, like upstream.
add_test!(custom_suffix_without_dot, async {
    const FILE_NAME: &str = "test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    let out = fixture
        .run_cargo("lzma", &["--suffix=foo", "-k", &file_path])
        .await;
    assert!(out.status.success(), "lzma failed: {}", out.stderr);
    assert!(fixture.file_exists("test.txtfoo"));
    assert!(!fixture.file_exists("test.txt.foo"));
});

// Test `lzma -dcf` copies input that isn't in the `.lzma` format verbatim, including `.xz`.
add_test!(decompress_stdout_force_copies_unknown_input, async {
    const FILE_NAME: &str = "data.txt";

    let mut fixture = Fixture::with_file(FILE_NAME, b"compressed\n");
    let file_path = fixture.path(FILE_NAME);
    let xz_path = fixture.compressed_path(FILE_NAME);
    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());
    let xz_data = std::fs::read(&xz_path).unwrap();

    let output = fixture
        .run_cargo_like_upstream("lzma", &["-dcf", &xz_path, &file_path], b"")
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(
        output.stdout_raw,
        [xz_data.as_slice(), b"compressed\n"].concat()
    );

    let output = fixture
        .run_cargo_like_upstream("lzma", &["-dcf"], b"data")
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(output.stdout_raw, b"data");

    let output = fixture
        .run_cargo_like_upstream("lzma", &["-dc"], b"data")
        .await;
    assert!(!output.status.success());
    assert_eq!(output.stderr, "lzma: (stdin): File format not recognized\n");
});

// Test that the LZMA1 dictionary size is adjusted for the `.lzma` format like upstream.
add_test!(lzma1_dictionary_size_is_adjusted_to_limit, async {
    let data = generated_text();
    let mut fixture = Fixture::with_file("input", b"");

    let output = fixture
        .run_cargo_like_upstream("lzma", &["-9", "-M", "50MiB", "-c"], &data)
        .await;
    assert!(output.status.success());
    assert_eq!(
        output.stderr,
        "lzma: Adjusted LZMA1 dictionary size from 64 MiB to 4 MiB to not exceed the memory \
         usage limit of 50 MiB\n"
    );

    let explicit = fixture
        .run_with_stdin_raw(
            BinaryType::cargo("lzma"),
            &["--lzma1=preset=9,dict=4MiB", "-c"],
            &data,
        )
        .await;
    assert!(explicit.status.success(), "{}", explicit.stderr);
    assert!(explicit.stdout_raw == output.stdout_raw);
});

// Test that `--memlimit-compress` and `--no-adjust` are accepted and applied like upstream.
add_test!(no_adjust_fails_if_limit_is_too_low, async {
    let data = generated_text();
    let mut fixture = Fixture::with_file("input", b"");

    let output = fixture
        .run_cargo_like_upstream(
            "lzma",
            &["--no-adjust", "-9", "--memlimit-compress=50MiB", "-c"],
            &data,
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw.is_empty());
    assert_eq!(
        output.stderr,
        "lzma: Memory usage limit is too low for the given filter setup.\n\
         lzma: 674 MiB of memory is required. The limit is 50 MiB.\n"
    );

    let output = fixture
        .run_cargo_like_upstream("lzma", &["-9", "--memlimit-compress=50MiB", "-c"], &data)
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(
        output.stderr,
        "lzma: Adjusted LZMA1 dictionary size from 64 MiB to 4 MiB to not exceed the memory \
         usage limit of 50 MiB\n"
    );
});

// Test that memory usage limits and numbers of threads are parsed like upstream, including
// percentages and `max`, and that invalid values are reported like upstream.
add_test!(memory_limits_and_threads_are_parsed, async {
    let data = generated_text();
    let mut fixture = Fixture::with_file("input", b"");

    for args in [
        &["-M", "50%"][..],
        &["--memlimit-compress=max", "-T", "max"],
        &["--memlimit-compress=1Gi", "--memlimit-decompress=1%"],
    ] {
        let output = fixture
            .run_cargo_like_upstream("lzma", &[args, &["-c"]].concat(), &data)
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
    }

    for (args, expected) in [
        (
            &["--memlimit-compress=bogus"][..],
            "lzma: bogus: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-M", "1T"],
            "lzma: T: Invalid multiplier suffix\n\
             lzma: Valid suffixes are 'KiB' (2^10), 'MiB' (2^20), and 'GiB' (2^30).\n",
        ),
        (
            &["--memlimit-mt-decompress=101%"],
            "lzma: Value of the option 'memlimit-mt-decompress%' must be in the range [1, 100]\n",
        ),
    ] {
        let output = fixture
            .run_cargo_like_upstream("lzma", &[args, &["-c"]].concat(), &data)
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout_raw.is_empty(), "{args:?}");
        assert_eq!(output.stderr, expected, "{args:?}");
    }
});

// Test that the presets, `-e` and `--lzma1` apply in command line order like upstream, so
// that a later preset or `-e` forgets the options of `--lzma1`, with byte-identical output.
add_test!(lzma1_and_presets_follow_command_line_order, async {
    let data = generated_text();
    let mut fixture = Fixture::with_file("input", b"");

    for args in [
        &["--lzma1=lc=4", "-9"][..],
        &["-9", "--lzma1=lc=4"],
        &["--lzma1=preset=1", "-e"],
        &["-e", "--lzma1=preset=1"],
        &["-1", "-9"],
        &["-9", "--lzma1", "-e"],
    ] {
        let args = [args, &["-c"]].concat();
        let output = fixture.run_cargo_like_upstream("lzma", &args, &data).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
    }
});

// Test that `--lzma1` takes its options only after `=` like upstream, so that the next
// argument is a file.
add_test!(lzma1_options_require_equals, async {
    const FILE_NAME: &str = "lc=4";

    let mut fixture = Fixture::with_file(FILE_NAME, SAMPLE_TEXT.as_bytes());
    let output = fixture
        .run_cargo_like_upstream("lzma", &["-c", "--lzma1", &fixture.path(FILE_NAME)], b"")
        .await;
    assert!(output.status.success(), "{}", output.stderr);
});

// Test that the error of the first invalid option on the command line is reported like
// upstream.
add_test!(first_invalid_option_is_reported, async {
    let mut fixture = Fixture::with_file("input", b"");

    for (args, message) in [
        (
            &["--lzma1=foo", "-T", "x"][..],
            "lzma: foo: Options must be 'name=value' pairs separated with commas\n",
        ),
        (
            &["-T", "x", "--lzma1=foo"],
            "lzma: x: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-S", "a/b", "-M", "x"],
            "lzma: a/b: Invalid filename suffix\n",
        ),
    ] {
        let args = [args, &["-c"]].concat();
        let output = fixture
            .run_cargo_like_upstream("lzma", &args, b"data")
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(output.stderr, message, "{args:?}");
    }
});

// Test that the last of the options that set the memory usage limit for compression wins,
// and that `-M` and `-T` may be given more than once, like upstream.
add_test!(last_memlimit_option_wins, async {
    let data = generated_text();
    let mut fixture = Fixture::with_file("input", b"");

    for args in [
        &["--memlimit-compress=1MiB", "-M", "50MiB"][..],
        &["-M", "1MiB", "-M", "50MiB", "-T1", "-T2"],
    ] {
        let output = fixture
            .run_cargo_like_upstream("lzma", &[&["-9", "-c"], args].concat(), &data)
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(
            output.stderr,
            "lzma: Adjusted LZMA1 dictionary size from 64 MiB to 4 MiB to not exceed the \
             memory usage limit of 50 MiB\n",
            "{args:?}"
        );
    }

    let output = fixture
        .run_cargo_like_upstream(
            "lzma",
            &["-9", "-c", "-M", "50MiB", "--memlimit-compress=1MiB"],
            &data,
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        "lzma: Memory usage limit is too low for the given filter setup.\n\
         lzma: 13 MiB of memory is required. The limit is 1 MiB.\n"
    );
});
