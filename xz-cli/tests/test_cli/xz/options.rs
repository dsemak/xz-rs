//! Parsing of the options of `xz` and of the programs that are `xz` under another name, like
//! upstream: repeated and clustered options, `-v` and `-q` counters, the options in
//! `XZ_DEFAULTS` and `XZ_OPT`, the errors of `getopt_long()` and the debugging output of
//! `-vv`.

use crate::add_test;
use crate::common::{
    find_upstream_binary, strip_program_names, BinaryType, Fixture, Output, Vector,
    UPSTREAM_VERSION,
};

/// Uncompressed contents of the test file.
const DATA: &[u8] = b"hello, options\n";

/// Name of the uncompressed test file.
const PLAIN: &str = "plain.txt";

/// Standard output of the commands that write nothing to it.
const NOTHING: &[u8] = b"";

/// Beginning of an `.xz` Stream.
const XZ_MAGIC: &[u8] = b"\xfd7zXZ\0";

/// Returns a fixture with the test file, compressed into `plain.txt.xz` and `plain.txt.lzma`
/// too.
async fn fixture() -> Fixture {
    let mut fixture = Fixture::with_file(PLAIN, DATA);
    let plain = fixture.path(PLAIN);
    for args in [&["-kT1"][..], &["-k", "--format=lzma"]] {
        let output = fixture.run_cargo("xz", &[args, &[&plain]].concat()).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
    }
    fixture
}

/// Whether upstream uses the `getopt_long()` of the BSD C library on this platform, which is
/// that of macOS and the BSDs, rather than that of GNU.
///
/// The same platforms as `BSD_MESSAGES` in `xz-cli/utils/getopt.rs`, which an integration
/// test can't import.
pub(super) const BSD_GETOPT: bool = cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd"
));

/// Whether a `-` in a cluster of short options starts a long option on this platform, like
/// with the `getopt_long()` of the C library of Apple.
///
/// The same platforms as `LONG_OPTIONS_IN_CLUSTERS` in `xz-cli/utils/getopt.rs`, which an
/// integration test can't import.
pub(crate) const LONG_OPTIONS_IN_CLUSTERS: bool = cfg!(any(target_os = "macos", target_os = "ios"));

/// Returns the message of `getopt_long()` of the platform prefixed with `program`: `bsd` on
/// macOS and the BSDs, whose C library upstream uses there, and `gnu` elsewhere.
pub(crate) fn getopt(program: &str, bsd: &str, gnu: &str) -> String {
    let message = if BSD_GETOPT { bsd } else { gnu };
    format!("{program}: {message}\n")
}

/// Returns the hint to try `--help` that `program` prints after a usage error.
pub(super) fn try_help(program: &str) -> String {
    format!("{program}: Try '{program} --help' for more information.\n")
}

/// Runs `program` with `args`, where `{}` stands for the directory of `fixture`, and the
/// environment variables `env`, checks the exit status, standard output and diagnostics, and
/// compares them with those of upstream if it is installed.
///
/// Upstream names itself as it is invoked, by its path, also within its messages, which is
/// replaced with the name of the program.
async fn check(
    fixture: &mut Fixture,
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
    expected: (i32, &[u8], &str),
) {
    let dir = fixture.root_dir_path().display().to_string();
    let args: Vec<String> = args.iter().map(|arg| arg.replace("{}", &dir)).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let what = format!("{program} {args:?} {env:?}");
    let output = fixture
        .run_with_stdin_raw_env(BinaryType::cargo(program), &args, NOTHING, env)
        .await;
    assert_eq!(
        output.status.code(),
        Some(expected.0),
        "{what}: {}",
        output.stderr
    );
    assert!(
        output.stdout_raw == expected.1,
        "{what}: stdout {:?}",
        output.stdout
    );
    assert_eq!(output.stderr, expected.2.replace("{}", &dir), "{what}");

    if let Some(path) = find_upstream_binary(program) {
        let upstream = fixture
            .run_with_stdin_raw_env(BinaryType::system(program), &args, NOTHING, env)
            .await;
        assert_eq!(upstream.status.code(), output.status.code(), "{what}");
        assert!(upstream.stdout_raw == output.stdout_raw, "{what}");
        assert_eq!(
            upstream.stderr.replace(&path, program),
            output.stderr,
            "{what}"
        );
    }
}

