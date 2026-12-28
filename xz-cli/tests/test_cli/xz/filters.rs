//! Tests of the filter options, `--filters`, `--filters1` to `--filters9` and
//! `--filters-help`.

use crate::add_test;
use crate::common::{find_upstream_binary, generate_random_data, Fixture, SAMPLE_TEXT};

/// Returns the filter chains of the Blocks of the `.xz` data `compressed`, as listed by
/// `xz --robot --list -vv`.
async fn block_filters(fixture: &mut Fixture, compressed: &[u8]) -> Vec<String> {
    const FILE_NAME: &str = "filters.xz";

    std::fs::write(fixture.path(FILE_NAME), compressed).unwrap();
    let output = fixture
        .run_cargo("xz", &["--robot", "-lvv", &fixture.path(FILE_NAME)])
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    output
        .stdout
        .lines()
        .filter_map(|line| line.strip_prefix("block\t"))
        .map(|fields| fields.split('\t').nth(14).unwrap().to_string())
        .collect()
}

/// Returns test data with text, which the Delta filter doesn't suit, followed by random data.
fn test_data() -> Vec<u8> {
    let mut data = SAMPLE_TEXT.repeat(20).into_bytes();
    data.extend(generate_random_data(10_000));
    data
}

// Test that the filter options build the filter chain in command line order like upstream,
// with byte-identical output, that a preset after them makes the preset be used, and that
// the output decompresses to the input.
add_test!(filter_options_build_chain_in_order, async {
    let data = test_data();
    let cases: &[(&[&str], &str)] = &[
        (&["--x86", "--lzma2"], "--x86 --lzma2=dict=8MiB"),
        (
            &["--x86=start=1024", "--lzma2=preset=1"],
            "--x86=start=1KiB --lzma2=dict=1MiB",
        ),
        (
            &["--powerpc", "--lzma2=preset=1"],
            "--powerpc --lzma2=dict=1MiB",
        ),
        (&["--ia64", "--lzma2=preset=1"], "--ia64 --lzma2=dict=1MiB"),
        (&["--arm", "--lzma2=preset=1"], "--arm --lzma2=dict=1MiB"),
        (
            &["--armthumb", "--lzma2=preset=1"],
            "--armthumb --lzma2=dict=1MiB",
        ),
        (
            &["--arm64=start=4096", "--lzma2=preset=1"],
            "--arm64=start=4KiB --lzma2=dict=1MiB",
        ),
        (
            &["--sparc", "--lzma2=preset=1"],
            "--sparc --lzma2=dict=1MiB",
        ),
        (
            &["--riscv", "--lzma2=preset=1"],
            "--riscv --lzma2=dict=1MiB",
        ),
        (
            &["--delta=dist=4", "--lzma2"],
            "--delta=dist=4 --lzma2=dict=8MiB",
        ),
        (
            &[
                "--delta",
                "--lzma2=dict=64KiB,lc=0,lp=4,pb=4,mode=fast,nice=10,mf=hc3",
            ],
            "--delta=dist=1 --lzma2=dict=64KiB",
        ),
        // A later preset forgets the chain.
        (&["--x86", "--lzma2", "-1"], "--lzma2=dict=1MiB"),
        // The options are applied in order, so a later preset replaces the dictionary size.
        (&["--lzma2=dict=64KiB,preset=1"], "--lzma2=dict=1MiB"),
        (&["--lzma2=preset=1,dict=64KiB"], "--lzma2=dict=64KiB"),
        // `--filters` replaces the chain, and accepts presets and `--` separators.
        (
            &["--x86", "--filters=delta:dist=3--lzma2:preset=0"],
            "--delta=dist=3 --lzma2=dict=256KiB",
        ),
        (&["--filters=-1e"], "--lzma2=dict=1MiB"),
        (
            &["--filters=lzma2", "--arm64", "--lzma2=preset=0"],
            "--arm64 --lzma2=dict=256KiB",
        ),
    ];

    for &(options, chain) in cases {
        let mut fixture = Fixture::with_file("unused", b"");
        let args = [&["-c", "-T1"], options].concat();
        let output = fixture.run_cargo_like_upstream("xz", &args, &data).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(
            block_filters(&mut fixture, &output.stdout_raw).await,
            [chain],
            "{args:?}"
        );

        let decompressed = fixture
            .run_cargo_like_upstream("xz", &["-dc"], &output.stdout_raw)
            .await;
        assert!(decompressed.stdout_raw == data, "{args:?}");
    }
});

