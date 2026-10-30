use super::write_xz;
use crate::add_test;
use crate::common::Fixture;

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
