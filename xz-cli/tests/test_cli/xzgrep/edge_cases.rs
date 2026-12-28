use crate::add_test;
use crate::common::Fixture;

use super::sample_fixture;

// Like when dash runs upstream, a missing pattern or option argument yields exit code 2, and
// unlike with either shell, the message has no line number.
add_test!(missing_pattern_yields_exit_2, async {
    let mut fixture = Fixture::with_file("file.txt", b"hello\n");

    let out = fixture.run_cargo("xzgrep", &["-n"]).await;
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        out.stderr,
        "xzgrep: Missing pattern; try 'xzgrep --help' for help\n"
    );

    for option in ["-e", "--regexp", "-A"] {
        let out = fixture.run_cargo("xzgrep", &["-n", option]).await;
        assert_eq!(out.status.code(), Some(2), "{option}");
        assert_eq!(
            out.stderr,
            format!("xzgrep: {option} option requires an argument\n")
        );
    }
});

// Missing compressed file should yield exit code 2.
add_test!(missing_compressed_file_yields_exit_2, async {
    let mut fixture = Fixture::with_file("present.txt", b"hello\n");

    let out = fixture
        .run_cargo("xz", &[&fixture.path("present.txt")])
        .await;
    assert!(out.status.success());

    let missing = fixture.path("missing.txt.xz");
    let out = fixture.run_cargo("xzgrep", &["hello", &missing]).await;
    assert!(out.status.code() == Some(2));
});

// Like upstream, `-` may be combined with other files and given more than once: each one is
// decompressed from what is left of standard input, so the second one is empty. The name
// that `grep` gives standard input is translated by GNU grep, hence the C locale.
add_test!(dash_with_other_files_matches_upstream, async {
    let (mut fixture, _, xz) = sample_fixture().await;
    let compressed = std::fs::read(&xz).unwrap();

    let out = fixture
        .run_cargo_like_upstream_with_env(
            "xzgrep",
            &["two", "-", &xz],
            &compressed,
            &[("LC_ALL", "C")],
        )
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, format!("(standard input):two\n{xz}:two\n"));

    let out = fixture
        .run_cargo_like_upstream_with_env(
            "xzgrep",
            &["-c", "two", "-", "-"],
            &compressed,
            &[("LC_ALL", "C")],
        )
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "(standard input):1\n(standard input):0\n");
});

// An error with one file is reported with the file name, and the remaining files are still
// searched.
add_test!(decompression_errors_are_reported_per_file, async {
    let (mut fixture, _, xz) = sample_fixture().await;
    let missing = fixture.path("missing.xz");
    let truncated = fixture.path("truncated.xz");
    let compressed = std::fs::read(&xz).unwrap();
    // The Stream Header and a part of the Block Header but no compressed data.
    std::fs::write(&truncated, &compressed[..16]).unwrap();

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["two", &missing, &truncated, &xz], b"")
        .await;
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, format!("{xz}:two\n"));
    assert_eq!(
        out.stderr,
        format!(
            "xz: {missing}: No such file or directory\n\
             xz: {truncated}: Unexpected end of input\n"
        )
    );

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["-q", "two", &missing, &xz], b"")
        .await;
    assert_eq!(out.status.code(), Some(2));
});

// Like `xz -cdfqQ` that upstream runs, an empty file name is skipped with an error instead of
// standard input being searched, and the remaining files are still searched.
add_test!(empty_file_name_is_skipped, async {
    let (mut fixture, _, xz) = sample_fixture().await;

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["two", ""], b"two\n")
        .await;
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, "xz: Empty filename, skipping\n");

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["two", "", &xz], b"two\n")
        .await;
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, format!("{xz}:two\n"));
    assert_eq!(out.stderr, "xz: Empty filename, skipping\n");
});

// Like `xz -cdf`, uncompressed files are searched as they are and directories are skipped
// silently.
add_test!(uncompressed_files_and_directories_match_upstream, async {
    let (mut fixture, plain, _) = sample_fixture().await;
    let dir = fixture.path("dir");
    std::fs::create_dir(&dir).unwrap();
    let plain_xz = fixture.path("plain.xz");
    std::fs::write(&plain_xz, b"two\n").unwrap();

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["two", &plain], b"")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "two\n");

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["two", &plain_xz], b"")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "two\n");

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["two", &dir], b"")
        .await;
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(out.stderr.is_empty(), "{}", out.stderr);
});