// Test that, like upstream, the last of the options that set the operation mode wins, that
// flags may be repeated, and that the programs that are `xz` under another name accept all
// of its options.
add_test!(last_mode_wins_and_flags_repeat, async {
    let mut fixture = fixture().await;
    let missing = "{}/missing: No such file or directory\n";
    for (program, args, expected) in [
        ("xz", &["-dt", "{}/plain.txt.xz"][..], (0, NOTHING, "")),
        ("xz", &["-td", "-c", "{}/plain.txt.xz"], (0, DATA, "")),
        ("xz", &["-z", "-d", "-c", "{}/plain.txt.xz"], (0, DATA, "")),
        (
            "xz",
            &["-c", "-c", "-d", "-d", "{}/plain.txt.xz"],
            (0, DATA, ""),
        ),
        ("xz", &["-lt", "{}/plain.txt.xz"], (0, NOTHING, "")),
        (
            "xz",
            &["-kk", "-ff", "-dc", "{}/plain.txt.xz"],
            (0, DATA, ""),
        ),
        ("unxz", &["-t", "-QQ", "{}/plain.txt.xz"], (0, NOTHING, "")),
        (
            "unxz",
            &["-k", "-c", "-k", "{}/plain.txt.xz"],
            (0, DATA, ""),
        ),
        ("xzcat", &["-t", "{}/plain.txt.xz"], (0, NOTHING, "")),
        (
            "xzcat",
            &["--format=lzma", "{}/plain.txt.lzma"],
            (0, DATA, ""),
        ),
        ("lzcat", &["-F", "auto", "{}/plain.txt.xz"], (0, DATA, "")),
        (
            "lzcat",
            &["-t", "--single-stream", "{}/plain.txt.lzma"],
            (0, NOTHING, ""),
        ),
        ("lzma", &["-dc", "{}/plain.txt.lzma"], (0, DATA, "")),
        (
            "unlzma",
            &["-F", "xz", "-c", "{}/plain.txt.xz"],
            (0, DATA, ""),
        ),
        (
            "unlzma",
            &["-c", "-z", "-d", "{}/plain.txt.lzma"],
            (0, DATA, ""),
        ),
        (
            "unxz",
            &["-cS", ".foo", "{}/missing"],
            (1, NOTHING, &format!("unxz: {missing}")),
        ),
    ] {
        check(&mut fixture, program, args, &[], expected).await;
    }

    // The aliases also compress when asked to.
    for program in ["unxz", "xzcat", "unlzma", "lzcat"] {
        let output = fixture
            .run_cargo(program, &["-zc", "-F", "xz", "-T1", &fixture.path(PLAIN)])
            .await;
        assert!(output.status.success(), "{program}: {}", output.stderr);
        assert!(output.stdout_raw.starts_with(XZ_MAGIC), "{program}");
    }
});

