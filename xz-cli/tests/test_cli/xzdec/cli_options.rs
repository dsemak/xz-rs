use xz_pipeline::LiblzmaVersion;

use crate::add_test;
use crate::common::{generate_random_data, generated_text, Fixture};
use crate::xz::options::{getopt, LONG_OPTIONS_IN_CLUSTERS};
use crate::KB;

/// Text of `xzdec --help` when it is invoked as `xzdec`: upstream's text without the
/// bug-report address and the home page.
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

// Checks that xzdec decompresses files compressed at presets 1, 6 and 9.
add_test!(different_compression_levels, async {
    const FILE_NAME: &str = "levels.txt";

    let data = generate_random_data(KB);

    for level in [1, 6, 9] {
        let mut fixture = Fixture::with_file(FILE_NAME, &data);

        let file_path = fixture.path(FILE_NAME);
        let compressed_path = fixture.compressed_path(FILE_NAME);

        let output = fixture
            .run_cargo("xz", &[&format!("-{level}"), &file_path])
            .await;
        assert!(output.status.success());

        let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
        assert!(output.status.success(), "Failed for level {level}");
        assert!(output.stdout_raw == data);
    }
});

// Checks that xzdec decompresses a file compressed with `-e`.
add_test!(extreme_compression, async {
    const FILE_NAME: &str = "extreme.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-e", "-9", &file_path]).await;
    assert!(output.status.success());

    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// Checks that xzdec decompresses a file compressed with multiple threads.
add_test!(threaded_compression, async {
    const FILE_NAME: &str = "threaded.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-T4", &file_path]).await;
    assert!(output.status.success());

    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// Checks that xzdec decompresses a file given without options.
add_test!(minimal_options, async {
    const FILE_NAME: &str = "minimal.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// Checks that xzdec without arguments fails on empty standard input.
add_test!(no_arguments, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let output = fixture.run_cargo("xzdec", &[]).await;
    assert!(!output.status.success());
});

// Checks that xzdec decompresses a file compressed under a memory usage limit.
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

    let output = fixture.run_cargo("xzdec", &[&compressed_path]).await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// Checks that `-h` and `-V` match their (possibly abbreviated) long options, and that the
// first one wins without parsing the rest of the command line.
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

// Checks that xz options xzdec lacks, such as the memory usage limit, and unexpected option
// arguments are reported in `getopt_long()` wording, even after `-qq`.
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

// Checks that with `POSIXLY_CORRECT` the BSD wording calls an unknown short option
// "illegal" rather than "invalid", and other messages are unchanged.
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

// Checks that the xz options xzdec ignores are accepted in abbreviated form.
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

// Checks `-` inside a short option cluster. With Apple's libc it starts a long option named
// by the rest of the cluster, and a trailing one fails silently; elsewhere it is an invalid
// short option.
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

// Checks that options end at `--`, or at the first file with `POSIXLY_CORRECT`, and that
// files are decompressed until one fails to open.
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

// Checks that an empty file name fails to open instead of being skipped as in xz.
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