// Test that each Block of `--block-list` is compressed with its filter chain from
// `--filters1` to `--filters9` like upstream, in single-threaded and multi-threaded mode.
add_test!(block_list_uses_filter_chains, async {
    let data = generate_random_data(30_000);
    let delta = "--delta=dist=2 --lzma2=dict=1MiB";
    let x86 = "--x86 --lzma2=dict=8MiB";
    let preset = "--lzma2=dict=256KiB";

    for threads in ["-T1", "-T+1"] {
        let mut fixture = Fixture::with_file("unused", b"");
        let args = [
            "-c",
            "-0",
            threads,
            "--filters1=delta:dist=2 lzma2:preset=1",
            "--filters2=x86--lzma2",
            "--filters9=x86 lzma2",
            "--block-list=1:5000,1:5000,2:4000,0:3000,1:8000",
        ];
        let output = fixture.run_cargo_like_upstream("xz", &args, &data).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(
            block_filters(&mut fixture, &output.stdout_raw).await,
            [delta, delta, x86, preset, delta, delta],
            "{args:?}"
        );

        let decompressed = fixture
            .run_cargo_like_upstream("xz", &["-dc"], &output.stdout_raw)
            .await;
        assert!(decompressed.stdout_raw == data, "{args:?}");
    }
});

// Test that like upstream, the memory usage limit reduces the dictionary size of each filter
// chain separately, naming the chains of `--filters1` to `--filters9`.
add_test!(block_filter_chains_fit_memlimit, async {
    let mut fixture = Fixture::with_file("unused", b"");
    let args = [
        "-c",
        "-T1",
        "-9",
        "--memlimit-compress=40MiB",
        "--filters1=lzma2:preset=9",
        "--block-list=1:1000,0:1000",
    ];
    let output = fixture
        .run_cargo_like_upstream("xz", &args, &generate_random_data(3000))
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(
        output.stderr,
        "xz: Adjusted LZMA2 dictionary size from 64 MiB to 3 MiB to not exceed the memory \
         usage limit of 40 MiB\n\
         xz: Adjusted LZMA2 dictionary size for --filters1 from 64 MiB to 3 MiB to not exceed \
         the memory usage limit of 40 MiB\n"
    );
});

// Test that the `.lzma` format accepts only LZMA1, whose options are used, and that `.xz`
// refuses LZMA1, like upstream.
add_test!(lzma_format_uses_lzma1_options, async {
    let data = test_data();
    let mut fixture = Fixture::with_file("unused", b"");

    for options in [
        &["--lzma1=preset=1"][..],
        &["--lzma1=dict=1MiB,lc=1,lp=2,pb=0"],
        &["--filters=lzma1:preset=3"],
        &["--lzma2", "-9", "--lzma1"],
    ] {
        let args = [&["-c", "-F", "lzma"], options].concat();
        let output = fixture.run_cargo_like_upstream("xz", &args, &data).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        let decompressed = fixture
            .run_cargo_like_upstream("xz", &["-dc"], &output.stdout_raw)
            .await;
        assert!(decompressed.stdout_raw == data, "{args:?}");
    }

    let cases: &[(&[&str], &str)] = &[
        (
            &["-F", "lzma", "--lzma2"],
            "xz: The .lzma format supports only the LZMA1 filter\n",
        ),
        (
            &["-F", "lzma", "--x86", "--lzma1"],
            "xz: The .lzma format supports only the LZMA1 filter\n",
        ),
        (
            &["--lzma1"],
            "xz: LZMA1 cannot be used with the .xz format\n",
        ),
        (
            &["--filters=x86 lzma1"],
            "xz: LZMA1 cannot be used with the .xz format\n",
        ),
    ];
    for &(options, message) in cases {
        let args = [&["-c"], options].concat();
        let output = fixture.run_cargo_like_upstream("xz", &args, &data).await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(output.stderr, message, "{args:?}");
    }
});