// Test that, like upstream, `--format=lzip` decompresses only lzip files, and that it is
// refused for compression before any file is processed and with `--list`.
add_test!(lzip_format_only_decompresses, async {
    let mut fixture = fixture().await;
    Vector::bundled("good-1-v1.lz").copy_to(fixture.root_dir_path());
    let unsupported = "Compression of lzip files (.lz) is not supported\n";
    for (program, args, expected) in [
        (
            "xz",
            &["-F", "lzip", "-dc", "{}/good-1-v1.lz"][..],
            (0, &b"Hello\nWorld!\n"[..], ""),
        ),
        (
            "unxz",
            &["--format=lzip", "-t", "{}/good-1-v1.lz"],
            (0, NOTHING, ""),
        ),
        (
            "xzcat",
            &["-F", "lzip", "{}/plain.txt.xz"],
            (
                1,
                NOTHING,
                "xzcat: {}/plain.txt.xz: File format not recognized\n",
            ),
        ),
        (
            "xz",
            &["-F", "lzip", "{}/plain.txt"],
            (1, NOTHING, &format!("xz: {unsupported}")),
        ),
        (
            "lzma",
            &["--format=raw", "-F", "lzip", "-c", "{}/missing"],
            (1, NOTHING, &format!("lzma: {unsupported}")),
        ),
        (
            "xz",
            &["-l", "-F", "lzip", "{}/good-1-v1.lz"],
            (
                1,
                NOTHING,
                "xz: --list works only on .xz files (--format=xz or --format=auto)\n",
            ),
        ),
    ] {
        check(&mut fixture, program, args, &[], expected).await;
    }
    assert!(fixture.file_exists(PLAIN));
    assert!(!fixture.file_exists("good-1-v1"));
});

// Test that, like upstream, `-d --format=lzip` writes the output without the `.lz` suffix,
// and also decodes an lzip file whose name has the `.xz` suffix.
add_test!(lzip_format_decompresses_to_files, async {
    let expected: &[u8] = b"Hello\nWorld!\n";
    let vector = Vector::bundled("good-1-v1.lz");
    let mut binaries = vec![BinaryType::cargo("xz")];
    if find_upstream_binary("xz").is_some() {
        binaries.push(BinaryType::system("xz"));
    }
    for binary in binaries {
        let mut fixture = Fixture::with_file(PLAIN, DATA);
        vector.copy_to_as(fixture.root_dir_path(), "a.lz");
        vector.copy_to_as(fixture.root_dir_path(), "b.xz");
        let args = [
            "-dk",
            "-F",
            "lzip",
            &fixture.path("a.lz"),
            &fixture.path("b.xz"),
        ];
        let output = fixture
            .run_with_stdin_raw_env(binary, &args, NOTHING, &[])
            .await;
        assert_eq!(output.status.code(), Some(0), "{}", output.stderr);
        assert_eq!(output.stderr, "");
        fixture.assert_files(&["a", "b"], &[expected, expected]);
        assert!(fixture.file_exists("a.lz") && fixture.file_exists("b.xz"));
    }
});

// Test that `--format=lzip` handles the data after an lzip member like the automatic format
// detection of upstream: it decodes further members, ignores trailing garbage, reports
// trailing data that starts with the lzip magic as truncated, and ignores everything after
// the first member with `--single-stream`.
add_test!(lzip_format_handles_trailing_data, async {
    let mut fixture = fixture().await;
    for name in [
        "good-2-v1-v0.lz",
        "good-1-v0-trailing-1.lz",
        "good-1-v1-trailing-2.lz",
        "bad-1-v1-trailing-magic.lz",
    ] {
        Vector::bundled(name).copy_to(fixture.root_dir_path());
    }
    let hello: &[u8] = b"Hello\nWorld!\n";
    for (args, expected) in [
        (&["-dc", "{}/good-2-v1-v0.lz"][..], (0, hello, "")),
        (&["-dc", "{}/good-1-v0-trailing-1.lz"], (0, hello, "")),
        (&["-dc", "{}/good-1-v1-trailing-2.lz"], (0, hello, "")),
        (
            &["-dc", "{}/bad-1-v1-trailing-magic.lz"],
            (
                1,
                hello,
                "xz: {}/bad-1-v1-trailing-magic.lz: Unexpected end of input\n",
            ),
        ),
        (
            &["-dc", "--single-stream", "{}/good-2-v1-v0.lz"],
            (0, &b"Hello\n"[..], ""),
        ),
        (
            &["-dc", "--single-stream", "{}/bad-1-v1-trailing-magic.lz"],
            (0, hello, ""),
        ),
        (&["-t", "{}/good-2-v1-v0.lz"], (0, NOTHING, "")),
        (
            &["-t", "{}/bad-1-v1-trailing-magic.lz"],
            (
                1,
                NOTHING,
                "xz: {}/bad-1-v1-trailing-magic.lz: Unexpected end of input\n",
            ),
        ),
        (
            &["-t", "--single-stream", "{}/bad-1-v1-trailing-magic.lz"],
            (0, NOTHING, ""),
        ),
    ] {
        let args = [&["-F", "lzip"][..], args].concat();
        check(&mut fixture, "xz", &args, &[], expected).await;
    }
});

