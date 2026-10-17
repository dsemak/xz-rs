//! Tests of `--block-size`, `--block-list` and `--flush-timeout`.

use crate::add_test;
use crate::common::{generate_random_data, BinaryType, Fixture};

/// Returns the uncompressed sizes of the Blocks of the `.xz` data `compressed`, as listed by
/// `xz --robot --list --verbose`.
async fn block_sizes(fixture: &mut Fixture, compressed: &[u8]) -> Vec<u64> {
    const FILE_NAME: &str = "blocks.xz";

    std::fs::write(fixture.path(FILE_NAME), compressed).unwrap();
    let output = fixture
        .run_cargo("xz", &["--robot", "-lv", &fixture.path(FILE_NAME)])
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    output
        .stdout
        .lines()
        .filter_map(|line| line.strip_prefix("block\t"))
        .map(|fields| fields.split('\t').nth(6).unwrap().parse().unwrap())
        .collect()
}

// Test that the Blocks end where `--block-size` and `--block-list` say, in single-threaded
// and multi-threaded mode and with the last value of a repeated option, and that the output
// is identical to upstream. `-T+1` selects the multi-threaded encoder on any host, whereas
// `-T2` is cut down to the single-threaded encoder when there are at most 2 CPUs.
add_test!(block_size_and_list_set_block_boundaries, async {
    let data = generate_random_data(20_000);
    let cases: &[(&[&str], &[u64])] = &[
        (&["-T1", "--block-size=6000"], &[6000, 6000, 6000, 2000]),
        (&["-T+1", "--block-size=6000"], &[6000, 6000, 6000, 2000]),
        (
            &["-T1", "--block-list=1000,4000"],
            &[1000, 4000, 4000, 4000, 4000, 3000],
        ),
        (
            &["-T+1", "--block-list=1000,4000"],
            &[1000, 4000, 4000, 4000, 4000, 3000],
        ),
        (&["-T1", "--block-list=1000,,0"], &[1000, 1000, 18_000]),
        (&["-T+1", "--block-list=0:3KiB,0"], &[3072, 16_928]),
        (
            &["-T1", "--block-size=3000", "--block-list=1000,7000"],
            &[1000, 3000, 3000, 1000, 3000, 3000, 1000, 3000, 2000],
        ),
        (
            &["-T+1", "--block-size=3000", "--block-list=1000,7000"],
            &[1000, 3000, 3000, 1000, 3000, 3000, 1000, 3000, 2000],
        ),
        (&["-T1", "--block-size=0"], &[20_000]),
        (
            &[
                "-T+1",
                "--block-size=1",
                "--block-list=1:5",
                "--block-list=5,0",
                "--block-size=0",
            ],
            &[5, 19_995],
        ),
    ];

    for &(args, expected) in cases {
        let mut fixture = Fixture::with_file("unused", b"");
        let args = [&["-c", "-1"], args].concat();
        let output = fixture.run_cargo_like_upstream("xz", &args, &data).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert_eq!(
            block_sizes(&mut fixture, &output.stdout_raw).await,
            expected,
            "{args:?}"
        );

        let decompressed = fixture
            .run_cargo_like_upstream("xz", &["-dc"], &output.stdout_raw)
            .await;
        assert!(decompressed.stdout_raw == data, "{args:?}");
    }
});

// Test that invalid values of `--block-size` and `--block-list` are reported like upstream
// does, as is a filter chain number in `--block-list` that isn't set with `--filters1` to
// `--filters9`, and a Block size too large for the multi-threaded encoder. `-T+1` selects
// that encoder on any host, whereas `-T2` is cut down to the single-threaded encoder when
// there are at most 2 CPUs.
add_test!(block_options_report_invalid_values, async {
    let cases: &[(&[&str], &str)] = &[
        (
            &["-T+1", "--block-size=max"],
            "xz: Unsupported filter chain or filter options",
        ),
        (
            &["-T+1", "--block-size=1000000000000000"],
            "xz: Unsupported filter chain or filter options",
        ),
        (
            &["--block-size=9223372036854775808"],
            "Value of the option 'block-size' must be in the range [0, 9223372036854775807]",
        ),
        (&["--block-size=1X"], "X: Invalid multiplier suffix"),
        (&["--block-list="], ": Invalid argument to --block-list"),
        (&["--block-list=,5"], ",5: Invalid argument to --block-list"),
        (
            &["--block-list=5,0,"],
            "0 can only be used as the last element in --block-list",
        ),
        (
            &["--block-list=4:"],
            "In --block-list, block size is missing after filter chain number '4:'",
        ),
        (&["--block-list=10:5"], ":5: Invalid multiplier suffix"),
        (
            &["--block-list=3:100,0:5,1:7"],
            "filter chain 1 used by --block-list but not specified with --filters1=",
        ),
        (
            &["--block-list=-1"],
            "-1: Value is not a non-negative decimal integer",
        ),
        (
            &["--flush-timeout=x"],
            "x: Value is not a non-negative decimal integer",
        ),
    ];

    for &(args, message) in cases {
        let mut fixture = Fixture::with_file("unused", b"");
        let args = [&["-c"], args].concat();
        let output = fixture.run_cargo_like_upstream("xz", &args, b"data").await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout_raw.is_empty(), "{args:?}");
        assert!(
            output
                .stderr
                .lines()
                .next()
                .unwrap_or_default()
                .ends_with(message),
            "{args:?}: {}",
            output.stderr
        );
    }
});

