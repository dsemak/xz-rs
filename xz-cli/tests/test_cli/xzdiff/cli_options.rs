use super::write_xz;
use crate::add_test;
use crate::common::{find_upstream_binary, BinaryType, Fixture};

/// The names that upstream installs the `xzdiff` script as, with the program each one
/// compares the files with.
const NAMES: [(&str, &str); 4] = [
    ("xzdiff", "diff"),
    ("lzdiff", "diff"),
    ("xzcmp", "cmp"),
    ("lzcmp", "cmp"),
];

// Test that `--help` exits successfully and prints usage text.
add_test!(help_option_prints_usage, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let out = fixture.run_cargo("xzdiff", &["--help"]).await;
    assert!(out.status.success());
    assert!(out.stdout.contains("Usage:"));
});

// Test that `--version` exits successfully.
add_test!(version_option_succeeds, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let out = fixture.run_cargo("xzdiff", &["--version"]).await;
    assert!(out.status.success());
});

// Like upstream, whose `xz` reads its options from `XZ_DEFAULTS` and `XZ_OPT`, they apply to
// decompression, e.g. a memory usage limit or `--single-stream`, and errors in them are
// reported by `xz`.
add_test!(xz_options_from_environment_apply_like_upstream, async {
    let mut fixture = Fixture::with_file("a", b"a\n");
    let a = fixture.path("a");
    let (a_xz, aa_xz) = (fixture.path("a.xz"), fixture.path("aa.xz"));
    write_xz(&mut fixture, &a_xz, b"a\n").await;
    let stream = std::fs::read(&a_xz).unwrap();
    std::fs::write(&aa_xz, [stream.as_slice(), &stream].concat()).unwrap();

    for (args, env, code) in [
        ([&aa_xz, &a], ("XZ_OPT", "--single-stream"), 0),
        ([&a_xz, &aa_xz], ("XZ_DEFAULTS", "--single-stream"), 0),
        ([&a_xz, &a], ("XZ_OPT", "--memlimit=1"), 2),
        ([&a_xz, &a], ("XZ_DEFAULTS", "--bogus"), 2),
    ] {
        let args = [args[0].as_str(), args[1].as_str()];
        let out = fixture
            .run_cargo_like_upstream_with_env("xzdiff", &args, b"", &[env])
            .await;
        assert_eq!(out.status.code(), Some(code), "{env:?}: {}", out.stderr);
        if code == 0 {
            assert_eq!(out.stdout, "", "{env:?}");
            assert_eq!(out.stderr, "", "{env:?}");
        } else {
            assert!(out.stderr.starts_with("xz: "), "{env:?}: {}", out.stderr);
        }
    }
});

// Like upstream, which runs `DIFF` with `eval`, the shell parses it, so that it may hold
// quoted arguments, variable assignments or several commands, and an empty `DIFF` selects
// `diff`. The messages of GNU diff are translated, hence the C locale.
#[cfg(unix)]
add_test!(diff_env_is_run_by_the_shell_like_upstream, async {
    let mut fixture = Fixture::with_file("b", b"a\nX\n");
    let b = fixture.path("b");
    let a_xz = fixture.path("a.xz");
    write_xz(&mut fixture, &a_xz, b"a\nb\n").await;

    for (command, code, expected) in [
        ("LC_ALL=C diff", 1, "2c2\n< b\n---\n> X\n"),
        (
            "diff --label 'x y' --label z -u",
            1,
            "--- x y\n+++ z\n@@ -1,2 +1,2 @@\n a\n-b\n+X\n",
        ),
        ("", 1, "2c2\n< b\n---\n> X\n"),
        ("echo 1; diff -q", 1, "1\nFiles - and {b} differ\n"),
    ] {
        let out = fixture
            .run_cargo_like_upstream_with_env(
                "xzdiff",
                &[&a_xz, &b],
                b"",
                &[("DIFF", command), ("LC_ALL", "C")],
            )
            .await;
        assert_eq!(out.status.code(), Some(code), "{command}: {}", out.stderr);
        assert_eq!(out.stdout, expected.replace("{b}", &b), "{command}");
        assert_eq!(out.stderr, "", "{command}");
    }
});