// Test that `-v` and `-q` raise and lower the verbosity like upstream, so that `-qv` cancels
// out, and that errors are reported with the verbosity of the options before them.
add_test!(verbose_and_quiet_are_counters, async {
    let mut fixture = fixture().await;
    let missing = "xz: {}/missing: No such file or directory\n";
    for (args, expected) in [
        (&["-qv", "-t", "{}/missing"][..], (1, NOTHING, missing)),
        (&["-vq", "-t", "{}/missing"], (1, NOTHING, missing)),
        (&["-qqv", "-dc", "{}/missing"], (1, NOTHING, missing)),
        (&["-qqqv", "-dc", "{}/missing"], (1, NOTHING, missing)),
        (&["-qq", "-dc", "{}/missing"], (1, NOTHING, "")),
        (&["-qqqvv", "-t", "{}/plain.txt.xz"], (0, NOTHING, "")),
        (
            &["-T", "x", "-qq"],
            (
                1,
                NOTHING,
                "xz: x: Value is not a non-negative decimal integer\n",
            ),
        ),
        (&["-qq", "-T", "x"], (1, NOTHING, "")),
    ] {
        check(&mut fixture, "xz", args, &[], expected).await;
    }
});

// Test that options that `getopt_long()` rejects are reported with its message followed by
// the hint to try `--help`, which `-q` suppresses, like upstream.
add_test!(usage_errors_are_reported_like_upstream, async {
    let mut fixture = fixture().await;
    let cases = [
        (
            "xz",
            &["--bogus"][..],
            getopt(
                "xz",
                "unrecognized option `--bogus'",
                "unrecognized option '--bogus'",
            ) + &try_help("xz"),
        ),
        (
            "unxz",
            &["-kZ", "-T", "x"],
            getopt("unxz", "invalid option -- Z", "invalid option -- 'Z'") + &try_help("unxz"),
        ),
        (
            "lzcat",
            &["-q", "--kee=1"],
            getopt(
                "lzcat",
                "option `--kee' doesn't allow an argument",
                "option '--keep' doesn't allow an argument",
            ),
        ),
        (
            "xz",
            &["-qq", "-T"],
            getopt(
                "xz",
                "option requires an argument -- T",
                "option requires an argument -- 'T'",
            ),
        ),
        (
            "xzcat",
            &["--memo"],
            getopt(
                "xzcat",
                "option `--memo' requires an argument",
                "option '--memory' requires an argument",
            ) + &try_help("xzcat"),
        ),
        (
            "lzma",
            &["--ver"],
            getopt(
                "lzma",
                "option `--ver' is ambiguous",
                "option '--ver' is ambiguous; possibilities: '--verbose' '--version'",
            ) + &try_help("lzma"),
        ),
        ("xz", &["-r"], try_help("xz")),
    ];
    for (program, args, stderr) in cases {
        check(&mut fixture, program, args, &[], (1, NOTHING, &stderr)).await;
    }
});