// Test that `--block-list` is ignored with a warning unless compressing to `.xz`, which then
// doesn't check its filter chain numbers, and that `--block-size` is ignored silently.
add_test!(block_list_ignored_unless_compressing_to_xz, async {
    const WARNING: &str = "xz: --block-list is ignored unless compressing to the .xz format";

    let mut fixture = Fixture::with_file("unused", b"");
    let compressed = fixture
        .run_cargo_like_upstream("xz", &["-c"], b"data")
        .await
        .stdout_raw;

    let cases: &[(&[&str], &[u8], bool)] = &[
        (&["-c", "-F", "lzma", "--block-list=1:100"], b"data", true),
        (
            &["-c", "-F", "raw", "--lzma1=", "--block-list=100"],
            b"data",
            true,
        ),
        (&["-c", "-F", "lzma", "--block-size=1"], b"data", false),
        (&["-dc", "--block-list=100"], &compressed, true),
        (&["-t", "--block-list=100"], &compressed, true),
        (&["-qc", "-F", "lzma", "--block-list=100"], b"data", false),
    ];
    for &(args, input, warns) in cases {
        let output = fixture.run_cargo_like_upstream("xz", args, input).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        let expected = if warns { WARNING } else { "" };
        assert_eq!(output.stderr.trim_end(), expected, "{args:?}");
    }
});

// Test that `--flush-timeout` switches to single-threaded mode like upstream, with a warning
// unless a single thread was asked for, and that it is refused with filters that can't flush.
add_test!(flush_timeout_uses_single_threaded_mode, async {
    const WARNING: &str = "xz: Switching to single-threaded mode due to --flush-timeout";

    let data = generate_random_data(20_000);
    let mut fixture = Fixture::with_file("unused", b"");
    let single_threaded = fixture
        .run_cargo_like_upstream("xz", &["-c", "-T1"], &data)
        .await;

    // The timeout is long enough not to pass while the input is written.
    for (threads, warns) in [("-T1", false), ("-T2", true), ("-T+1", true), ("-T0", true)] {
        let args = ["-c", threads, "--flush-timeout=100000"];
        let output = fixture.run_cargo_like_upstream("xz", &args, &data).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert!(output.stdout_raw == single_threaded.stdout_raw, "{args:?}");
        let expected = if warns { WARNING } else { "" };
        assert_eq!(output.stderr.trim_end(), expected, "{args:?}");
    }

    for args in [
        &["-c", "-F", "lzma", "--flush-timeout=100"][..],
        &["-c", "-F", "raw", "--lzma1=preset=1", "--flush-timeout=100"],
        &["-c", "--filters=x86 lzma2", "--flush-timeout=100"],
    ] {
        let output = fixture.run_cargo_like_upstream("xz", args, &data).await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            output.stderr.trim_end(),
            "xz: Filter chain 0 is incompatible with --flush-timeout",
            "{args:?}"
        );
    }

    // An invalid filter chain is reported without the warning, as upstream reports it first.
    for args in [
        &["-c", "-T+1", "--filters=bogus", "--flush-timeout=100"][..],
        &["-c", "-T+1", "--lzma1=preset=1", "--flush-timeout=100"],
    ] {
        let output = fixture
            .run_with_stdin_raw(BinaryType::cargo("xz"), args, &data)
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            !output.stderr.contains(WARNING),
            "{args:?}: {}",
            output.stderr
        );
    }
});

// Test that with `--flush-timeout`, the data read so far is compressed and written out once no
// more input has arrived for the timeout, so that it can be decompressed while the input is
// still open.
#[cfg(unix)]
add_test!(flush_timeout_flushes_pending_output, async {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    const FIRST: &[u8] = b"first line\n";
    const SECOND: &[u8] = b"second line\n";

    let mut child = Command::new(BinaryType::cargo("xz").get_path())
        .args(["-T1", "--flush-timeout=50"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (chunks_tx, chunks_rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut buf = [0; 4096];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if chunks_tx.send(buf[..read].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    // The first line must be flushed while the input is still open.
    stdin.write_all(FIRST).unwrap();
    let mut flushed = Vec::new();
    let mut fixture = Fixture::with_file("unused", b"");
    loop {
        let chunk = chunks_rx
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|_| {
                let _ = child.kill();
                panic!("the first line wasn't flushed");
            });
        flushed.extend_from_slice(&chunk);
        let partial = fixture
            .run_with_stdin_raw(BinaryType::cargo("xz"), &["-dc"], &flushed)
            .await;
        if partial.stdout_raw == FIRST {
            break;
        }
    }

    stdin.write_all(SECOND).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
    flushed.extend(chunks_rx.try_iter().flatten());

    let output = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-dc"], &flushed)
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert!(output.stdout_raw == [FIRST, SECOND].concat());
});
