use xz_core::LiblzmaVersion;

use crate::add_test;
use crate::common::{generate_random_data, generated_text, Fixture};
use crate::xz::options::{getopt, LONG_OPTIONS_IN_CLUSTERS};
use crate::KB;

/// Text of `xzdec --help` when it is invoked as `xzdec`, like that of upstream without the
/// addresses for reporting bugs and of the home page of XZ Utils.
const HELP: &str = "\
Usage: xzdec [OPTION]... [FILE]...
Decompress files in the .xz format to standard output.

  -d, --decompress   (ignored, only decompression is supported)
  -k, --keep         (ignored, files are never deleted)
  -c, --stdout       (ignored, output is always written to standard output)
  -q, --quiet        specify *twice* to suppress errors
  -Q, --no-warn      (ignored, the exit status 2 is never used)
  -h, --help         display this help and exit
  -V, --version      display the version number and exit

With no FILE, or when FILE is -, read standard input.
";

/// Returns a fixture with the file `a.xz`, the compressed [`generated_text`].
async fn fixture_with_xz_file() -> Fixture {
    let mut fixture = Fixture::with_file("a", &generated_text());
    let a = fixture.path("a");
    let output = fixture.run_cargo("xz", &["-T1", &a]).await;
    assert!(output.status.success(), "{}", output.stderr);
    fixture
}

// Test xzdec with files compressed at different levels
add_test!(different_compression_levels, async {
    const FILE_NAME: &str = "levels.txt";

    let data = generate_random_data(KB);

    for level in [1, 6, 9] {
        let mut fixture = Fixture::with_file(FILE_NAME, &data);

        let file_path = fixture.path(FILE_NAME);
        let compressed_path = fixture.compressed_path(FILE_NAME);

        // Compress at specific level
        let output = fixture
            .run_cargo("xz", &[&format!("-{level}"), &file_path])
            .await;
        assert!(output.status.success());

        // xzdec should decompress any level
        let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
        assert!(output.status.success(), "Failed for level {level}");
        assert!(output.stdout_raw == data);
    }
});