// Test that `lzdiff`, which upstream installs as a link to xzdiff, is installed and compares
// like `diff`.
add_test!(lzdiff_compares_like_xzdiff, async {
    let mut fixture = Fixture::with_files(&[], &[]);
    let [a, b] = ["a.xz", "b.xz"].map(|f| fixture.path(f));
    write_xz(&mut fixture, &a, b"same\nfirst\n").await;
    write_xz(&mut fixture, &b, b"same\nsecond\n").await;

    let out = fixture.run_cargo("lzdiff", &[&a, &b]).await;
    assert_eq!(out.status.code(), Some(1), "{}", out.stderr);
    assert_eq!(out.stdout, "2c2\n< first\n---\n> second\n");
});

/// Returns the usage of the program invoked as `name` that compares like `compare`, without
/// where to report bugs, which only upstream prints.
fn usage(name: &str, compare: &str) -> String {
    format!(
        "Usage: {name} [OPTION]... FILE1 [FILE2]\n\
Compare FILE1 to FILE2, using their uncompressed contents if they are\n\
compressed.  If FILE2 is omitted, then the files compared are FILE1 and\n\
FILE1 from which the compression format suffix has been stripped.\n\n\
Do comparisons like '{compare}' does.  OPTIONs are the same as for '{compare}'.\n\n"
    )
}

// Like upstream, the usage names the program by the name it is invoked with, and with the
// two spaces after the sentences. Upstream also prints where to report bugs.
add_test!(help_names_invoked_program_like_upstream, async {
    let mut fixture = Fixture::with_files(&[], &[]);
    let env = [("DIFF", ""), ("CMP", "")];

    for (name, compare) in NAMES {
        let out = fixture
            .run_with_stdin_raw_env(BinaryType::cargo(name), &["--help"], b"", &env)
            .await;
        assert_eq!(out.status.code(), Some(0), "{name}: {}", out.stderr);
        let expected = usage(name, compare);
        assert_eq!(out.stdout, expected, "{name}");

        if find_upstream_binary(name).is_some() {
            let upstream = fixture
                .run_with_stdin_raw_env(BinaryType::system(name), &["--help"], b"", &env)
                .await;
            assert_eq!(
                upstream.stdout,
                format!("{expected}Report bugs to <xz@tukaani.org>.\n"),
                "{name}"
            );
        }
    }
});

// Like upstream, the first of `--help` and `--version` is the one that counts, and the
// version names `xzdiff` or `xzcmp` by how the files are compared.
add_test!(first_of_help_and_version_wins_like_upstream, async {
    let mut fixture = Fixture::with_files(&[], &[]);
    let env = [("DIFF", ""), ("CMP", "")];

    for (name, compare) in NAMES {
        let version = format!("xz{compare} (xz-rs) {}\n", env!("CARGO_PKG_VERSION"));
        let usage = usage(name, compare);
        // Upstream prints its own version, and adds where to report bugs to the usage.
        let upstream_version = format!("xz{compare} (XZ Utils) ");
        let upstream_usage = format!("{usage}Report bugs to <xz@tukaani.org>.\n");
        for (args, expected, upstream_expected) in [
            (["--version", "--help"], &version, &upstream_version),
            (["--vers", "--h"], &version, &upstream_version),
            (["--help", "--version"], &usage, &upstream_usage),
        ] {
            let out = fixture
                .run_with_stdin_raw_env(BinaryType::cargo(name), &args, b"", &env)
                .await;
            assert_eq!(
                out.status.code(),
                Some(0),
                "{name} {args:?}: {}",
                out.stderr
            );
            assert_eq!(out.stdout, *expected, "{name} {args:?}");

            if find_upstream_binary(name).is_none() {
                continue;
            }
            let upstream = fixture
                .run_with_stdin_raw_env(BinaryType::system(name), &args, b"", &env)
                .await;
            assert_eq!(upstream.status.code(), Some(0), "{name} {args:?}");
            if expected == &version {
                assert!(
                    upstream.stdout.starts_with(upstream_expected.as_str())
                        && upstream.stdout.lines().count() == 1,
                    "{name} {args:?}: {}",
                    upstream.stdout
                );
            } else {
                assert_eq!(upstream.stdout, *upstream_expected, "{name} {args:?}");
            }
        }
    }
});