// Test that, like upstream with the C library of Apple, a `-` in a cluster of short options
// starts a long option named by the rest of the cluster, and that one that ends the cluster
// is rejected with only the hint to try `--help`. Elsewhere, like with GNU, it is an invalid
// short option.
add_test!(long_options_in_short_option_clusters, async {
    let mut fixture = fixture().await;
    let error = |program: &str, message: &str| format!("{program}: {message}\n");
    let cases = if LONG_OPTIONS_IN_CLUSTERS {
        vec![
            (
                "xz",
                &["-k-dec", "-c-memlimit=10MiB", "{}/plain.txt.xz"][..],
                (0, DATA, String::new()),
            ),
            (
                "unxz",
                &["-k-stdout", "{}/plain.txt.xz"],
                (0, DATA, String::new()),
            ),
            (
                "xz",
                &["-c-bogus"],
                (
                    1,
                    NOTHING,
                    error("xz", "unrecognized option `--bogus'") + &try_help("xz"),
                ),
            ),
            (
                "xz",
                &["-c--h"],
                (
                    1,
                    NOTHING,
                    error("xz", "unrecognized option `---h'") + &try_help("xz"),
                ),
            ),
            (
                "lzma",
                &["-c-ver"],
                (
                    1,
                    NOTHING,
                    error("lzma", "option `--ver' is ambiguous") + &try_help("lzma"),
                ),
            ),
            (
                "xzcat",
                &["-q-keep=1"],
                (
                    1,
                    NOTHING,
                    error("xzcat", "option `--keep' doesn't allow an argument"),
                ),
            ),
            ("xz", &["-k-"], (1, NOTHING, try_help("xz"))),
            ("xz", &["-qc-", "-h"], (1, NOTHING, String::new())),
        ]
    } else {
        let invalid =
            getopt("xz", "invalid option -- -", "invalid option -- '-'") + &try_help("xz");
        vec![
            ("xz", &["-c-keep"][..], (1, NOTHING, invalid.clone())),
            ("xz", &["-k-"], (1, NOTHING, invalid)),
        ]
    };
    for (program, args, (code, stdout, stderr)) in cases {
        check(&mut fixture, program, args, &[], (code, stdout, &stderr)).await;
    }
});

// Test that the options in `XZ_DEFAULTS` and then `XZ_OPT` are parsed before those on the
// command line, that the operands in them are ignored, that they may set memory usage limits
// the way the man page of upstream suggests, and that `POSIXLY_CORRECT` is honoured.
add_test!(environment_options_are_parsed_first, async {
    let mut fixture = fixture().await;
    let too_low = "xz: Memory usage limit is too low for the given filter setup.\n\
                   xz: 13 MiB of memory is required. The limit is 1 MiB.\n";
    for (args, env, expected) in [
        (
            &["{}/plain.txt.xz"][..],
            &[("XZ_OPT", "-dc")][..],
            (0, DATA, ""),
        ),
        (
            &["{}/plain.txt.xz"],
            &[("XZ_DEFAULTS", "foo -d"), ("XZ_OPT", "bar\t-c\n")],
            (0, DATA, ""),
        ),
        (
            &["-dc", "{}/plain.txt.xz"],
            &[("XZ_OPT", "-z -t")],
            (0, DATA, ""),
        ),
        (
            &["-dc", "{}/plain.txt.xz"],
            &[(
                "XZ_DEFAULTS",
                "--memlimit-decompress=50% --memlimit-compress=70%",
            )],
            (0, DATA, ""),
        ),
        (
            &["-dc", "{}/plain.txt.xz"],
            &[
                ("XZ_DEFAULTS", "-M max"),
                ("XZ_OPT", "--memlimit=1MiB -M 0"),
            ],
            (0, DATA, ""),
        ),
        (
            &["-dc", "-M", "max", "{}/plain.txt.xz"],
            &[("XZ_OPT", "-M 1KiB")],
            (0, DATA, ""),
        ),
        (
            &["-T1", "-c", "{}/plain.txt"],
            &[("XZ_DEFAULTS", "--memlimit-compress=1MiB")],
            (1, NOTHING, too_low),
        ),
        (
            &["-dc", "{}/plain.txt.xz"],
            &[("XZ_OPT", "--bogus")],
            (
                1,
                NOTHING,
                &(getopt(
                    "xz",
                    "unrecognized option `--bogus'",
                    "unrecognized option '--bogus'",
                ) + &try_help("xz")),
            ),
        ),
        (
            &["-T", "y"],
            &[("XZ_DEFAULTS", "-T x"), ("XZ_OPT", "-Z")],
            (
                1,
                NOTHING,
                "xz: x: Value is not a non-negative decimal integer\n",
            ),
        ),
        (
            &["--bogus"],
            &[("XZ_OPT", "-qq")],
            (
                1,
                NOTHING,
                &getopt(
                    "xz",
                    "unrecognized option `--bogus'",
                    "unrecognized option '--bogus'",
                ),
            ),
        ),
        // Like `getopt_long()`, the options end at the first file name with
        // `POSIXLY_CORRECT`.
        (
            &["-dc", "{}/plain.txt.xz", "-k"],
            &[("POSIXLY_CORRECT", "1")],
            (1, DATA, "xz: -k: No such file or directory\n"),
        ),
        // The BSD C library then calls an unknown short option illegal, also in `XZ_OPT`,
        // even if `POSIXLY_CORRECT` is empty.
        (
            &["-dc", "-x", "{}/plain.txt.xz"],
            &[("POSIXLY_CORRECT", "")],
            (
                1,
                NOTHING,
                &(getopt("xz", "illegal option -- x", "invalid option -- 'x'") + &try_help("xz")),
            ),
        ),
        (
            &["-dc", "{}/plain.txt.xz"],
            &[("POSIXLY_CORRECT", "1"), ("XZ_OPT", "-x")],
            (
                1,
                NOTHING,
                &(getopt("xz", "illegal option -- x", "invalid option -- 'x'") + &try_help("xz")),
            ),
        ),
    ] {
        check(&mut fixture, "xz", args, env, expected).await;
    }
});

