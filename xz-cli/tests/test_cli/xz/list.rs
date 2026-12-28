//! Output of `xz --list`.
//!
//! Runs in the C locale, so numbers have no thousands separators. If upstream `xz` is
//! installed, its output is compared too.

use crate::add_test;
use crate::common::{Fixture, Vector};

/// Memory that liblzma needs to decode LZMA2 with a 64 KiB dictionary, in bytes.
///
/// On x86 with SSE2, liblzma copies matches in 32-byte pieces and allocates as many spare
/// bytes after the dictionary.
const LZMA2_64KIB_MEMUSAGE: u64 = if cfg!(all(
    any(target_arch = "x86", target_arch = "x86_64"),
    target_feature = "sse2"
)) {
    131_736
} else {
    131_704
};

/// Memory that the ARM64 filter adds to [`LZMA2_64KIB_MEMUSAGE`], in bytes.
const ARM64_FILTER_MEMUSAGE: u64 = 1024;

/// Creates a fixture with the bundled test vectors `names`.
fn fixture_with(names: &[&str]) -> Fixture {
    let vectors: Vec<Vector> = names.iter().map(|name| Vector::bundled(name)).collect();
    Fixture::with_vectors(&vectors)
}

/// Runs `xz` with `options` and the files `names` in the C locale, and returns its exit code,
/// stdout and stderr with the fixture directory stripped from file names.
async fn run_list(
    fixture: &mut Fixture,
    options: &[&str],
    names: &[&str],
) -> (Option<i32>, String, String) {
    let paths: Vec<String> = names.iter().map(|name| fixture.path(name)).collect();
    let args: Vec<&str> = options
        .iter()
        .copied()
        .chain(paths.iter().map(String::as_str))
        .collect();
    let output = fixture
        .run_cargo_like_upstream_with_env("xz", &args, b"", &[("LC_ALL", "C")])
        .await;
    let dir = format!("{}/", fixture.root_dir_path().display());
    (
        output.status.code(),
        output.stdout.replace(&dir, ""),
        output.stderr.replace(&dir, ""),
    )
}

// Sizes below 10000 B are shown in bytes and larger ones rounded to one decimal, an
// undefined ratio as "---", and the checks of all streams by name, followed by the totals.
add_test!(list_shows_sizes_ratios_checks_and_totals, async {
    let names = [
        "good-1-check-crc32.xz",
        "good-0pad-empty.xz",
        "good-1-delta-lzma2.tiff.xz",
        "unsupported-check.xz",
        "good-1-check-sha256.xz",
    ];
    let mut fixture = fixture_with(&names);
    let (code, stdout, stderr) = run_list(&mut fixture, &["-l"], &names).await;

    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        concat!(
            "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename\n",
            "    1       1         68 B         13 B  5.231  CRC32   good-1-check-crc32.xz\n",
            "    1       0         36 B          0 B    ---  CRC32   good-0pad-empty.xz\n",
            "    1       1     50.1 KiB    907.4 KiB  0.055  CRC32   good-1-delta-lzma2.tiff.xz\n",
            "    1       1         68 B         13 B  5.231  Unknown-2 unsupported-check.xz\n",
            "    1       1         96 B         13 B  7.385  SHA-256 good-1-check-sha256.xz\n",
            "-------------------------------------------------------------------------------\n",
            "    5       4     50.4 KiB    907.4 KiB  0.056  CRC32,Unknown-2,SHA-256 5 files\n",
        )
    );
    assert_eq!(stderr, "");
});

// The headings are written only before the first file that is listed, and files that
// can't be listed don't count for the totals.
add_test!(
    list_writes_headings_and_totals_only_for_listed_files,
    async {
        let names = ["bad-1-block_header-1.xz", "good-1-check-crc32.xz"];
        let mut fixture = fixture_with(&names);
        let (code, stdout, stderr) = run_list(&mut fixture, &["-l"], &names).await;

        assert_eq!(code, Some(1));
        assert_eq!(
            stdout,
            concat!(
                "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename\n",
                "    1       1         68 B         13 B  5.231  CRC32   good-1-check-crc32.xz\n",
            )
        );
        assert_eq!(
            stderr,
            "xz: bad-1-block_header-1.xz: Compressed data is corrupt\n"
        );
    }
);

