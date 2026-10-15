use crate::add_test;
use crate::common::Fixture;

use super::sample_fixture;

// Test that `--help` exits successfully and prints usage text.
add_test!(help_option_prints_usage, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let out = fixture.run_cargo("xzgrep", &["--help"]).await;
    assert!(out.status.success());
    assert!(out.stdout.contains("Usage:"));
});

// Test that `--version` exits successfully.
add_test!(version_option_succeeds, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"dummy");

    let out = fixture.run_cargo("xzgrep", &["--version"]).await;
    assert!(out.status.success());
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
