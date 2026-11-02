use crate::add_test;
use crate::common::Fixture;

use super::sample_fixture;

// Test that `--help` exits successfully and prints usage text, which unlike that of upstream
// doesn't end with where to report bugs.
add_test!(help_option_prints_usage, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let out = fixture
        .run_cargo_with_env("xzgrep", &["--help"], &[("GREP", "")])
        .await;
    assert!(out.status.success());
    assert!(out.stdout.starts_with("Usage: xzgrep "), "{}", out.stdout);
    assert!(
        out.stdout
            .ends_with("\n\nOPTIONs are the same as for 'grep'.\n\n"),
        "{}",
        out.stdout
    );
});

// Test that `--version` exits successfully and, unlike upstream, names this implementation.
add_test!(version_option_succeeds, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let out = fixture.run_cargo("xzgrep", &["--version"]).await;
    assert!(out.status.success());
    assert_eq!(
        out.stdout,
        format!("xzgrep (xz-rs) {}\n", env!("CARGO_PKG_VERSION"))
    );
});

// Options that take a separate argument must be forwarded to grep together with it instead
// of the argument becoming the pattern.
add_test!(options_with_separate_argument_match_upstream, async {
    let (mut fixture, _, xz) = sample_fixture().await;

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["-A", "1", "one", &xz], b"")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "one\ntwo\n");

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["--max-count", "1", "-i", "two", &xz], b"")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "two\n");

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["-e", "three", "--regexp", "one", &xz], b"")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "one\nthree\n");
});

// Clustered short options must be split so that `-e` gets its argument and `-H` is handled
// by the wrapper.
add_test!(clustered_short_options_match_upstream, async {
    let (mut fixture, _, xz) = sample_fixture().await;

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["-ie", "two", &xz], b"")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "two\nTwo\n");

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["-Hn", "two", &xz], b"")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, format!("{xz}:2:two\n"));

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["-hn", "two", &xz, &xz], b"")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "2:two\n2:two\n");

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["-1F", "three", &xz], b"")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "two\nthree\nTwo\n");
});

// A lone operand is the pattern even if it looks like a file name.
add_test!(lone_operand_is_pattern, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["dir/file.xz"], b"a dir/file.xz b\n")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "a dir/file.xz b\n");
});

// Options that upstream doesn't support are rejected, also within a cluster.
add_test!(unsupported_options_are_rejected, async {
    let (mut fixture, _, xz) = sample_fixture().await;

    for option in ["-r", "-ir", "--include=*.xz"] {
        let out = fixture.run_cargo("xzgrep", &[option, "two", &xz]).await;
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        let expected = if option == "-ir" { "-r" } else { option };
        assert!(
            out.stderr
                .ends_with(&format!(": {expected}: Option not supported\n")),
            "{}",
            out.stderr
        );
    }
});

// `-l` and `-L` print the names of the files like upstream, also after a decompression
// error.
add_test!(files_with_and_without_matches_match_upstream, async {
    let (mut fixture, plain, xz) = sample_fixture().await;
    let missing = fixture.path("missing.xz");

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["-l", "two", &xz, &plain, &missing], b"")
        .await;
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, format!("{xz}\n{plain}\n"));

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["-L", "two", &xz, &missing], b"")
        .await;
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, format!("{missing}\n"));
});

// `GREP` may hold arguments in addition to the program.
add_test!(grep_env_with_arguments_matches_upstream, async {
    let (mut fixture, _, xz) = sample_fixture().await;

    let out = fixture
        .run_cargo_like_upstream_with_env("xzgrep", &["two", &xz], b"", &[("GREP", "grep -i")])
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "two\nTwo\n");
});

// Options after operands are options, unless `POSIXLY_CORRECT` is set.
add_test!(options_after_operands, async {
    let (mut fixture, _, xz) = sample_fixture().await;

    let out = fixture.run_cargo("xzgrep", &["two", &xz, "-n"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "2:two\n");

    let out = fixture
        .run_cargo_like_upstream_with_env(
            "xzgrep",
            &["two", &xz, "-n"],
            b"",
            &[("POSIXLY_CORRECT", "1")],
        )
        .await;
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, format!("{xz}:two\n"));
});

// Like upstream, whose `xz` reads its options from `XZ_DEFAULTS` and `XZ_OPT`, they apply to
// decompression, e.g. a memory usage limit or `--single-stream`, and errors in them are
// reported by `xz`.
add_test!(xz_options_from_environment_apply_like_upstream, async {
    let (mut fixture, _, xz) = sample_fixture().await;
    let stream = std::fs::read(&xz).unwrap();
    let concatenated = fixture.path("concatenated.xz");
    std::fs::write(&concatenated, [stream.as_slice(), &stream].concat()).unwrap();

    for (env, code, stdout) in [
        (("XZ_OPT", "--single-stream"), 0, "1\n"),
        (("XZ_DEFAULTS", "--single-stream"), 0, "1\n"),
        (("XZ_OPT", "--memlimit=1"), 2, "0\n"),
        (("XZ_DEFAULTS", "--bogus"), 2, "0\n"),
    ] {
        let out = fixture
            .run_cargo_like_upstream_with_env("xzgrep", &["-c", "two", &concatenated], b"", &[env])
            .await;
        assert_eq!(out.status.code(), Some(code), "{env:?}: {}", out.stderr);
        assert_eq!(out.stdout, stdout, "{env:?}");
        assert_eq!(out.stderr.is_empty(), code == 0, "{env:?}: {}", out.stderr);
    }
});

