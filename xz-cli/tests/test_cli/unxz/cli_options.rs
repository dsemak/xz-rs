use crate::add_test;
use crate::common::{generate_random_data, generated_text, BinaryType, Fixture};
use crate::{KB, MB};

// Test unxz with -v (verbose) option
add_test!(verbose_option, async {
    const FILE_NAME: &str = "verbose_test.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress first
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // Decompress with verbose
    let output = fixture.run_cargo("unxz", &["-v", &compressed_path]).await;
    assert!(output.status.success());

    // Verbose output should contain information
    assert!(!output.stderr.is_empty() || !output.stdout.is_empty());
});

// Test unxz with -q (quiet) option
add_test!(quiet_option, async {
    const FILE_NAME: &str = "quiet_test.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress first
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // Decompress with quiet
    let output = fixture.run_cargo("unxz", &["-q", &compressed_path]).await;
    assert!(output.status.success());

    // No output expected
    assert!(output.stderr.is_empty());
});

// Test unxz with --stdout (long form)
add_test!(stdout_long_option, async {
    const FILE_NAME: &str = "stdout_long.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress first
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // Decompress to stdout (long form)
    let output = fixture
        .run_cargo("unxz", &["--stdout", &compressed_path])
        .await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);
});

// `unxz -T4` should still succeed with the default auto-detect format.
add_test!(threaded_auto_decompression_does_not_fail, async {
    const FILE_NAME: &str = "threaded_auto_decode.txt";
    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    let output = fixture
        .run_cargo("unxz", &["-T4", "--stdout", &compressed_path])
        .await;
    assert!(output.status.success());
    assert_eq!(output.stdout_raw, data);
});

// Test unxz with --keep (long form)
add_test!(keep_long_option, async {
    const FILE_NAME: &str = "keep_long.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress first
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // Decompress with --keep
    let output = fixture
        .run_cargo("unxz", &["--keep", &compressed_path])
        .await;
    assert!(output.status.success());

    // Both files should exist
    assert!(fixture.file_exists(FILE_NAME));
    assert!(fixture.file_exists(&format!("{FILE_NAME}.xz")));
});

// Test unxz with --force (long form)
add_test!(force_long_option, async {
    const FILE_NAME: &str = "force_long.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress first
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // Decompress once
    let output = fixture.run_cargo("unxz", &["-k", &compressed_path]).await;
    assert!(output.status.success());

    // Force overwrite
    let output = fixture
        .run_cargo("unxz", &["--force", &compressed_path])
        .await;
    assert!(output.status.success());
});

// Test unxz with files compressed at different levels
add_test!(different_compression_levels, async {
    const FILE_NAME: &str = "level_test.txt";

    let data = generate_random_data(MB);

    for level in [1, 5, 9] {
        let mut fixture = Fixture::with_file(FILE_NAME, &data);

        let file_path = fixture.path(FILE_NAME);
        let compressed_path = fixture.compressed_path(FILE_NAME);

        // Compress with specific level
        let output = fixture
            .run_cargo("xz", &[&format!("-{level}"), &file_path])
            .await;
        assert!(output.status.success(), "Compression level {level} failed");

        // Decompress with unxz (should work for any level)
        let output = fixture.run_cargo("unxz", &[&compressed_path]).await;
        assert!(
            output.status.success(),
            "Decompression of level {level} failed"
        );

        fixture.assert_files(&[FILE_NAME], &[&data]);
    }
});

// Test unxz with --test (long form)
add_test!(test_long_option, async {
    const FILE_NAME: &str = "test_long.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress first
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // Test with long form
    let output = fixture
        .run_cargo("unxz", &["--test", &compressed_path])
        .await;
    assert!(output.status.success());
});