// With --verbose, each file is shown with its streams and blocks after its name and
// position, and the totals of several files follow.
add_test!(list_verbose_shows_streams_blocks_and_totals, async {
    let names = ["good-0catpad-empty.xz", "good-1-check-crc64.xz"];
    let mut fixture = fixture_with(&names);
    let (code, stdout, stderr) = run_list(&mut fixture, &["-lv"], &names).await;

    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        concat!(
            "good-0catpad-empty.xz (1/2)\n",
            "  Streams:           2\n",
            "  Blocks:            0\n",
            "  Compressed size:   68 B\n",
            "  Uncompressed size: 0 B\n",
            "  Ratio:             ---\n",
            "  Check:             CRC32\n",
            "  Stream Padding:    4 B\n",
            "  Streams:\n",
            "    Stream    Blocks      CompOffset    UncompOffset        CompSize      UncompSize  Ratio  Check      Padding\n",
            "         1         0               0               0              32               0    ---  CRC32            4\n",
            "         2         0              36               0              32               0    ---  CRC32            0\n",
            "\n",
            "good-1-check-crc64.xz (2/2)\n",
            "  Streams:           1\n",
            "  Blocks:            1\n",
            "  Compressed size:   72 B\n",
            "  Uncompressed size: 13 B\n",
            "  Ratio:             5.538\n",
            "  Check:             CRC64\n",
            "  Stream Padding:    0 B\n",
            "  Streams:\n",
            "    Stream    Blocks      CompOffset    UncompOffset        CompSize      UncompSize  Ratio  Check      Padding\n",
            "         1         1               0               0              72              13  5.538  CRC64            0\n",
            "  Blocks:\n",
            "    Stream     Block      CompOffset    UncompOffset       TotalSize      UncompSize  Ratio  Check\n",
            "         1         1              12               0              40              13  3.077  CRC64\n",
            "\n",
            "Totals:\n",
            "  Number of files:   2\n",
            "  Streams:           3\n",
            "  Blocks:            1\n",
            "  Compressed size:   140 B\n",
            "  Uncompressed size: 13 B\n",
            "  Ratio:             ---\n",
            "  Check:             CRC32, CRC64\n",
            "  Stream Padding:    4 B\n",
        )
    );
    assert_eq!(stderr, "");
});

// With --verbose twice, the Block Headers and Check fields are shown too, together with
// the memory needed and the oldest XZ Utils version that decompresses the files.
add_test!(list_very_verbose_shows_block_details, async {
    let names = ["good-1-check-sha256.xz", "good-1-empty-bcj-lzma2.xz"];
    let mut fixture = fixture_with(&names);
    let (code, stdout, stderr) = run_list(&mut fixture, &["-lvv"], &names).await;

    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        concat!(
            "good-1-check-sha256.xz (1/2)\n",
            "  Streams:           1\n",
            "  Blocks:            1\n",
            "  Compressed size:   96 B\n",
            "  Uncompressed size: 13 B\n",
            "  Ratio:             7.385\n",
            "  Check:             SHA-256\n",
            "  Stream Padding:    0 B\n",
            "  Streams:\n",
            "    Stream    Blocks      CompOffset    UncompOffset        CompSize      UncompSize  Ratio  Check      Padding\n",
            "         1         1               0               0              96              13  7.385  SHA-256          0\n",
            "  Blocks:\n",
            "    Stream     Block      CompOffset    UncompOffset       TotalSize      UncompSize  Ratio  Check      CheckVal                                                          Header  Flags        CompSize    MemUsage  Filters\n",
            "         1         1              12               0              64              13  4.923  SHA-256    8e5935e7e13368cd9688fe8f48a0955293676a021562582c7e848dafe13fb046      12  --                 20       1 MiB  --lzma2=dict=64KiB\n",
            "  Memory needed:     1 MiB\n",
            "  Sizes in headers:  No\n",
            "  Minimum XZ Utils version: 5.0.0\n",
            "\n",
            "good-1-empty-bcj-lzma2.xz (2/2)\n",
            "  Streams:           1\n",
            "  Blocks:            1\n",
            "  Compressed size:   52 B\n",
            "  Uncompressed size: 0 B\n",
            "  Ratio:             ---\n",
            "  Check:             CRC32\n",
            "  Stream Padding:    0 B\n",
            "  Streams:\n",
            "    Stream    Blocks      CompOffset    UncompOffset        CompSize      UncompSize  Ratio  Check      Padding\n",
            "         1         1               0               0              52               0    ---  CRC32            0\n",
            "  Blocks:\n",
            "    Stream     Block      CompOffset    UncompOffset       TotalSize      UncompSize  Ratio  Check      CheckVal  Header  Flags        CompSize    MemUsage  Filters\n",
            "         1         1              12               0              20               0    ---  CRC32      00000000      12  --                  1       1 MiB  --powerpc --lzma2=dict=4KiB\n",
            "  Memory needed:     1 MiB\n",
            "  Sizes in headers:  No\n",
            "  Minimum XZ Utils version: 5.0.2\n",
            "\n",
            "Totals:\n",
            "  Number of files:   2\n",
            "  Streams:           2\n",
            "  Blocks:            2\n",
            "  Compressed size:   148 B\n",
            "  Uncompressed size: 13 B\n",
            "  Ratio:             ---\n",
            "  Check:             CRC32, SHA-256\n",
            "  Stream Padding:    0 B\n",
            "  Memory needed:     1 MiB\n",
            "  Sizes in headers:  No\n",
            "  Minimum XZ Utils version: 5.0.2\n",
        )
    );
    assert_eq!(stderr, "");
});