// Test that raw data is compressed with the filter chain, or with the preset after a warning,
// and decompressed with the same options, like upstream.
add_test!(raw_format_uses_filter_chains_and_presets, async {
    const WARNING: &str = "xz: Using a preset in raw mode is discouraged.\n\
                           xz: The exact options of the presets may vary between software \
                           versions.\n";

    let data = test_data();
    let mut fixture = Fixture::with_file("unused", b"");
    let cases: &[(&[&str], &str)] = &[
        (&[], WARNING),
        (&["-3e"], WARNING),
        (&["-q"], ""),
        (&["--x86", "--lzma1=preset=1"], ""),
        (&["--filters=delta:dist=2 lzma2:preset=0"], ""),
        (&["--arm64", "--lzma2"], ""),
    ];
    for &(options, warning) in cases {
        let args = [&["-c", "-F", "raw"], options].concat();
        let output = fixture.run_cargo_like_upstream("xz", &args, &data).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(output.stderr, warning, "{args:?}");

        let args = [&["-dc", "-F", "raw"], options].concat();
        let decompressed = fixture
            .run_cargo_like_upstream("xz", &args, &output.stdout_raw)
            .await;
        assert!(decompressed.status.success(), "{args:?}");
        assert_eq!(decompressed.stderr, warning, "{args:?}");
        assert!(decompressed.stdout_raw == data, "{args:?}");
    }
});

// Test that invalid filter options and filter chains are reported like upstream.
add_test!(invalid_filter_options_are_reported, async {
    let cases: &[(&[&str], &str)] = &[
        (
            &["--lzma2=foo"],
            "xz: foo: Options must be 'name=value' pairs separated with commas\n",
        ),
        (&["--lzma2=foo=1"], "xz: foo: Invalid option name\n"),
        (&["--lzma2=mode=slow"], "xz: slow: Invalid option value\n"),
        (
            &["--lzma2=preset=9x"],
            "xz: Unsupported LZMA1/LZMA2 preset: 9x\n",
        ),
        (
            &["--lzma2=lc=3,lp=2"],
            "xz: The sum of lc and lp must not exceed 4\n",
        ),
        (
            &["--delta=dist=300"],
            "xz: Value of the option 'dist' must be in the range [1, 256]\n",
        ),
        (
            &["--x86=start=foo"],
            "xz: foo: Value is not a non-negative decimal integer\n",
        ),
        (
            &["--x86", "--x86", "--x86", "--x86", "--lzma2"],
            "xz: Maximum number of filters is four\n",
        ),
        (
            &["--filters=lzma2:foo=1"],
            "xz: Error in --filters=FILTERS option:\nxz: lzma2:foo=1\nxz:       ^\n\
             xz: Unknown option name\n",
        ),
        (
            &["--filters=x86"],
            "xz: Error in --filters=FILTERS option:\nxz: x86\nxz:    ^\n\
             xz: Invalid filter chain ('lzma2' missing at the end?)\n",
        ),
        (
            &["--filters1=lzma1", "--block-list=1:5"],
            "xz: Error in --filters1=FILTERS option:\nxz: lzma1\nxz: ^\n\
             xz: This filter cannot be used in the .xz format\n",
        ),
        (
            &["--block-list=1:5,3:4", "--filters3=1"],
            "xz: filter chain 1 used by --block-list but not specified with --filters1=\n",
        ),
        (
            &["-T+1", "--x86"],
            "xz: Unsupported options in filter chain 0\n",
        ),
        (
            &["-T1", "--x86"],
            "xz: Unsupported filter chain or filter options\n",
        ),
        (
            &[
                "-T1",
                "--flush-timeout=100",
                "--block-list=1:100,2:100",
                "--filters1=lzma2",
                "--filters2=x86 lzma2",
            ],
            "xz: Filter chain 2 is incompatible with --flush-timeout\n",
        ),
    ];

    for &(options, message) in cases {
        let mut fixture = Fixture::with_file("unused", b"");
        let args = [&["-c"], options].concat();
        let output = fixture.run_cargo_like_upstream("xz", &args, b"data").await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout_raw.is_empty(), "{args:?}");
        assert_eq!(output.stderr, message, "{args:?}");
    }
});

