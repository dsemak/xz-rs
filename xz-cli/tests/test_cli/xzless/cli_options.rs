use crate::add_test;
use crate::common::{BinaryType, Fixture};

// Test that `--help` exits successfully and prints usage text.
add_test!(help_option_prints_usage, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"pupupu");

    let out = fixture
        .run_cargo_with_env("xzless", &["--help"], &[("PAGER", "cat")])
        .await;
    assert!(out.status.success());
    assert!(out.stdout.contains("Usage:"));
});

// Test that `--version` exits successfully.
add_test!(version_option_succeeds, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"yayayay");

    let out = fixture
        .run_cargo_with_env("xzless", &["--version"], &[("PAGER", "cat")])
        .await;
    assert!(out.status.success());
});

/// Run `xzless` with `args` and `echo` as the pager, and return the words that it printed.
///
/// The arguments of the tests are chosen so that every `echo` prints them as they are.
async fn pager_words(fixture: &mut Fixture, args: &[&str]) -> Vec<String> {
    let out = fixture
        .run_cargo_with_env("xzless", args, &[("PAGER", "echo")])
        .await;
    assert!(out.status.success(), "{}", out.stderr);
    out.stdout.split_whitespace().map(str::to_owned).collect()
}

// Like upstream, only `--help` and `--version` themselves are handled by `xzless`: other long
// options are left to the pager, even if they start like these.
add_test!(only_exact_help_and_version_are_handled, async {
    let mut fixture = Fixture::with_file("a.txt", b"hello\n");

    let words = pager_words(&mut fixture, &["--hilite-search", "a.txt"]).await;
    assert_eq!(words, ["--hilite-search", "a.txt"]);

    let words = pager_words(&mut fixture, &["--vers", "a.txt"]).await;
    assert_eq!(words, ["--vers", "a.txt"]);

    let words = pager_words(&mut fixture, &["a.txt", "--help"]).await;
    assert_eq!(words, ["a.txt", "--help"]);
});

// Like upstream, the arguments are given to the pager as they are, so options can take their
// value from the next argument and `+cmd` is not taken for a file. Only the compressed files
// are replaced by their decompressed contents.
add_test!(pager_arguments_are_kept, async {
    let mut fixture = Fixture::with_file("a.txt", b"hello\n");
    let out = fixture
        .run_cargo("xz", &["-k", &fixture.path("a.txt")])
        .await;
    assert!(out.status.success());
    let a_xz = fixture.compressed_path("a.txt");

    let words = pager_words(&mut fixture, &["-p", "hello", "--tabs", "4", &a_xz]).await;
    assert_eq!(words.len(), 5, "{words:?}");
    assert_eq!(words[..4], ["-p", "hello", "--tabs", "4"]);
    assert_ne!(words[4], a_xz);

    let words = pager_words(&mut fixture, &["+2", "++/hello", "a.txt"]).await;
    assert_eq!(words, ["+2", "++/hello", "a.txt"]);

    let words = pager_words(&mut fixture, &["-N", "--", "a.txt"]).await;
    assert_eq!(words, ["-N", "--", "a.txt"]);
});

// Like `less`, an option that lacks its value is left for the pager to report instead of
// reading standard input.
add_test!(missing_option_value_is_left_to_pager, async {
    let mut fixture = Fixture::with_file("a.txt", b"hello\n");

    let words = pager_words(&mut fixture, &["-p"]).await;
    assert_eq!(words, ["-p"]);
});

// Like `less`, the value of an option ends where the characters valid for it end, and a
// missing number is reported without ending the scan, so a later option can take its value
// from the next argument and standard input is still read.
add_test!(option_values_end_like_less, async {
    let mut fixture = Fixture::with_file("stdin-anchor.txt", b"anchor");
    let compressed = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-c"], b"hi\n")
        .await;
    assert!(compressed.status.success());

    for option in ["-x4p", "--tabs=4p", "-bap"] {
        let out = fixture
            .run_with_stdin_raw_env(
                BinaryType::cargo("xzless"),
                &[option, "foo"],
                &compressed.stdout_raw,
                &[("PAGER", "echo")],
            )
            .await;
        assert!(out.status.success(), "{}", out.stderr);
        let words: Vec<&str> = out.stdout.split_whitespace().collect();
        assert_eq!(words.len(), 3, "{words:?}");
        assert_eq!(words[..2], [option, "foo"]);
        assert_ne!(words[2], "-");
    }
});