// A corrupt Block Header stops the output about the file at its block, and the next file
// is listed.
add_test!(list_very_verbose_stops_at_corrupt_block_header, async {
    let names = ["bad-1-block_header-3.xz", "unsupported-filter_flags-1.xz"];
    let mut fixture = fixture_with(&names);
    let (code, stdout, stderr) = run_list(&mut fixture, &["-lvv"], &names).await;

    let file = |name: &str, position: &str| {
        format!(
            concat!(
                "{} ({})\n",
                "  Streams:           1\n",
                "  Blocks:            1\n",
                "  Compressed size:   68 B\n",
                "  Uncompressed size: 13 B\n",
                "  Ratio:             5.231\n",
                "  Check:             CRC32\n",
                "  Stream Padding:    0 B\n",
                "  Streams:\n",
                "    Stream    Blocks      CompOffset    UncompOffset        CompSize      UncompSize  Ratio  Check      Padding\n",
                "         1         1               0               0              68              13  5.231  CRC32            0\n",
                "  Blocks:\n",
                "    Stream     Block      CompOffset    UncompOffset       TotalSize      UncompSize  Ratio  Check      CheckVal  Header  Flags        CompSize    MemUsage  Filters\n",
            ),
            name, position
        )
    };
    assert_eq!(code, Some(1));
    assert_eq!(
        stdout,
        format!(
            "{}\n{}",
            file("bad-1-block_header-3.xz", "1/2"),
            file("unsupported-filter_flags-1.xz", "2/2")
        )
    );
    assert_eq!(
        stderr,
        concat!(
            "xz: bad-1-block_header-3.xz: Compressed data is corrupt\n",
            "xz: unsupported-filter_flags-1.xz: Unsupported options\n",
        )
    );
});

// With --robot, each file is shown with a name and a file line, and the totals follow even
// for a single file.
add_test!(list_robot_shows_files_and_totals, async {
    let names = ["good-2-lzma2.xz", "good-0catpad-empty.xz"];
    let mut fixture = fixture_with(&names);
    let (code, stdout, stderr) = run_list(&mut fixture, &["--robot", "-l"], &names).await;

    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        concat!(
            "name\tgood-2-lzma2.xz\n",
            "file\t1\t2\t92\t13\t7.077\tCRC32\t0\n",
            "name\tgood-0catpad-empty.xz\n",
            "file\t2\t0\t68\t0\t---\tCRC32\t4\n",
            "totals\t3\t2\t160\t13\t---\tCRC32\t4\t2\n",
        )
    );
    assert_eq!(stderr, "");

    let (code, stdout, _) = run_list(&mut fixture, &["--robot", "-l"], &names[..1]).await;
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        concat!(
            "name\tgood-2-lzma2.xz\n",
            "file\t1\t2\t92\t13\t7.077\tCRC32\t0\n",
            "totals\t1\t2\t92\t13\t7.077\tCRC32\t0\t1\n",
        )
    );
});

