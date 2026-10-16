//! Output of `xz --list`, compared with that of upstream `xz` 5.8.
//!
//! The expected output is that of upstream `xz` in the C locale, where numbers have no
//! thousands separators. If upstream `xz` is installed, the output is also compared with it.

use crate::add_test;
use crate::common::{Fixture, Vector};

/// Creates a fixture with the bundled test vectors `names`.
fn fixture_with(names: &[&str]) -> Fixture {
    let vectors: Vec<Vector> = names.iter().map(|name| Vector::bundled(name)).collect();
    Fixture::with_vectors(&vectors)
}

/// Runs `xz` with `options` followed by the files `names` of `fixture` like upstream in the
/// C locale, and returns its exit code, standard output and diagnostics with the directory
/// of the fixture removed from the file names.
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
        concat!(
            "name\tgood-2-lzma2.xz\n",
            "file\t1\t2\t92\t13\t7.077\tCRC32\t0\n",
            "stream\t1\t2\t0\t0\t92\t13\t7.077\tCRC32\t0\n",
            "block\t1\t1\t1\t12\t0\t28\t6\t4.667\tCRC32\t31963516\t12\t--\t10\t131704\t--lzma2=dict=64KiB\n",
            "block\t1\t2\t2\t40\t6\t28\t7\t4.000\tCRC32\t53cad1dd\t12\t--\t11\t131704\t--lzma2=dict=64KiB\n",
            "summary\t131704\tno\t50000002\n",
            "name\tgood-1-arm64-lzma2-1.xz\n",
            "file\t1\t1\t512\t8576\t0.060\tCRC32\t0\n",
            "stream\t1\t1\t0\t0\t512\t8576\t0.060\tCRC32\t0\n",
            "block\t1\t1\t1\t12\t0\t476\t8576\t0.056\tCRC32\td4e17ca0\t12\t--\t459\t132728\t--arm64 --lzma2=dict=64KiB\n",
            "summary\t132728\tno\t50040002\n",
            "totals\t2\t3\t604\t8589\t0.070\tCRC32\t0\t2\t132728\tno\t50040002\n",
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

// Like upstream, --list is refused with formats other than .xz before any file is listed.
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

// The sizes in the totals wrap around like upstream's unsigned integers, as the Indexes alone
// can claim more than fits in 64 bits.
add_test!(list_totals_wrap_around_like_upstream, async {
    let names = ["a.xz", "b.xz", "c.xz"];
    let mut fixture = Fixture::with_files(&names, &[&MAX_UNCOMPRESSED_SIZE_XZ[..]; 3]);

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
            "name\tc.xz\n",
            "file\t1\t1\t48\t9223372036854775807\t0.000\tNone\t0\n",
            "totals\t3\t3\t144\t9223372036854775805\t0.000\tNone\t0\t3\n",
        )
    );

    let (code, stdout, _) = run_list(&mut fixture, &["-l"], &names).await;
    assert_eq!(code, Some(0));
    assert!(
        stdout.ends_with("    3       3        144 B  8388608.0 TiB  0.000  None    3 files\n"),
        "{stdout}"
    );
});