// Test that `--info-memory` shows the limits set by the options before it like upstream.
add_test!(info_memory_shows_limits_like_upstream, async {
    let mut fixture = fixture().await;
    let output = fixture
        .run_cargo_like_upstream_with_env(
            "xz",
            &["--memlimit-compress=1GiB", "--info-memory", "-T", "x"],
            NOTHING,
            &[("XZ_OPT", "-M 50%")],
        )
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert!(
        output.stdout.starts_with("Hardware information:\n"),
        "{}",
        output.stdout
    );
    assert!(
        output
            .stdout
            .contains("\n  Compression:                      1024 MiB (1073741824 B)\n"),
        "{}",
        output.stdout
    );

    let output = fixture
        .run_cargo_like_upstream("unxz", &["--robot", "--info-memory"], NOTHING)
        .await;
    assert_eq!(
        output.stdout.trim_end().split('\t').count(),
        6,
        "{}",
        output.stdout
    );
});

// The vendored liblzma is that of the reference release of upstream XZ Utils, and a system
// liblzma is only used if it isn't older, so `--robot --version` reports at least that
// release as the version of both `xz` and liblzma.
add_test!(robot_version_is_at_least_reference_release, async {
    let mut parts = UPSTREAM_VERSION
        .split('.')
        .map(|part| part.parse::<u32>().unwrap());
    let (major, minor, patch) = (
        parts.next().unwrap(),
        parts.next().unwrap(),
        parts.next().unwrap(),
    );
    // The `LZMA_VERSION` format of a stable release: `MMMmmmmpps` with stability 2.
    let reference = major * 10_000_000 + minor * 10_000 + patch * 10 + 2;

    let mut fixture = Fixture::with_file("unused", b"");
    let output = fixture.run_cargo("xz", &["--robot", "--version"]).await;
    assert_eq!(output.status.code(), Some(0), "{}", output.stderr);
    let lines: Vec<&str> = output.stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{}", output.stdout);
    for (line, name) in lines.iter().zip(["XZ_VERSION", "LIBLZMA_VERSION"]) {
        let (key, version) = line.split_once('=').unwrap();
        assert_eq!(key, name, "{}", output.stdout);
        assert!(
            version.parse::<u32>().unwrap() >= reference,
            "{name} is older than XZ Utils {UPSTREAM_VERSION}: {}",
            output.stdout
        );
    }
});