// With --robot and --verbose, the streams and blocks of each file are shown too.
add_test!(list_robot_verbose_shows_streams_and_blocks, async {
    let names = ["good-2-lzma2.xz", "good-1-check-none.xz"];
    let mut fixture = fixture_with(&names);
    let (code, stdout, stderr) = run_list(&mut fixture, &["--robot", "-lv"], &names).await;

    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        concat!(
            "name\tgood-2-lzma2.xz\n",
            "file\t1\t2\t92\t13\t7.077\tCRC32\t0\n",
            "stream\t1\t2\t0\t0\t92\t13\t7.077\tCRC32\t0\n",
            "block\t1\t1\t1\t12\t0\t28\t6\t4.667\tCRC32\n",
            "block\t1\t2\t2\t40\t6\t28\t7\t4.000\tCRC32\n",
            "name\tgood-1-check-none.xz\n",
            "file\t1\t1\t64\t13\t4.923\tNone\t0\n",
            "stream\t1\t1\t0\t0\t64\t13\t4.923\tNone\t0\n",
            "block\t1\t1\t1\t12\t0\t32\t13\t2.462\tNone\n",
            "totals\t2\t3\t156\t26\t6.000\tNone,CRC32\t0\t2\n",
        )
    );
    assert_eq!(stderr, "");
});

// With --robot and --verbose twice, the block details and a summary of each file are shown
// too, and the totals are extended.
add_test!(list_robot_very_verbose_shows_block_details, async {
    let names = ["good-2-lzma2.xz", "good-1-arm64-lzma2-1.xz"];
    let mut fixture = fixture_with(&names);
    let (code, stdout, stderr) = run_list(&mut fixture, &["--robot", "-lvv"], &names).await;

    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        format!(
            concat!(
                "name\tgood-2-lzma2.xz\n",
                "file\t1\t2\t92\t13\t7.077\tCRC32\t0\n",
                "stream\t1\t2\t0\t0\t92\t13\t7.077\tCRC32\t0\n",
                "block\t1\t1\t1\t12\t0\t28\t6\t4.667\tCRC32\t31963516\t12\t--\t10\t{lzma2}\t--lzma2=dict=64KiB\n",
                "block\t1\t2\t2\t40\t6\t28\t7\t4.000\tCRC32\t53cad1dd\t12\t--\t11\t{lzma2}\t--lzma2=dict=64KiB\n",
                "summary\t{lzma2}\tno\t50000002\n",
                "name\tgood-1-arm64-lzma2-1.xz\n",
                "file\t1\t1\t512\t8576\t0.060\tCRC32\t0\n",
                "stream\t1\t1\t0\t0\t512\t8576\t0.060\tCRC32\t0\n",
                "block\t1\t1\t1\t12\t0\t476\t8576\t0.056\tCRC32\td4e17ca0\t12\t--\t459\t{arm64}\t--arm64 --lzma2=dict=64KiB\n",
                "summary\t{arm64}\tno\t50040002\n",
                "totals\t2\t3\t604\t8589\t0.070\tCRC32\t0\t2\t{arm64}\tno\t50040002\n",
            ),
            lzma2 = LZMA2_64KIB_MEMUSAGE,
            arm64 = LZMA2_64KIB_MEMUSAGE + ARM64_FILTER_MEMUSAGE,
        )
    );
    assert_eq!(stderr, "");
});

// With --robot, the totals are written even if no file could be listed.
add_test!(list_robot_writes_totals_without_listed_files, async {
    let names = ["bad-1-block_header-1.xz"];
    let mut fixture = fixture_with(&names);
    let (code, stdout, stderr) = run_list(&mut fixture, &["--robot", "-l"], &names).await;

    assert_eq!(code, Some(1));
    assert_eq!(stdout, "totals\t0\t0\t0\t0\t---\tNone\t0\t0\n");
    assert_eq!(
        stderr,
        "xz: bad-1-block_header-1.xz: Compressed data is corrupt\n"
    );
});

