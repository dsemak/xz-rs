use super::write_xz;
use crate::add_test;
use crate::common::{BinaryType, Fixture};
#[cfg(unix)]
use crate::{common::generate_random_data, MB};

// Exits with 0 for equal and with 1 for different decompressed contents.
add_test!(exit_codes_equal_and_different, async {
    const SAME_1: &str = "same1.txt";
    const SAME_2: &str = "same2.txt";
    const DIFF: &str = "diff.txt";

    let same = b"same content\nsecond line\n";
    let different = b"same content\nDIFFERENT\n";

    let mut fixture = Fixture::with_files(&[SAME_1, SAME_2, DIFF], &[same, same, different]);

    let out = fixture.run_cargo("xz", &[&fixture.path(SAME_1)]).await;
    assert!(out.status.success());
    let out = fixture.run_cargo("xz", &[&fixture.path(SAME_2)]).await;
    assert!(out.status.success());
    let out = fixture.run_cargo("xz", &[&fixture.path(DIFF)]).await;
    assert!(out.status.success());

    let same1_xz = fixture.compressed_path(SAME_1);
    let same2_xz = fixture.compressed_path(SAME_2);
    let diff_xz = fixture.compressed_path(DIFF);

    let out = fixture.run_cargo("xzcmp", &[&same1_xz, &same2_xz]).await;
    assert!(out.status.success());

    let out = fixture.run_cargo("xzcmp", &[&same1_xz, &diff_xz]).await;
    assert!(out.status.code() == Some(1));
});

// A single operand is compared to the file without its compression suffix.
add_test!(single_operand_comparison, async {
    const FILE: &str = "one.txt";
    let contents = b"hello\n";

    let mut fixture = Fixture::with_file(FILE, contents);

    // Keep the original so the inferred second operand exists.
    let file_path = fixture.path(FILE);
    let out = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(out.status.success());

    let file_xz = fixture.compressed_path(FILE);
    let out = fixture.run_cargo("xzcmp", &[&file_xz]).await;
    assert!(out.status.success());
});

// Compressed stdin must be decompressed before cmp sees it.
add_test!(stdin_decompresses_before_cmp, async {
    const FILE: &str = "plain.txt";
    let contents = b"hello world\n";

    let mut fixture = Fixture::with_file(FILE, contents);
    let file_path = fixture.path(FILE);

    let compressed = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-c"], contents)
        .await;
    assert!(compressed.status.success());

    let out = fixture
        .run_with_stdin_raw(
            BinaryType::cargo("xzcmp"),
            &["-", &file_path],
            &compressed.stdout_raw,
        )
        .await;
    assert!(out.status.success());
});

// Uncompressed stdin is compared as is.
add_test!(stdin_plain_passes_through_to_cmp, async {
    const FILE: &str = "plain.txt";
    let contents = b"hello world\n";

    let mut fixture = Fixture::with_file(FILE, contents);
    let file_path = fixture.path(FILE);

    let out = fixture
        .run_with_stdin_raw(BinaryType::cargo("xzcmp"), &["-", &file_path], contents)
        .await;
    assert!(out.status.success(), "{}", out.stderr);

    let out = fixture
        .run_with_stdin_raw(
            BinaryType::cargo("xzcmp"),
            &["-", &file_path],
            b"hello there\n",
        )
        .await;
    assert_eq!(out.status.code(), Some(1), "{}", out.stderr);
});

// cmp reads a compressed file from stdin and the first of two compressed files from
// `/dev/fd/5`, so it names them `-` and `/dev/fd/5` instead of temporary file paths.
#[cfg(unix)]
add_test!(decompressed_files_are_named_dash_and_dev_fd, async {
    let mut fixture = Fixture::with_files(&["a", "b"], &[b"a\n", b"b\n"]);
    let (a, b) = (fixture.path("a"), fixture.path("b"));
    let (a_xz, b_xz) = (fixture.path("a.xz"), fixture.path("b.xz"));
    write_xz(&mut fixture, &a_xz, b"a\n").await;
    write_xz(&mut fixture, &b_xz, b"b\n").await;

    for (args, expected) in [
        ([&a_xz, &b], format!("-- - {b}\n")),
        ([&a, &b_xz], format!("-- {a} -\n")),
        ([&a_xz, &b_xz], "-- /dev/fd/5 -\n".to_string()),
        ([&a, &b], format!("-- {a} {b}\n")),
    ] {
        let args = [args[0].as_str(), args[1].as_str()];
        let out = fixture
            .run_cargo_like_upstream_with_env("xzcmp", &args, b"", &[("CMP", "echo")])
            .await;
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", out.stderr);
        assert_eq!(out.stdout, expected, "{args:?}");
        assert!(out.stderr.is_empty(), "{args:?}: {}", out.stderr);
    }
});

// The decompressed contents are compared with one or both files compressed.
add_test!(compares_decompressed_contents, async {
    let mut fixture = Fixture::with_files(&["a", "b"], &[b"a\nb\nc\n", b"a\nX\nc\n"]);
    let (a, b) = (fixture.path("a"), fixture.path("b"));
    let (a_xz, b_xz) = (fixture.path("a.xz"), fixture.path("b.xz"));
    write_xz(&mut fixture, &a_xz, b"a\nb\nc\n").await;
    write_xz(&mut fixture, &b_xz, b"a\nX\nc\n").await;

    for args in [[&a_xz, &b], [&a, &b_xz], [&a_xz, &b_xz]] {
        let args = [args[0].as_str(), args[1].as_str()];
        let out = fixture.run_cargo_like_upstream("xzcmp", &args, b"").await;
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", out.stderr);
        assert!(out.stdout.contains(" differ: "), "{}", out.stdout);
        assert!(out.stderr.is_empty(), "{args:?}: {}", out.stderr);
    }
});

// cmp may exit before reading all of the decompressed data; the broken pipe that `xz` then
// hits is not an error.
//
// Windows has no `SIGPIPE`: `xz` just fails there, which can't be told from other errors.
#[cfg(unix)]
add_test!(early_exit_of_cmp_is_not_an_error, async {
    let mut first = generate_random_data(4 * MB);
    let mut fixture = Fixture::with_file("dummy", b"");
    let (a_xz, b_xz) = (fixture.path("a.xz"), fixture.path("b.xz"));
    write_xz(&mut fixture, &a_xz, &first).await;
    first[0] ^= 1;
    write_xz(&mut fixture, &b_xz, &first).await;

    let args = ["-s", a_xz.as_str(), b_xz.as_str()];
    let out = fixture.run_cargo("xzcmp", &args).await;
    assert_eq!(out.status.code(), Some(1), "{}", out.stderr);
    assert!(out.stderr.is_empty(), "{}", out.stderr);
});
