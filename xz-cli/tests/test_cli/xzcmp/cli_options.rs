use super::write_xz;
use crate::add_test;
use crate::common::Fixture;

// Test that `--help` exits successfully and prints usage text.
add_test!(help_option_prints_usage, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let out = fixture.run_cargo("xzcmp", &["--help"]).await;
    assert!(out.status.success());
    assert!(out.stdout.contains("Usage:"));
});

// Test that `--version` exits successfully.
add_test!(version_option_succeeds, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let out = fixture.run_cargo("xzcmp", &["--version"]).await;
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
            .run_cargo_like_upstream_with_env("xzcmp", &args, b"", &[env])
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

// Like upstream, which runs `CMP` with `eval`, the shell parses it, so that it may hold
// quoted arguments, variable assignments or several commands, and an empty `CMP` selects
// `cmp`.
#[cfg(unix)]
add_test!(cmp_env_is_run_by_the_shell_like_upstream, async {
    let mut fixture = Fixture::with_file("b", b"a\nX\n");
    let b = fixture.path("b");
    let a_xz = fixture.path("a.xz");
    write_xz(&mut fixture, &a_xz, b"a\nb\n").await;

    // The messages of `cmp` differ between implementations and GNU cmp translates them, so
    // they are printed in the C locale and only output that doesn't depend on the
    // implementation is checked here, while all output is compared with upstream.
    for (command, code, expected) in [
        ("LC_ALL=C cmp -s", 1, Some("")),
        ("quiet=-s; cmp \"$quiet\"", 1, Some("")),
        ("echo 1; cmp -s", 1, Some("1\n")),
        ("", 1, None),
    ] {
        let out = fixture
            .run_cargo_like_upstream_with_env(
                "xzcmp",
                &[&a_xz, &b],
                b"",
                &[("CMP", command), ("LC_ALL", "C")],
            )
            .await;
        assert_eq!(out.status.code(), Some(code), "{command}: {}", out.stderr);
        match expected {
            Some(expected) => assert_eq!(out.stdout, expected, "{command}"),
            None => assert!(out.stdout.contains(" differ"), "{command}"),
        }
        assert_eq!(out.stderr, "", "{command}");
    }
});

// Test that `lzcmp`, which upstream installs as a link to xzdiff that compares like xzcmp
// when invoked by that name, is installed and compares like `cmp`.
add_test!(lzcmp_compares_like_xzcmp, async {
    let mut fixture = Fixture::with_files(&[], &[]);
    let [a, b] = ["a.xz", "b.xz"].map(|f| fixture.path(f));
    write_xz(&mut fixture, &a, b"same\nfirst\n").await;
    write_xz(&mut fixture, &b, b"same\nsecond\n").await;

    let out = fixture.run_cargo("lzcmp", &[&a, &a]).await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "");

    let lzcmp = fixture.run_cargo("lzcmp", &["-s", &a, &b]).await;
    let xzcmp = fixture.run_cargo("xzcmp", &["-s", &a, &b]).await;
    assert_eq!(lzcmp.status.code(), Some(1), "{}", lzcmp.stderr);
    assert!(lzcmp == xzcmp);
    let lzcmp = fixture.run_cargo("lzcmp", &[&a, &b]).await;
    assert!(lzcmp.stdout.contains("differ"), "{}", lzcmp.stdout);
});
