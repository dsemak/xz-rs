use crate::add_test;
use crate::common::Fixture;
use crate::xz::options::getopt;

/// Text of `lzmainfo --help` when it is invoked as `lzmainfo`.
const HELP: &str = "Usage: lzmainfo [--help] [--version] [FILE]...\n\
                    Show information stored in the .lzma file header.\n\
                    With no FILE, or when FILE is -, read standard input.\n";

// Test that, like upstream, the long options may be abbreviated and that the first of
// `--help` and `--version` wins.
add_test!(help_and_version, async {
    let mut fixture = Fixture::with_files(&[], &[]);

    for args in [
        &["--help"][..],
        &["--he"],
        &["--help", "--version"],
        &["a", "--h"],
    ] {
        let output = fixture.run_cargo("lzmainfo", args).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout, HELP, "{args:?}");
        assert_eq!(output.stderr, "", "{args:?}");
    }

    for args in [&["--version"][..], &["--v"], &["--version", "--help"]] {
        let output = fixture.run_cargo("lzmainfo", args).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(
            output.stdout,
            format!("lzmainfo (xz-rs) {}\n", env!("CARGO_PKG_VERSION")),
            "{args:?}"
        );
    }
});

// Test that, like upstream, invalid options are reported like `getopt_long()` does, without
// showing any file.
add_test!(invalid_options_are_reported, async {
    let mut fixture = Fixture::with_files(&[], &[]);

    for args in [
        &["-V"][..],
        &["-h"],
        &["--bogus"],
        &["--version=1"],
        &["--help=x"],
        &["nope", "-x"],
    ] {
        let output = fixture.run_cargo_like_upstream("lzmainfo", args, b"").await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(output.stdout, "", "{args:?}");
        assert!(output.stderr.starts_with("lzmainfo: "), "{args:?}");
        assert_eq!(output.stderr.lines().count(), 1, "{args:?}");
    }
});

// Test that, like upstream, the BSD C library calls an unknown short option illegal rather
// than invalid if `POSIXLY_CORRECT` is set, even to an empty value.
add_test!(invalid_options_with_posixly_correct, async {
    let mut fixture = Fixture::with_files(&[], &[]);

    for value in ["1", ""] {
        for (args, bsd, gnu) in [
            (&["-x"][..], "illegal option -- x", "invalid option -- 'x'"),
            (&["-M"], "illegal option -- M", "invalid option -- 'M'"),
        ] {
            let output = fixture
                .run_cargo_like_upstream_with_env(
                    "lzmainfo",
                    args,
                    b"",
                    &[("POSIXLY_CORRECT", value)],
                )
                .await;
            assert_eq!(output.status.code(), Some(1), "{args:?}");
            assert_eq!(output.stdout, "", "{args:?}");
            assert_eq!(output.stderr, getopt("lzmainfo", bsd, gnu), "{args:?}");
        }
    }
});

// Test that, like upstream, the options end at the first file name if `POSIXLY_CORRECT` is
// set, and at `--` otherwise.
add_test!(options_end_at_first_file_or_double_dash, async {
    let mut fixture = Fixture::with_files(&[], &[]);
    let nope = fixture.path("nope");

    let output = fixture
        .run_cargo_like_upstream_with_env(
            "lzmainfo",
            &[&nope, "--help"],
            b"",
            &[("POSIXLY_CORRECT", "1")],
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, "\n");
    assert_eq!(
        output.stderr,
        format!(
            "lzmainfo: {nope}: No such file or directory\n\
             lzmainfo: --help: No such file or directory\n"
        )
    );

    let output = fixture
        .run_cargo_like_upstream("lzmainfo", &["--", "--help"], b"")
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        "lzmainfo: --help: No such file or directory\n"
    );
});
