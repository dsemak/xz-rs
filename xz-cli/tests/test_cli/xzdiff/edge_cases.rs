use super::write_xz;
use crate::add_test;
use crate::common::{BinaryType, Fixture, Vector};

// Test that a missing input file yields exit code 2 (upstream `xzdiff` contract).
add_test!(missing_operand_yields_exit_2, async {
    const FILE: &str = "present.txt";
    let contents = b"hello\n";

    let mut fixture = Fixture::with_file(FILE, contents);

    let out = fixture.run_cargo("xz", &[&fixture.path(FILE)]).await;
    assert!(out.status.success());

    let present_xz = fixture.compressed_path(FILE);
    let missing = fixture.path("missing.xz");
    let out = fixture.run_cargo("xzdiff", &[&present_xz, &missing]).await;
    assert!(out.status.code() == Some(2));
});

// Test that a single operand with an unknown suffix yields exit code 2.
add_test!(single_operand_unknown_suffix_is_error, async {
    const FILE: &str = "I want to vacation.zzz";
    let contents = b"data\n";

    let mut fixture = Fixture::with_file(FILE, contents);

    let out = fixture.run_cargo("xzdiff", &[&fixture.path(FILE)]).await;
    assert!(out.status.code() == Some(2));
});

// Test that, like upstream, an unsupported integrity check is no reason for `xzdiff` to fail:
// the warning that decompressing reports for it doesn't affect the comparison.
add_test!(unsupported_check_does_not_fail_comparison, async {
    const UNSUPPORTED: &str = "unsupported-check.xz";
    const SUPPORTED: &str = "good-1-check-crc32.xz";
    let mut fixture =
        Fixture::with_vectors(&[Vector::bundled(UNSUPPORTED), Vector::bundled(SUPPORTED)]);

    let out = fixture
        .run_cargo(
            "xzdiff",
            &[&fixture.path(UNSUPPORTED), &fixture.path(SUPPORTED)],
        )
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert!(out.stderr.is_empty(), "{}", out.stderr);
});

// A name with multibyte characters and no compression suffix is rejected like upstream
// instead of making xzdiff panic.
add_test!(multibyte_name_without_suffix_is_error, async {
    const FILE: &str = "€€";
    let mut fixture = Fixture::with_file(FILE, b"data\n");
    let path = fixture.path(FILE);

    let out = fixture
        .run_cargo_like_upstream("xzdiff", &[&path], b"")
        .await;
    assert_eq!(out.status.code(), Some(2), "{}", out.stderr);
    assert_eq!(
        out.stderr,
        format!("xzdiff: {path}: Unknown compressed file name suffix\n")
    );
});

// A single operand is compared to the file named like upstream does, with a multibyte name,
// a suffix preceded by `-` or a `.t*z` suffix.
#[cfg(unix)]
add_test!(single_operand_strips_suffixes_like_upstream, async {
    let mut fixture = Fixture::with_file("dummy", b"");
    for (name, expected) in [("€€.xz", "€€"), ("foo-xz", "foo"), ("foo.txz", "foo.tar")] {
        let path = fixture.path(name);
        write_xz(&mut fixture, &path, b"data\n").await;

        let out = fixture
            .run_cargo_like_upstream_with_env("xzdiff", &[&path], b"", &[("DIFF", "echo")])
            .await;
        assert_eq!(out.status.code(), Some(0), "{name}: {}", out.stderr);
        assert_eq!(
            out.stdout,
            format!("-- - {}\n", fixture.path(expected)),
            "{name}"
        );
    }
});

// Like upstream, suffixes are case-sensitive: a file whose suffix is in upper case is compared
// as is.
add_test!(upper_case_suffix_is_not_decompressed, async {
    let mut fixture = Fixture::with_file("plain", b"data\n");
    let plain = fixture.path("plain");
    let upper = fixture.path("data.XZ");
    write_xz(&mut fixture, &upper, b"data\n").await;

    let out = fixture
        .run_cargo_like_upstream("xzdiff", &["-s", &upper, &plain], b"")
        .await;
    assert_eq!(out.status.code(), Some(1), "{}", out.stderr);
});