// Test that `--help` and `--long-help` show the options like upstream, under the name of
// the program, up to the addresses of upstream that follow them.
add_test!(help_lists_options_under_program_name, async {
    let mut fixture = fixture().await;
    for (program, option) in [("xz", "--help"), ("unxz", "-H"), ("lzcat", "--long-help")] {
        let output = fixture
            .run_cargo(program, &["-T", "1", option, "-T", "x"])
            .await;
        assert!(
            output.status.success(),
            "{program} {option}: {}",
            output.stderr
        );
        assert!(
            output
                .stdout
                .starts_with(&format!("Usage: {program} [OPTION]... [FILE]...\n")),
            "{}",
            output.stdout
        );
        assert!(output.stdout.ends_with("read standard input.\n"));

        if let Some(upstream) = find_upstream_binary(program) {
            let upstream_output = fixture
                .run_with_stdin_raw(BinaryType::system(program), &[option], NOTHING)
                .await;
            let upstream_text = upstream_output.stdout.replace(&upstream, program);
            assert!(
                upstream_text.starts_with(&output.stdout),
                "{program} {option} differs from upstream"
            );
        }
    }
});

/// Returns the lines of `output` that `program` prefixes with its name, without the name.
fn program_lines(output: &Output, programs: &[&str]) -> Vec<String> {
    let stripped = strip_program_names(&output.stderr, programs);
    output
        .stderr
        .lines()
        .zip(stripped.lines())
        .filter(|(line, stripped)| line != stripped)
        .map(|(_, stripped)| stripped.to_string())
        .collect()
}