// Test xzdec with extreme compression
add_test!(extreme_compression, async {
    const FILE_NAME: &str = "extreme.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress with extreme mode
    let output = fixture.run_cargo("xz", &["-e", "-9", &file_path]).await;
    assert!(output.status.success());

    // xzdec should decompress
    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// Test xzdec with threaded compression
add_test!(threaded_compression, async {
    const FILE_NAME: &str = "threaded.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress with multiple threads
    let output = fixture.run_cargo("xz", &["-T4", &file_path]).await;
    assert!(output.status.success());

    // xzdec should decompress
    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// Test xzdec has minimal options (should reject most xz options)
add_test!(minimal_options, async {
    const FILE_NAME: &str = "minimal.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // xzdec should work with just the file argument
    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// Test xzdec with no arguments (reads from stdin, should fail with empty input)
add_test!(no_arguments, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    // xzdec without arguments reads from empty stdin - should fail
    let output = fixture.run_cargo("xzdec", &[]).await;
    assert!(!output.status.success());
});

// Test xzdec can decompress files compressed with memory limits
add_test!(memory_limited_compression, async {
    const FILE_NAME: &str = "memlimit.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress with a memory limit that the default preset meets only with a smaller
    // dictionary.
    let output = fixture.run_cargo("xz", &["-M", "50MiB", &file_path]).await;
    assert!(output.status.success());

    // xzdec should decompress
    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// Test that, like upstream, `-h` and `-V` print the same texts as their long options, which
// may be abbreviated, and that the first of them wins without parsing the rest.
add_test!(help_and_version_first_one_wins, async {
    let mut fixture = Fixture::with_files(&[], &[]);

    for args in [
        &["-h"][..],
        &["--help"],
        &["--he"],
        &["-qq", "-h", "-x"],
        &["nope", "--h", "-V"],
    ] {
        let output = fixture.run_cargo("xzdec", args).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout, HELP, "{args:?}");
        assert_eq!(output.stderr, "", "{args:?}");
    }

    let version = format!(
        "xzdec (xz-rs) {}\nliblzma {LiblzmaVersion}\n",
        env!("CARGO_PKG_VERSION")
    );
    for args in [&["-V"][..], &["--version"], &["--vers"], &["-Vh"]] {
        let output = fixture.run_cargo("xzdec", args).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout, version, "{args:?}");
        assert_eq!(output.stderr, "", "{args:?}");
    }
});

// Test that, like upstream, the options of xz that xzdec lacks, including the memory usage
// limit, and arguments of options are reported like `getopt_long()` does, even after `-qq`.
add_test!(invalid_options_are_reported_like_getopt, async {
    let mut fixture = fixture_with_xz_file().await;
    let a = fixture.compressed_path("a");

    for (args, bsd, gnu) in [
        (&["-x"][..], "invalid option -- x", "invalid option -- 'x'"),
        (&["-T4"], "invalid option -- T", "invalid option -- 'T'"),
        (
            &["-qq", "-v"],
            "invalid option -- v",
            "invalid option -- 'v'",
        ),
        (
            &["-x", "-h"],
            "invalid option -- x",
            "invalid option -- 'x'",
        ),
        (&["-M1MiB"], "invalid option -- M", "invalid option -- 'M'"),
        (
            &["--memlimit=1MiB"],
            "unrecognized option `--memlimit=1MiB'",
            "unrecognized option '--memlimit=1MiB'",
        ),
        (
            &["--memory", "1MiB"],
            "unrecognized option `--memory'",
            "unrecognized option '--memory'",
        ),
        (
            &["--verbose"],
            "unrecognized option `--verbose'",
            "unrecognized option '--verbose'",
        ),
        (
            &["--help=x"],
            "option `--help' doesn't allow an argument",
            "option '--help' doesn't allow an argument",
        ),
        (
            &["--kee=1"],
            "option `--kee' doesn't allow an argument",
            "option '--keep' doesn't allow an argument",
        ),
        (&[&a, "-x"], "invalid option -- x", "invalid option -- 'x'"),
    ] {
        let output = fixture.run_cargo_like_upstream("xzdec", args, b"").await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout_raw.is_empty(), "{args:?}");
        assert_eq!(output.stderr, getopt("xzdec", bsd, gnu), "{args:?}");
    }
});

// Test that, like upstream, the BSD C library calls an unknown short option illegal rather
// than invalid if `POSIXLY_CORRECT` is set, and words the other messages the same.
add_test!(invalid_options_with_posixly_correct, async {
    let mut fixture = fixture_with_xz_file().await;

    for (args, bsd, gnu) in [
        (&["-x"][..], "illegal option -- x", "invalid option -- 'x'"),
        (&["-M1MiB"], "illegal option -- M", "invalid option -- 'M'"),
        (&["-T2"], "illegal option -- T", "invalid option -- 'T'"),
        (&["-cdx"], "illegal option -- x", "invalid option -- 'x'"),
        (
            &["--memory", "1MiB"],
            "unrecognized option `--memory'",
            "unrecognized option '--memory'",
        ),
    ] {
        let output = fixture
            .run_cargo_like_upstream_with_env("xzdec", args, b"", &[("POSIXLY_CORRECT", "1")])
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout_raw.is_empty(), "{args:?}");
        assert_eq!(output.stderr, getopt("xzdec", bsd, gnu), "{args:?}");
    }
});

// Test that, like upstream, the options of xz that xzdec ignores are accepted abbreviated.
add_test!(ignored_options_may_be_abbreviated, async {
    let mut fixture = fixture_with_xz_file().await;
    let a = fixture.compressed_path("a");

    let output = fixture
        .run_cargo_like_upstream(
            "xzdec",
            &[
                "--decomp", "--st", "--to", "--un", "--k", "--no", "--qu", "-dkcQ", &a,
            ],
            b"",
        )
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert!(output.stdout_raw == generated_text());
});

// Test that, like upstream with the C library of Apple, a `-` in a cluster of short options
// starts a long option named by the rest of the cluster, and that one that ends the cluster
// is rejected without a message. Elsewhere, like with GNU, it is an invalid short option.
add_test!(long_options_in_short_option_clusters, async {
    let mut fixture = fixture_with_xz_file().await;
    let a = fixture.compressed_path("a");

    let apple = LONG_OPTIONS_IN_CLUSTERS;
    let output = fixture
        .run_cargo_like_upstream("xzdec", &["-c-keep", "-q-stdout", &a], b"")
        .await;
    if apple {
        assert!(output.status.success(), "{}", output.stderr);
        assert!(output.stdout_raw == generated_text());
    } else {
        assert_eq!(output.status.code(), Some(1));
        let invalid = getopt("xzdec", "invalid option -- -", "invalid option -- '-'");
        assert_eq!(output.stderr, invalid);
    }

    for (args, message) in [
        (&["-c-bogus"][..], "unrecognized option `--bogus'"),
        (&["-q-help=1"], "option `--help' doesn't allow an argument"),
        (&["-d-", "-h"], ""),
    ] {
        let output = fixture.run_cargo_like_upstream("xzdec", args, b"").await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout_raw.is_empty(), "{args:?}");
        let expected = if !apple {
            getopt("xzdec", "invalid option -- -", "invalid option -- '-'")
        } else if message.is_empty() {
            String::new()
        } else {
            format!("xzdec: {message}\n")
        };
        assert_eq!(output.stderr, expected, "{args:?}");
    }
});

// Test that, like upstream, the options end at `--`, or at the first file if
// `POSIXLY_CORRECT` is set, so that the files are decompressed until one can't be opened.
add_test!(options_end_at_double_dash_or_first_file, async {
    let mut fixture = fixture_with_xz_file().await;
    let a = fixture.compressed_path("a");

    let output = fixture
        .run_cargo_like_upstream_with_env(
            "xzdec",
            &[&a, "-d", &a],
            b"",
            &[("POSIXLY_CORRECT", "1")],
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw == generated_text());
    assert_eq!(output.stderr, "xzdec: -d: No such file or directory\n");

    let output = fixture
        .run_cargo_like_upstream("xzdec", &["--", "-h"], b"")
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw.is_empty());
    assert_eq!(output.stderr, "xzdec: -h: No such file or directory\n");
});

// Test that, like upstream, a file with an empty name fails to be opened instead of being
// skipped like with xz.
add_test!(empty_filename_fails_to_open, async {
    let mut fixture = fixture_with_xz_file().await;
    let a = fixture.compressed_path("a");

    let output = fixture
        .run_cargo_like_upstream("xzdec", &[&a, "", &a], b"")
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw == generated_text());
    assert_eq!(output.stderr, "xzdec: : No such file or directory\n");
});