// Without --robot, neither the headings nor the totals are written if no file could be
// listed, and with --verbose only the names of the files are.
add_test!(
    list_writes_no_headings_or_totals_without_listed_files,
    async {
        let mut fixture = fixture_with(&["bad-1-block_header-1.xz"]);
        std::fs::write(fixture.root_dir_path().join("short.xz"), [0xfd; 20]).unwrap();
        let names = ["bad-1-block_header-1.xz", "short.xz", "missing.xz"];
        let diagnostics = concat!(
            "xz: bad-1-block_header-1.xz: Compressed data is corrupt\n",
            "xz: short.xz: Too small to be a valid .xz file\n",
            "xz: missing.xz: No such file or directory\n",
        );

        let (code, stdout, stderr) = run_list(&mut fixture, &["-l"], &names).await;
        assert_eq!(code, Some(1));
        assert_eq!(stdout, "");
        assert_eq!(stderr, diagnostics);

        for options in [&["-lv"][..], &["-lvv"]] {
            let (code, stdout, stderr) = run_list(&mut fixture, options, &names).await;
            assert_eq!(code, Some(1), "{options:?}");
            assert_eq!(
                stdout,
                concat!(
                    "bad-1-block_header-1.xz (1/3)\n",
                    "\n",
                    "short.xz (2/3)\n",
                    "\n",
                    "missing.xz (3/3)\n",
                ),
                "{options:?}"
            );
            assert_eq!(stderr, diagnostics, "{options:?}");
        }
    }
);

// A Stream whose Check ID liblzma doesn't support is listed in every mode without a warning,
// as only the Indexes and Block Headers are decoded.
add_test!(list_verbose_lists_unsupported_check, async {
    let names = ["unsupported-check.xz"];
    let mut fixture = fixture_with(&names);
    let summary = concat!(
        "unsupported-check.xz (1/1)\n",
        "  Streams:           1\n",
        "  Blocks:            1\n",
        "  Compressed size:   68 B\n",
        "  Uncompressed size: 13 B\n",
        "  Ratio:             5.231\n",
        "  Check:             Unknown-2\n",
        "  Stream Padding:    0 B\n",
        "  Streams:\n",
        "    Stream    Blocks      CompOffset    UncompOffset        CompSize      UncompSize  Ratio  Check      Padding\n",
        "         1         1               0               0              68              13  5.231  Unknown-2        0\n",
        "  Blocks:\n",
    );

    let (code, stdout, stderr) = run_list(&mut fixture, &["-lv"], &names).await;
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        format!(
            "{summary}{}",
            concat!(
                "    Stream     Block      CompOffset    UncompOffset       TotalSize      UncompSize  Ratio  Check\n",
                "         1         1              12               0              36              13  2.769  Unknown-2\n",
            )
        )
    );
    assert_eq!(stderr, "");

    let (code, stdout, stderr) = run_list(&mut fixture, &["-lvv"], &names).await;
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        format!(
            "{summary}{}",
            concat!(
                "    Stream     Block      CompOffset    UncompOffset       TotalSize      UncompSize  Ratio  Check      CheckVal  Header  Flags        CompSize    MemUsage  Filters\n",
                "         1         1              12               0              36              13  2.769  Unknown-2  15a2a343      12  --                 20       1 MiB  --lzma2=dict=64KiB\n",
                "  Memory needed:     1 MiB\n",
                "  Sizes in headers:  No\n",
                "  Minimum XZ Utils version: 5.0.0\n",
            )
        )
    );
    assert_eq!(stderr, "");

    let (code, stdout, stderr) = run_list(&mut fixture, &["--robot", "-lvv"], &names).await;
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        format!(
            concat!(
                "name\tunsupported-check.xz\n",
                "file\t1\t1\t68\t13\t5.231\tUnknown-2\t0\n",
                "stream\t1\t1\t0\t0\t68\t13\t5.231\tUnknown-2\t0\n",
                "block\t1\t1\t1\t12\t0\t36\t13\t2.769\tUnknown-2\t15a2a343\t12\t--\t20\t{lzma2}\t--lzma2=dict=64KiB\n",
                "summary\t{lzma2}\tno\t50000002\n",
                "totals\t1\t1\t68\t13\t5.231\tUnknown-2\t0\t1\t{lzma2}\tno\t50000002\n",
            ),
            lzma2 = LZMA2_64KIB_MEMUSAGE,
        )
    );
    assert_eq!(stderr, "");
});