// Like upstream, whose messages are prefixed with `$0`, the name it is invoked with prefixes
// the messages, and the hint to run `--help` names it without its directory.
add_test!(messages_name_invoked_program_like_upstream, async {
    let mut fixture = Fixture::with_file("a.foo", b"a\n");
    let unknown = fixture.path("a.foo");

    for (name, _) in NAMES {
        let out = fixture.run_cargo_like_upstream(name, &[], b"").await;
        assert_eq!(out.status.code(), Some(2), "{name}");
        assert_eq!(
            out.stderr,
            format!("{name}: Invalid number of operands; try '{name} --help' for help\n")
        );

        let out = fixture
            .run_cargo_like_upstream(name, &[&unknown], b"")
            .await;
        assert_eq!(out.status.code(), Some(2), "{name}");
        assert_eq!(
            out.stderr,
            format!("{name}: {unknown}: Unknown compressed file name suffix\n")
        );
    }
});

// Like upstream, which is installed as links to one script, the name it is invoked with
// selects how the files are compared, whichever of our binaries runs: like `cmp` if the name
// contains `cmp` and like `diff` otherwise. The messages are prefixed with `argv[0]` as it
// is given, while the shell running the upstream script takes `$0` from the link.
#[cfg(unix)]
add_test!(invoked_name_selects_cmp_or_diff_like_upstream, async {
    use crate::common::LinkKind;

    let mut fixture = Fixture::with_files(&["p", "q"], &[b"x\n", b"y\n"]);
    let [p, q] = ["p", "q"].map(|f| fixture.path(f));

    // `-s` silences `cmp`, while `diff` reports identical files with it and still prints
    // the differences.
    for (binary, link, argv0, silent) in [
        ("xzdiff", "ocmpx", "./bin/ocmpx", true),
        ("xzdiff", "foo", "/no/such/dir/foo", false),
        ("xzcmp", "foo", "foo", false),
        ("lzcmp", "xzdiff", "xzdiff", false),
        ("lzdiff", "my-cmp", "my-cmp", true),
    ] {
        // The path of the link is unknown, so only the end of the messages of upstream is
        // checked.
        let mut runs = vec![(BinaryType::cargo(binary), argv0.to_owned(), true)];
        if find_upstream_binary("xzdiff").is_some() {
            runs.push((BinaryType::system("xzdiff"), format!("/{link}"), false));
        }
        for (program, prefix, exact) in runs {
            let out = fixture
                .run_link(
                    &program,
                    LinkKind::Symbolic,
                    link,
                    argv0,
                    &["-s", &p, &q],
                    b"",
                )
                .await;
            assert_eq!(out.status.code(), Some(1), "{argv0}: {}", out.stderr);
            assert_eq!(out.stdout.is_empty(), silent, "{argv0}: {}", out.stdout);

            let out = fixture
                .run_link(&program, LinkKind::Symbolic, link, argv0, &[], b"")
                .await;
            assert_eq!(out.status.code(), Some(2), "{argv0}");
            let message =
                format!("{prefix}: Invalid number of operands; try '{link} --help' for help\n");
            if exact {
                assert_eq!(out.stderr, message, "{argv0}");
            } else {
                assert!(out.stderr.ends_with(&message), "{argv0}: {}", out.stderr);
            }
        }
    }
});