// Test unxz with combined short options
add_test!(combined_short_options, async {
    const FILE_NAME: &str = "combined.txt";

    let data = generate_random_data(KB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress first
    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // Decompress with combined options (-kv = keep + verbose)
    let output = fixture.run_cargo("unxz", &["-kv", &compressed_path]).await;
    assert!(output.status.success());

    // Both files should exist
    assert!(fixture.file_exists(FILE_NAME));
    assert!(fixture.file_exists(&format!("{FILE_NAME}.xz")));
});

// Test --no-sparse option disables sparse output when decompressing to a file.
add_test!(no_sparse_option_affects_output_allocation, async {
    use std::fs;
    use std::path::Path;

    const FILE_NAME: &str = "no_sparse_test.bin";

    // Create a file with a large zero run that is a good candidate for sparseness.
    let mut data = Vec::new();
    data.extend_from_slice(b"ABC");
    data.extend(std::iter::repeat_n(0u8, 2 * MB));
    data.extend_from_slice(b"XYZ");

    let mut fixture = Fixture::with_file(FILE_NAME, &data);
    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    // Compress and keep the original and .xz so we can decompress twice.
    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    // Remove original before decompression.
    fixture.remove_file(FILE_NAME);

    // First decompression: default behavior (sparse enabled).
    let output = fixture
        .run_cargo("unxz", &["-k", "-f", &compressed_path])
        .await;
    assert!(output.status.success());
    fixture.assert_files(&[FILE_NAME], &[&data]);

    let out_path = Path::new(fixture.root_dir_path()).join(FILE_NAME);
    let meta_sparse = fs::metadata(&out_path).unwrap_or_else(|e| {
        panic!("failed to stat decompressed output {out_path:?}: {e}");
    });
    assert_eq!(meta_sparse.len(), data.len() as u64);

    // Remove output and decompress again with --no-sparse.
    fixture.remove_file(FILE_NAME);
    let output = fixture
        .run_cargo("unxz", &["-k", "-f", "--no-sparse", &compressed_path])
        .await;
    assert!(output.status.success());
    fixture.assert_files(&[FILE_NAME], &[&data]);

    let meta_dense = fs::metadata(&out_path).unwrap_or_else(|e| {
        panic!("failed to stat decompressed output {out_path:?}: {e}");
    });
    assert_eq!(meta_dense.len(), data.len() as u64);

    // On filesystems that support sparse files, the default output should allocate
    // fewer (or equal) blocks compared to --no-sparse.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let blocks_sparse = meta_sparse.blocks();
        let blocks_dense = meta_dense.blocks();
        assert!(
            blocks_sparse <= blocks_dense,
            "expected sparse output to allocate <= blocks (sparse={blocks_sparse}, dense={blocks_dense})"
        );
    }
});

// Test that memory usage limits and numbers of threads are parsed like upstream, including
// percentages and `max`, that the last of options given more than once wins, and that
// invalid values are reported like upstream, the first invalid one on the command line.
add_test!(limits_are_parsed_like_upstream, async {
    let data = generated_text();
    let mut fixture = Fixture::with_file("input", b"");
    let compressed = fixture
        .run_with_stdin_raw(BinaryType::cargo("xz"), &["-T1", "-c"], &data)
        .await
        .stdout_raw;

    for args in [
        &["-M", "50%"][..],
        &["-M", "max", "-T", "max"],
        &["--memlimit=1Gi", "-T", "+2"],
        &["-M", "1KiB", "--memlimit=0", "-T", "1", "-T", "2"],
    ] {
        let output = fixture
            .run_cargo_like_upstream("unxz", &[args, &["-c"]].concat(), &compressed)
            .await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
        assert!(output.stdout_raw == data, "{args:?}");
    }

    for (args, expected) in [
        (
            &["-M", "bogus"][..],
            "unxz: bogus: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-M", "bogus", "-M", "1Gi"],
            "unxz: bogus: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-T", "x", "-M", "y"],
            "unxz: x: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-M", "y", "-T", "x"],
            "unxz: y: Value is not a non-negative decimal integer\n",
        ),
        (
            &["-T", "16385"],
            "unxz: Value of the option 'threads' must be in the range [0, 16384]\n",
        ),
    ] {
        let output = fixture
            .run_cargo_like_upstream("unxz", &[args, &["-c"]].concat(), &compressed)
            .await;
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(output.stdout_raw.is_empty(), "{args:?}");
        assert_eq!(output.stderr, expected, "{args:?}");
    }
});