// Files named in a list are not counted in advance, and the name of a file that can't be
// opened is shown too.
add_test!(list_verbose_numbers_files_from_list_without_total, async {
    let names = ["good-1-check-crc32.xz"];
    let mut fixture = fixture_with(&names);
    let list = format!(
        "{}\n{}\n",
        fixture.path("good-1-check-crc32.xz"),
        fixture.path("missing.xz")
    );
    std::fs::write(fixture.root_dir_path().join("list"), list).unwrap();
    let files = format!("--files={}", fixture.path("list"));
    let (code, stdout, stderr) = run_list(&mut fixture, &["-lv", &files], &[]).await;

    assert_eq!(code, Some(1));
    assert_eq!(
        stdout,
        concat!(
            "good-1-check-crc32.xz (1)\n",
            "  Streams:           1\n",
            "  Blocks:            1\n",
            "  Compressed size:   68 B\n",
            "  Uncompressed size: 13 B\n",
            "  Ratio:             5.231\n",
            "  Check:             CRC32\n",
            "  Stream Padding:    0 B\n",
            "  Streams:\n",
            "    Stream    Blocks      CompOffset    UncompOffset        CompSize      UncompSize  Ratio  Check      Padding\n",
            "         1         1               0               0              68              13  5.231  CRC32            0\n",
            "  Blocks:\n",
            "    Stream     Block      CompOffset    UncompOffset       TotalSize      UncompSize  Ratio  Check\n",
            "         1         1              12               0              36              13  2.769  CRC32\n",
            "\n",
            "missing.xz (2)\n",
        )
    );
    assert_eq!(stderr, "xz: missing.xz: No such file or directory\n");
});

// Non-printable characters in file names are masked, also with --robot, where they would
// break the format.
#[cfg(unix)]
add_test!(list_masks_non_printable_characters_in_names, async {
    let mut fixture = Fixture::with_vectors(&[]);
    Vector::bundled("good-1-check-crc32.xz").copy_to_as(fixture.root_dir_path(), "a\tb\nc.xz");
    let names = ["a\tb\nc.xz"];

    let (code, stdout, _) = run_list(&mut fixture, &["-l"], &names).await;
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        concat!(
            "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename\n",
            "    1       1         68 B         13 B  5.231  CRC32   a?b?c.xz\n",
        )
    );

    let (code, stdout, _) = run_list(&mut fixture, &["--robot", "-l"], &names).await;
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        concat!(
            "name\ta?b?c.xz\n",
            "file\t1\t1\t68\t13\t5.231\tCRC32\t0\n",
            "totals\t1\t1\t68\t13\t5.231\tCRC32\t0\t1\n",
        )
    );
});

// --list is refused with formats other than .xz before any file is listed.
add_test!(list_refuses_formats_other_than_xz, async {
    let names = ["good-1-check-crc32.xz"];
    let mut fixture = fixture_with(&names);

    let (code, stdout, stderr) = run_list(&mut fixture, &["-l", "--format=lzma"], &names).await;
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        concat!(
            "xz: --list works only on .xz files (--format=xz or --format=auto)\n",
            "xz: Try 'lzmainfo' with .lzma files.\n",
        )
    );

    let (code, stdout, stderr) =
        run_list(&mut fixture, &["--robot", "-l", "--format=raw"], &names).await;
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "xz: --list works only on .xz files (--format=xz or --format=auto)\n"
    );
});

/// A Stream whose Index claims that its only Block, with no Check, decompresses to
/// `LZMA_VLI_MAX` bytes.
const MAX_UNCOMPRESSED_SIZE_XZ: [u8; 48] = [
    0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x00, 0xff, 0x12, 0xd9, 0x41, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
    0x45, 0xd6, 0x1d, 0x49, 0x0d, 0xd3, 0x56, 0x37, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x59, 0x5a,
];

// Totals that fit in 64 bits are shown even beyond `LZMA_VLI_MAX`, which the Index of each
// file can claim as its uncompressed size without the data being read.
add_test!(list_shows_totals_beyond_vli_max, async {
    let names = ["a.xz", "b.xz"];
    let mut fixture = Fixture::with_files(&names, &[&MAX_UNCOMPRESSED_SIZE_XZ[..]; 2]);

    let (code, stdout, stderr) = run_list(&mut fixture, &["--robot", "-l"], &names).await;
    assert_eq!(code, Some(0));
    assert_eq!(stderr, "");
    assert_eq!(
        stdout,
        concat!(
            "name\ta.xz\n",
            "file\t1\t1\t48\t9223372036854775807\t0.000\tNone\t0\n",
            "name\tb.xz\n",
            "file\t1\t1\t48\t9223372036854775807\t0.000\tNone\t0\n",
            "totals\t2\t2\t96\t18446744073709551614\t0.000\tNone\t0\t2\n",
        )
    );

    let (code, stdout, _) = run_list(&mut fixture, &["-l"], &names).await;
    assert_eq!(code, Some(0));
    assert!(
        stdout.ends_with("    2       2         96 B  16777216.0 TiB  0.000  None    2 files\n"),
        "{stdout}"
    );
});