// Like upstream (`xz -cdf`), a file whose name has a compression suffix but whose data is
// in an unknown format is compared as is when two files are given.
add_test!(plain_data_with_suffix_is_compared_as_is, async {
    const DATA: &[u8] = b"plain data\n";
    let mut fixture = Fixture::with_files(&["plain.xz", "plain"], &[DATA, DATA]);
    let (plain_xz, plain) = (fixture.path("plain.xz"), fixture.path("plain"));

    for args in [
        [&plain_xz, &plain],
        [&plain, &plain_xz],
        [&plain_xz, &plain_xz],
    ] {
        let args = [args[0].as_str(), args[1].as_str()];
        let out = fixture.run_cargo_like_upstream("xzdiff", &args, b"").await;
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", out.stderr);
        assert!(out.stdout.is_empty(), "{args:?}: {}", out.stdout);
    }
});

// Like upstream (`xz -cd`), the single operand must be compressed: data in an unknown format
// is an error.
add_test!(single_operand_with_plain_data_is_error, async {
    const DATA: &[u8] = b"plain data\n";
    let mut fixture = Fixture::with_files(&["plain.xz", "plain"], &[DATA, DATA]);
    let plain_xz = fixture.path("plain.xz");

    let out = fixture.run_cargo("xzdiff", &[&plain_xz]).await;
    assert_eq!(out.status.code(), Some(2), "{}", out.stderr);
    assert!(
        out.stderr
            .contains(&format!("xz: {plain_xz}: File format not recognized\n")),
        "{}",
        out.stderr
    );
});

// Unlike upstream, which compares the first file to empty input then, a second operand `-`
// stands for the decompressed standard input when the first file is compressed too.
add_test!(compressed_file_is_compared_to_standard_input, async {
    let mut fixture = Fixture::with_file("dummy", b"");
    let a_xz = fixture.path("a.xz");
    write_xz(&mut fixture, &a_xz, b"a\n").await;

    let out = fixture
        .run_with_stdin_raw(BinaryType::cargo("xzdiff"), &[&a_xz, "-"], b"a\n")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert!(out.stdout.is_empty(), "{}", out.stdout);
    assert!(out.stderr.is_empty(), "{}", out.stderr);
});

// Like a shell, a diff program that cannot be found is reported with exit status 127, also
// while files are being decompressed for it. The default `diff` is reported with the name of
// the tool, and a `DIFF` command by the shell that runs it, which like the shell running the
// upstream script prefixes its message with the path of the tool (`$0`).
add_test!(missing_diff_program_exits_with_127, async {
    let mut fixture = Fixture::with_files(&["a", "b"], &[b"a\n", b"b\n"]);
    let (a, b) = (fixture.path("a"), fixture.path("b"));
    let (a_xz, b_xz) = (fixture.path("a.xz"), fixture.path("b.xz"));
    write_xz(&mut fixture, &a_xz, b"a\n").await;
    write_xz(&mut fixture, &b_xz, b"b\n").await;
    let empty_dir = fixture.path("empty");
    std::fs::create_dir(&empty_dir).unwrap();

    for args in [[&a, &b], [&a_xz, &b], [&a_xz, &b_xz]] {
        let args = [args[0].as_str(), args[1].as_str()];
        let out = fixture
            .run_with_stdin_raw_env(
                BinaryType::cargo("xzdiff"),
                &args,
                b"",
                &[("PATH", &empty_dir)],
            )
            .await;
        assert_eq!(out.status.code(), Some(127), "{args:?}: {}", out.stderr);
        assert_eq!(out.stderr, "xzdiff: diff: command not found\n", "{args:?}");

        #[cfg(unix)]
        for program in ["xz-rs-no-such-diff", "/nonexistent/diff"] {
            let out = fixture
                .run_with_stdin_raw_env(
                    BinaryType::cargo("xzdiff"),
                    &args,
                    b"",
                    &[("DIFF", program)],
                )
                .await;
            assert_eq!(out.status.code(), Some(127), "{args:?}: {}", out.stderr);
            assert!(
                out.stderr.starts_with("xzdiff: ") && out.stderr.contains(program),
                "{args:?}: {}",
                out.stderr
            );
        }
    }
});