// Like upstream, which runs `GREP` with `eval`, the shell parses it, so that it may hold
// quoted arguments, variable assignments or several commands.
#[cfg(unix)]
add_test!(grep_env_is_run_by_the_shell_like_upstream, async {
    let (mut fixture, _, xz) = sample_fixture().await;

    for (grep, stdout) in [
        ("grep -e 'one' -e \"$(echo three)\"", "one\ntwo\nthree\n"),
        ("LC_ALL=C grep -i", "two\nTwo\n"),
        ("echo first; grep", "first\ntwo\n"),
    ] {
        let out = fixture
            .run_cargo_like_upstream_with_env("xzgrep", &["-e", "two", &xz], b"", &[("GREP", grep)])
            .await;
        assert_eq!(out.status.code(), Some(0), "{grep}: {}", out.stderr);
        assert_eq!(out.stdout, stdout, "{grep}");
        assert_eq!(out.stderr, "", "{grep}");
    }

    // The shell reports that a command made only of the arguments cannot be found.
    let out = fixture
        .run_cargo_with_env("xzgrep", &["two", &xz], &[("GREP", " ")])
        .await;
    assert_eq!(out.status.code(), Some(127), "{}", out.stderr);
    assert!(out.stderr.contains("-e: "), "{}", out.stderr);
});

// Like upstream, which falls back to prefixing the output of `grep` with `sed` if `grep`
// doesn't support `--label`, the lines are prefixed with the file names as they are given,
// special characters included, and the exit status is that of `grep` unless decompressing
// fails. The diagnostics of `xz` are translated, hence the C locale.
#[cfg(unix)]
add_test!(grep_without_label_support_gets_prefixed_output, async {
    use std::path::Path;

    use crate::common::write_script;

    let (mut fixture, plain, xz) = sample_fixture().await;
    let grep = fixture.path("grep-without-label");
    write_script(
        Path::new(&grep),
        "case \"$*\" in *--label*) exit 2;; esac\nexec grep \"$@\"\n",
    );
    let special = fixture.path("a&b|c\\d\ne.xz");
    std::fs::copy(&xz, &special).unwrap();
    let missing = fixture.path("missing.xz");
    let compressed = std::fs::read(&xz).unwrap();

    for (args, code, stdout) in [
        (
            vec!["-n", "two", &xz, &plain],
            0,
            format!("{xz}:2:two\n{plain}:2:two\n"),
        ),
        (
            vec!["-c", "o", "-", &special],
            0,
            format!("-:3\n{special}:3\n"),
        ),
        (vec!["-H", "Two", &xz], 0, format!("{xz}:Two\n")),
        (vec!["-H", "four", &xz, &plain], 1, String::new()),
        (vec!["-H", "two", &missing, &xz], 2, format!("{xz}:two\n")),
    ] {
        let out = fixture
            .run_cargo_like_upstream_with_env(
                "xzgrep",
                &args,
                &compressed,
                &[("GREP", &grep), ("LC_ALL", "C")],
            )
            .await;
        assert_eq!(out.status.code(), Some(code), "{args:?}: {}", out.stderr);
        assert_eq!(out.stdout, stdout, "{args:?}");
        if code == 2 {
            let expected = format!("xz: {missing}: No such file or directory\n");
            assert_eq!(out.stderr, expected, "{args:?}");
        } else {
            assert_eq!(out.stderr, "", "{args:?}");
        }
    }
});

// Test that the names that upstream installs as links to xzgrep are installed, and that
// like upstream, they select the `grep` program by the name they are invoked with.
add_test!(installed_aliases_select_grep_like_upstream, async {
    let mut fixture = Fixture::with_file("a.txt", b"abc\na.c\naxc\nfoo|bar\nbar\n");
    let a = fixture.path("a.txt");
    let out = fixture.run_cargo("xz", &["-k", &a]).await;
    assert!(out.status.success(), "{}", out.stderr);
    let a = fixture.compressed_path("a.txt");

    for (name, count) in [
        ("lzgrep", "0"),
        ("xzegrep", "5"),
        ("lzegrep", "5"),
        ("xzfgrep", "0"),
        ("lzfgrep", "0"),
    ] {
        let out = fixture
            .run_cargo_like_upstream(name, &["-c", "a.c|bar", &a], b"")
            .await;
        assert_eq!(out.stdout, format!("{count}\n"), "{name}");
    }
    let out = fixture
        .run_cargo_like_upstream("lzfgrep", &["-c", "foo|bar", &a], b"")
        .await;
    assert_eq!(out.stdout, "1\n");
});