// Test that `-vv` shows the filter chain, the number of threads and the memory usage like
// upstream before compressing.
add_test!(debug_output_shows_compression_settings, async {
    let mut fixture = fixture().await;
    let plain = fixture.path(PLAIN);
    let preset =
        "Filter chain: --lzma2=dict=8MiB,lc=3,lp=0,pb=2,mode=normal,nice=64,mf=bt4,depth=0";
    for (args, expected) in [
        (
            &["-vv", "-c", "-T1"][..],
            &[
                preset,
                "94 MiB of memory is required. The limiter is disabled.",
                "Decompression will need 9 MiB of memory.",
            ][..],
        ),
        (
            &["-c", "-T+1", "-vv", "-M", "1GiB"],
            &[
                preset,
                "Using up to 1 threads.",
                "166 MiB of memory is required. The limit is 1024 MiB.",
                "Decompression will need 9 MiB of memory.",
            ],
        ),
        // The number of threads is reduced to meet the limit, which is reported last.
        (
            &["-vvc", "-T3", "-9", "-M", "1500MiB"],
            &[
                "Filter chain: --lzma2=dict=64MiB,lc=3,lp=0,pb=2,mode=normal,nice=64,mf=bt4,depth=0",
                "Using up to 3 threads.",
                "3748 MiB of memory is required. The limit is 1500 MiB.",
                "Decompression will need 65 MiB of memory.",
                "Reduced the number of threads from 3 to 1 to not exceed the memory usage limit \
                 of 1500 MiB",
            ],
        ),
        // Like upstream, explicit numbers of threads aren't limited by the processors of the
        // host, only by the memory usage limit.
        (
            &["-vvc", "-T64", "-M", "8GiB"],
            &[
                preset,
                "Using up to 64 threads.",
                "10567 MiB of memory is required. The limit is 8192 MiB.",
                "Decompression will need 9 MiB of memory.",
                "Reduced the number of threads from 64 to 49 to not exceed the memory usage \
                 limit of 8192 MiB",
            ],
        ),
        (
            &["-vvc", "-T1", "-F", "lzma", "-1"],
            &[
                "Filter chain: --lzma1=dict=1MiB,lc=3,lp=0,pb=2,mode=fast,nice=128,mf=hc4,depth=8",
                "9 MiB of memory is required. The limiter is disabled.",
                "Decompression will need 2 MiB of memory.",
            ],
        ),
        (
            &["-vvc", "-T1", "--x86", "--delta=dist=4", "--lzma2=preset=0"],
            &[
                "Filter chain: --x86 --delta=dist=4 --lzma2=dict=256KiB,lc=3,lp=0,pb=2,\
                 mode=fast,nice=128,mf=hc3,depth=4",
                "3 MiB of memory is required. The limiter is disabled.",
                "Decompression will need 1 MiB of memory.",
            ],
        ),
        (
            &[
                "-vvc",
                "-T1",
                "--filters1=lzma2:preset=0",
                "--block-list=1:1MiB",
            ],
            &[
                "3 MiB of memory is required. The limiter is disabled.",
                "Decompression will need 1 MiB of memory.",
            ],
        ),
    ] {
        let args = [args, &[&plain]].concat();
        let output = fixture.run_cargo("xz", &args).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        let lines = program_lines(&output, &["xz"]);
        assert_eq!(lines, expected, "{args:?}");

        if let Some(upstream) = find_upstream_binary("xz") {
            let upstream_output = fixture
                .run_with_stdin_raw(BinaryType::system("xz"), &args, NOTHING)
                .await;
            let upstream_lines = program_lines(&upstream_output, &[&upstream]);
            assert_eq!(lines, upstream_lines, "{args:?} differs from upstream");
        }
    }

    // `--threads=max` uses the maximum number of threads of liblzma. The memory usage isn't
    // compared since at 16384 threads it depends on the platform's size of the thread
    // synchronization primitives.
    let args = ["-vvc", "--threads=max", "-1", &plain];
    let output = fixture.run_cargo("xz", &args).await;
    assert!(output.status.success(), "{args:?}: {}", output.stderr);
    let lines = program_lines(&output, &["xz"]);
    assert_eq!(
        lines.get(1).map(String::as_str),
        Some("Using up to 16384 threads.")
    );
    if let Some(upstream) = find_upstream_binary("xz") {
        let upstream_output = fixture
            .run_with_stdin_raw(BinaryType::system("xz"), &args, NOTHING)
            .await;
        let upstream_lines = program_lines(&upstream_output, &[&upstream]);
        assert_eq!(lines.get(1), upstream_lines.get(1), "differs from upstream");
    }

    // Like upstream, the settings are reported before a memory usage limit that is too low.
    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &["-vvc", "-T1", "-9", "-M", "10MiB", "--no-adjust", &plain],
            NOTHING,
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        "xz: Filter chain: --lzma2=dict=64MiB,lc=3,lp=0,pb=2,mode=normal,nice=64,mf=bt4,depth=0\n\
         xz: 674 MiB of memory is required. The limit is 10 MiB.\n\
         xz: Decompression will need 65 MiB of memory.\n\
         xz: Memory usage limit is too low for the given filter setup.\n\
         xz: 674 MiB of memory is required. The limit is 10 MiB.\n"
    );

    // Raw data is decompressed with the default chain, which is shown too.
    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &["-vvdc", "-F", "raw", "--lzma1=preset=0", "-M", "1KiB"],
            NOTHING,
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        "xz: Filter chain: --lzma1=dict=256KiB,lc=3,lp=0,pb=2,mode=fast,nice=128,mf=hc3,depth=4\n\
         xz: 1 MiB of memory is required. The limit is 1024 B.\n\
         xz: Memory usage limit is too low for the given filter setup.\n\
         xz: 1 MiB of memory is required. The limit is 1024 B.\n"
    );

    // The chain and the memory usage of the decoder are shown even if the encoder rejects
    // the options, as LZMA2 does `nice=2` with `mf=bt4`.
    let output = fixture
        .run_cargo_like_upstream(
            "xz",
            &["-vvdc", "-F", "raw", "--lzma2=mf=bt4,nice=2"],
            NOTHING,
        )
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        "xz: Filter chain: --lzma2=dict=8MiB,lc=3,lp=0,pb=2,mode=normal,nice=2,mf=bt4,depth=0\n\
         xz: 9 MiB of memory is required. The limiter is disabled.\n\
         xz: (stdin): Unexpected end of input\n"
    );
});