// Test that `--filters-help` lists the filters like upstream, without the introduction if
// `--robot` is given before it, and that filter options before it are checked.
add_test!(filters_help_lists_filters, async {
    let mut fixture = Fixture::with_file("unused", b"");

    let output = fixture
        .run_cargo_like_upstream("xz", &["--filters-help"], b"")
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert!(output
        .stdout
        .starts_with("Filter chains are set using the --filters=FILTERS or --filters1=FILTERS"));
    assert!(output.stdout.contains("\nx86:start=<0-4294967295>\n"));
    assert!(output.stdout.ends_with("\ndelta:dist=<1-256>\n"));

    let robot = fixture
        .run_cargo_like_upstream("xz", &["--robot", "--filters-help"], b"")
        .await;
    assert!(robot.status.success(), "{}", robot.stderr);
    assert!(robot
        .stdout
        .starts_with("lzma2:preset=<0-9[e]>,dict=<4KiB-1536MiB>,"));
    assert!(output.stdout.ends_with(&robot.stdout));

    let late_robot = fixture
        .run_cargo_like_upstream("xz", &["--filters-help", "--robot"], b"")
        .await;
    assert_eq!(late_robot.stdout, output.stdout);

    let repeated = fixture
        .run_cargo_like_upstream(
            "xz",
            &["--filters-help", "--lzma2=foo", "--filters-help"],
            b"",
        )
        .await;
    assert!(repeated.status.success(), "{}", repeated.stderr);
    assert_eq!(repeated.stdout, output.stdout);

    for (args, message) in [
        (
            &["--lzma2=foo", "--filters-help"][..],
            "xz: foo: Options must be 'name=value' pairs separated with commas\n",
        ),
        (
            &["-M", "foo", "--filters-help"],
            "xz: foo: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-T", "foo", "--filters-help"],
            "xz: foo: Value is not a non-negative decimal integer\n",
        ),
    ] {
        let error = fixture.run_cargo_like_upstream("xz", args, b"").await;
        assert_eq!(error.status.code(), Some(1), "{args:?}");
        assert!(error.stdout.is_empty(), "{args:?}");
        assert_eq!(error.stderr, message, "{args:?}");
    }
});

// Test that the error of the first invalid option on the command line is reported like
// upstream, whether it is a filter option or another option whose value upstream checks as
// soon as it reads it.
add_test!(first_invalid_option_is_reported, async {
    let not_integer = "xz: foo: Value is not a non-negative decimal integer\n";
    let not_pairs = "xz: foo: Options must be 'name=value' pairs separated with commas\n";
    let cases: &[(&[&str], &str)] = &[
        (&["-T", "foo", "--lzma2=foo"], not_integer),
        (&["--lzma2=foo", "-T", "foo"], not_pairs),
        (
            &["--format=bar", "--lzma2=foo"],
            "xz: bar: Unknown file format type\n",
        ),
        (
            &["-C", "bar", "--lzma2=foo"],
            "xz: bar: Unsupported integrity check type\n",
        ),
        (
            &["-C", "bar", "-F", "lzma"],
            "xz: bar: Unsupported integrity check type\n",
        ),
        (
            &["-S", "a/b", "--lzma2=foo"],
            "xz: a/b: Invalid filename suffix\n",
        ),
        (&["--block-size=foo", "--lzma2=foo"], not_integer),
        (&["--block-list=foo", "--lzma2=foo"], not_integer),
        (&["--flush-timeout=foo", "--lzma2=foo"], not_integer),
        (&["--lzma2=foo", "--memlimit-compress=foo"], not_pairs),
        (&["--memlimit-decompress=foo", "--filters=foo"], not_integer),
        (
            &["--block-size=1", "--block-size=foo", "-T", "1"],
            not_integer,
        ),
    ];

    for &(options, message) in cases {
        let mut fixture = Fixture::with_file("unused", b"");
        let args = [&["-c"], options].concat();
        let output = fixture.run_cargo_like_upstream("xz", &args, b"data").await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout_raw.is_empty(), "{args:?}");
        assert_eq!(output.stderr, message, "{args:?}");
    }
});

// Like upstream since 5.8.4, non-printable characters in a filter chain string with an
// error are printed as question marks, so that a newline does not split the string over
// lines.
add_test!(filter_chain_string_masks_nonprint, async {
    let cases: &[(&str, &str)] = &[
        (
            "--filters=lzma2:foo=1\nx",
            "xz: Error in --filters=FILTERS option:\nxz: lzma2:foo=1?x\nxz:       ^\n\
             xz: Unknown option name\n",
        ),
        (
            "--filters2=x86:\tstart=1\x7f",
            "xz: Error in --filters2=FILTERS option:\nxz: x86:?start=1?\nxz:     ^\n\
             xz: Unknown option name\n",
        ),
    ];

    for &(option, message) in cases {
        let mut fixture = Fixture::with_file("unused", b"");
        let output = fixture
            .run_cargo_like_upstream("xz", &["-c", option], b"data")
            .await;
        assert_eq!(output.status.code(), Some(1), "{option:?}");
        assert_eq!(output.stderr, message, "{option:?}");
    }
});

