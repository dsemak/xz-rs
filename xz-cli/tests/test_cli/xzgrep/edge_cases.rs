use crate::add_test;
use crate::common::Fixture;
use crate::MB;

use super::sample_fixture;

// A missing pattern or option argument yields exit code 2. Unlike the messages of the
// upstream script, these have no shell line number.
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

// A missing compressed file yields exit code 2.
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

// `-` may be combined with other files and repeated: each one reads what is left of standard
// input, so the second is empty. The C locale keeps GNU grep's name for stdin untranslated.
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

// grep may exit before reading all of the decompressed data; the broken pipe that `xz` then
// hits is not an error.
add_test!(early_exit_of_grep_is_not_an_error, async {
    let mut data = b"two\n".to_vec();
    data.resize(4 * MB, b'\n');
    let mut fixture = Fixture::with_file("big", &data);
    let big = fixture.path("big");
    let out = fixture.run_cargo("xz", &["-k", &big]).await;
    assert!(out.status.success(), "{}", out.stderr);
    let xz = fixture.compressed_path("big");

    for (option, stdout) in [("-q", ""), ("-l", &format!("{xz}\n")), ("-m1", "two\n")] {
        let out = fixture
            .run_cargo_like_upstream("xzgrep", &[option, "two", &xz], b"")
            .await;
        assert_eq!(out.status.code(), Some(0), "{option}: {}", out.stderr);
        assert_eq!(out.stdout, stdout, "{option}");
        assert!(out.stderr.is_empty(), "{option}: {}", out.stderr);
    }
});

// An empty file name is skipped with an error instead of meaning standard input, and the
// remaining files are still searched.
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

// Uncompressed files are searched as they are and directories are skipped silently.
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

// When grep is killed by a signal, xzgrep exits with 128 plus the signal number, as a shell
// would, and doesn't search the remaining files.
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
    // The shell that runs `GREP` may report the signal too, like dash with `Terminated`.
    assert!(out.stderr.starts_with("started\n"), "{}", out.stderr);
    assert_eq!(out.stderr.matches("started").count(), 1, "{}", out.stderr);
});

// When an external decompressor is killed by a signal other than `SIGPIPE`, xzgrep exits with
// 128 plus the signal number and doesn't search the remaining files.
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

    // Not compared with upstream, whose shell also reports the killed decompressor on stderr.
    let out = fixture
        .run_cargo_with_env("xzgrep", &["two", &gz, &xz], &[("PATH", &path)])
        .await;
    assert_eq!(out.status.code(), Some(128 + libc::SIGTERM));
    assert!(out.stdout.is_empty(), "{}", out.stdout);
});

// A decompressor missing from `PATH` and a `GREP` command that cannot be run are reported with
// `argv[0]` as given, like the shell's `$0`. The stub `grep` in `PATH` finds no match.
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