// A total that overflows 64 bits is fatal right after the file that caused it: no more
// files and no totals (upstream behaves so since 5.8.4).
add_test!(list_fails_when_totals_overflow, async {
    let names = ["a.xz", "b.xz", "c.xz", "d.xz"];
    let mut fixture = Fixture::with_files(&names, &[&MAX_UNCOMPRESSED_SIZE_XZ[..]; 4]);
    let diagnostics =
        "xz: Error: The total compressed or uncompressed size of the files is too large\n";

    let (code, stdout, stderr) = run_list(&mut fixture, &["--robot", "-l"], &names).await;
    assert_eq!(code, Some(1));
    assert_eq!(stderr, diagnostics);
    assert_eq!(
        stdout,
        concat!(
            "name\ta.xz\n",
            "file\t1\t1\t48\t9223372036854775807\t0.000\tNone\t0\n",
            "name\tb.xz\n",
            "file\t1\t1\t48\t9223372036854775807\t0.000\tNone\t0\n",
            "name\tc.xz\n",
            "file\t1\t1\t48\t9223372036854775807\t0.000\tNone\t0\n",
        )
    );

    let (code, stdout, stderr) = run_list(&mut fixture, &["-l"], &names).await;
    assert_eq!(code, Some(1));
    assert_eq!(stderr, diagnostics);
    assert_eq!(
        stdout,
        concat!(
            "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename\n",
            "    1       1         48 B  8388608.0 TiB  0.000  None    a.xz\n",
            "    1       1         48 B  8388608.0 TiB  0.000  None    b.xz\n",
            "    1       1         48 B  8388608.0 TiB  0.000  None    c.xz\n",
        )
    );
});

// Listing three times a file whose Index claims a third of the 64-bit range fails instead
// of showing wrapped-around totals.
add_test!(list_fails_when_huge_index_totals_overflow, async {
    let name = "bad-1-index-huge-uncomp.xz";
    let mut fixture = fixture_with(&[name]);

    let (code, stdout, stderr) =
        run_list(&mut fixture, &["--robot", "-l"], &[name, name, name]).await;
    assert_eq!(code, Some(1));
    assert_eq!(
        stderr,
        "xz: Error: The total compressed or uncompressed size of the files is too large\n"
    );
    let file = "name\tbad-1-index-huge-uncomp.xz\n\
                file\t1\t1\t72\t6148914691236517206\t0.000\tNone\t0\n";
    assert_eq!(stdout, file.repeat(3));
});

// The memory limit applies to the Indexes of all Streams together, so a file of many
// Streams can exceed it although each Index fits.
add_test!(list_applies_memlimit_to_indexes_of_all_streams, async {
    let stream = Vector::bundled("good-1-check-crc64.xz");
    let streams = stream.data().repeat(100);
    let mut fixture = Fixture::with_files(&["one.xz", "many.xz"], &[stream.data(), &streams]);

    let (code, stdout, stderr) = run_list(&mut fixture, &["-l", "-M10KiB"], &["one.xz"]).await;
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.ends_with("  CRC64   one.xz\n"), "{stdout}");

    let diagnostics = "xz: many.xz: Memory usage limit reached\n\
        xz: 1 MiB of memory is required. The limit is 10240 B.\n";
    for (options, expected) in [
        (&["-l", "-M10KiB"][..], ""),
        (&["-lvv", "-M10KiB"], "many.xz (1/1)\n"),
        (
            &["--robot", "-l", "-M10KiB"],
            "totals\t0\t0\t0\t0\t---\tNone\t0\t0\n",
        ),
    ] {
        let (code, stdout, stderr) = run_list(&mut fixture, options, &["many.xz"]).await;
        assert_eq!(code, Some(1), "{options:?}");
        assert_eq!(stdout, expected, "{options:?}");
        assert_eq!(stderr, diagnostics, "{options:?}");
    }

    let (code, stdout, stderr) = run_list(&mut fixture, &["-l", "-M1MiB"], &["many.xz"]).await;
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(
        stdout,
        concat!(
            "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename\n",
            "  100     100       7200 B       1300 B  5.538  CRC64   many.xz\n",
        )
    );
});