// Test that, like upstream, the output that the encoder has produced before failing is
// written: the multi-threaded encoder rejects the options of a filter only once it starts
// a Block, after it has written the Stream Header, and further files are still processed.
add_test!(encoder_error_writes_output_before_it, async {
    let mut fixture = Fixture::with_files(&["small", "empty"], &[b"hello world\n", b""]);
    let output = fixture
        .run_cargo_like_upstream("xz", &["-c", "-T2", "--arm=start=2", "--lzma2"], b"data")
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, "xz: (stdin): Unsupported options\n");
    assert_eq!(
        output.stdout_raw,
        [0xFD, b'7', b'z', b'X', b'Z', 0, 0, 4, 0xE6, 0xD6, 0xB4, 0x46]
    );

    for upstream in [false, true] {
        let mut fixture = Fixture::with_files(&["small", "empty"], &[b"hello world\n", b""]);
        let (small, empty) = (fixture.path("small"), fixture.path("empty"));
        let args = ["-c", "-T2", "--arm=start=2", "--lzma2", &small, &empty];
        let (output, program) = if upstream {
            let Some(output) = fixture.run_upstream("xz", &args).await else {
                continue;
            };
            (output, find_upstream_binary("xz").unwrap())
        } else {
            (fixture.run_cargo("xz", &args).await, "xz".to_owned())
        };
        assert_eq!(output.status.code(), Some(1), "upstream: {upstream}");
        assert_eq!(
            output.stderr,
            format!("{program}: {small}: Unsupported options\n")
        );
        // The Stream Header of the first file is followed by the Stream of the empty file.
        assert_eq!(output.stdout_raw.len(), 12 + 32, "upstream: {upstream}");
        let decompressed = fixture
            .run_cargo_like_upstream("xz", &["-dc"], &output.stdout_raw[12..])
            .await;
        assert!(decompressed.status.success(), "{}", decompressed.stderr);
    }
});

// Test that, like upstream, failing to change to the filter chain of the next Block of
// `--block-list` is a fatal error: no statistics follow it and no further files are
// processed, and the output file is left as far as the output buffer has been written,
// while the input file is kept.
add_test!(filter_chain_change_error_is_fatal, async {
    const ARGS: [&str; 3] = [
        "-T1",
        "--filters1=arm:start=2 lzma2",
        "--block-list=0:30000,1:100",
    ];
    let s1 = generate_random_data(300_000);
    let s2 = generate_random_data(40_893);

    let mut fixture = Fixture::with_file("unused", b"");
    let args = [&["-cv"], &ARGS[..]].concat();
    let output = fixture.run_cargo_like_upstream("xz", &args, &s1).await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        "(stdin): 29.3 KiB / 29.3 KiB = 1.001\n\
         xz: Error changing to filter chain 1: Unsupported options\n"
    );
    // Only the full output buffers have been written.
    assert_eq!(output.stdout_raw.len(), 3 * 8192);
    let stdout = output.stdout_raw;

    for upstream in [false, true] {
        let mut fixture = Fixture::with_files(&["s1", "s2"], &[&s1, &s2]);
        let (path1, path2) = (fixture.path("s1"), fixture.path("s2"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            std::fs::set_permissions(&path1, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let args = [&ARGS[..], &[&path1, &path2]].concat();
        let (output, program) = if upstream {
            let Some(output) = fixture.run_upstream("xz", &args).await else {
                continue;
            };
            (output, find_upstream_binary("xz").unwrap())
        } else {
            (fixture.run_cargo("xz", &args).await, "xz".to_owned())
        };
        assert_eq!(output.status.code(), Some(1), "upstream: {upstream}");
        assert_eq!(
            output.stderr,
            format!("{program}: Error changing to filter chain 1: Unsupported options\n")
        );
        fixture.assert_files(&["s1", "s2"], &[&s1, &s2]);
        let compressed = std::fs::read(fixture.compressed_path("s1")).unwrap();
        assert_eq!(compressed.len(), stdout.len(), "upstream: {upstream}");
        assert!(compressed == stdout, "upstream: {upstream}");
        // The attributes of the input file are never copied to the output file.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let metadata = std::fs::metadata(fixture.compressed_path("s1")).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        }
        assert!(!fixture.file_exists("s2.xz"));
    }
});