// Files in formats that xz doesn't support are decompressed with their own tools.
add_test!(gzip_files_are_decompressed_with_gzip, async {
    let (mut fixture, plain, xz) = sample_fixture().await;
    let Some(out) = fixture.run_system("gzip", &["-k", &plain]).await else {
        return;
    };
    assert!(out.status.success(), "{}", out.stderr);
    let gz = format!("{plain}.gz");

    let out = fixture
        .run_cargo_like_upstream("xzgrep", &["-n", "two", &gz, &xz], b"")
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, format!("{gz}:2:two\n{xz}:2:two\n"));
});

// When grep is terminated by a signal, xzgrep exits with 128 plus the signal number like a
// shell does and doesn't search the remaining files.
#[cfg(unix)]
add_test!(grep_killed_by_signal_stops_processing, async {
    let (mut fixture, plain, xz) = sample_fixture().await;
    // Run by `sh`, so that the script doesn't need to be executable.
    let script = fixture.path("killed-grep");
    std::fs::write(&script, "echo started >&2\nkill -TERM $$\n").unwrap();
    let grep = format!("sh {script}");

    let out = fixture
        .run_cargo_with_env("xzgrep", &["two", &xz, &plain], &[("GREP", &grep)])
        .await;
    assert_eq!(out.status.code(), Some(128 + libc::SIGTERM));
    assert_eq!(out.stderr, "started\n");
});

// When an external decompressor is terminated by a signal other than `SIGPIPE`, xzgrep
// exits with 128 plus the signal number like upstream and doesn't search the remaining
// files.
#[cfg(unix)]
add_test!(decompressor_killed_by_signal_stops_processing, async {
    use std::path::Path;

    use crate::common::write_script;

    let (mut fixture, _, xz) = sample_fixture().await;
    let bin = fixture.path("bin");
    std::fs::create_dir(&bin).unwrap();
    let gzip = format!("{bin}/gzip");
    write_script(Path::new(&gzip), "kill -TERM $$\n");
    let path = match std::env::var("PATH") {
        Ok(path) => format!("{bin}:{path}"),
        Err(_) => bin,
    };
    let gz = fixture.path("sample.gz");
    std::fs::write(&gz, b"").unwrap();

    // Not compared with upstream, whose shell reports the terminated decompressor on stderr.
    let out = fixture
        .run_cargo_with_env("xzgrep", &["two", &gz, &xz], &[("PATH", &path)])
        .await;
    assert_eq!(out.status.code(), Some(128 + libc::SIGTERM));
    assert!(out.stdout.is_empty(), "{}", out.stdout);
});

// Like the shell running the upstream script, a decompressor that isn't found in `PATH` and a
// `GREP` command that cannot be run are reported with `argv[0]` as it is given, like `$0`.
// The `grep` in `PATH` reads nothing and finds no match.
#[cfg(unix)]
add_test!(missing_commands_are_reported_with_script_path, async {
    use std::path::Path;

    use crate::common::write_script;

    let (mut fixture, _, xz) = sample_fixture().await;
    let bin = fixture.path("bin");
    std::fs::create_dir(&bin).unwrap();
    write_script(Path::new(&format!("{bin}/grep")), "exit 1\n");
    let lzo = fixture.path("sample.lzo");
    std::fs::write(&lzo, b"").unwrap();

    let out = fixture
        .run_cargo_as(
            "xzgrep",
            "/usr/bin/xzgrep",
            &["two", &lzo],
            &[("PATH", &bin)],
        )
        .await;
    assert_eq!(out.status.code(), Some(2), "{}", out.stderr);
    assert_eq!(out.stderr, "/usr/bin/xzgrep: lzop: command not found\n");

    let out = fixture
        .run_cargo_as(
            "xzgrep",
            "/usr/bin/xzgrep",
            &["two", &xz],
            &[("GREP", "xz-rs-no-such-grep")],
        )
        .await;
    assert_eq!(out.status.code(), Some(127), "{}", out.stderr);
    assert!(
        out.stderr.starts_with("/usr/bin/xzgrep: ") && out.stderr.contains("xz-rs-no-such-grep"),
        "{}",
        out.stderr
    );
});
