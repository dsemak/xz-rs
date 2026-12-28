use crate::add_test;
use crate::common::{generate_random_data, Fixture, SAMPLE_TEXT};
use crate::MB;

// A `.lzma` file from our xz decompresses with upstream xz.
add_test!(our_lzma_to_system_xz, async {
    const FILE_NAME: &str = "test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let lzma_path = fixture.lzma_path(FILE_NAME);

    let output = fixture
        .run_cargo("xz", &["--format=lzma", "-k", &file_path])
        .await;
    assert!(output.status.success(), "our xz failed: {}", output.stderr);

    fixture.remove_file(FILE_NAME);

    let Some(system_out) = fixture.run_upstream("xz", &["-d", &lzma_path]).await else {
        return;
    };
    assert!(
        system_out.status.success(),
        "system xz -d failed: {}",
        system_out.stderr
    );
});

// `.lzma` files made with various `--lzma1` options decode with the other implementation,
// in both directions.
add_test!(lzma1_interop_matrix, async {
    const FILE_NAME: &str = "test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let option_strings: &[&str] = &[
        "preset=0",
        "preset=6e",
        "dict=4KiB,lc=3,lp=0,pb=2",
        "dict=64KiB,lc=4,lp=0,pb=0",
        "dict=1MiB,lc=3,lp=1,pb=2",
        "mode=fast,mf=hc3,nice=32,depth=128,dict=1MiB,lc=3,lp=1,pb=2",
        "mode=fast,mf=hc4,nice=64,depth=0,dict=2MiB,lc=4,lp=0,pb=2",
        "mode=normal,mf=bt2,nice=128,depth=0,dict=8MiB,lc=3,lp=0,pb=4",
        "mode=normal,mf=bt4,nice=273,depth=256,dict=16MiB,lc=3,lp=0,pb=2",
    ];

    for opts in option_strings {
        let mut fixture = Fixture::with_file(FILE_NAME, data);
        let file_path = fixture.path(FILE_NAME);
        let lzma_path = fixture.lzma_path(FILE_NAME);

        let out = fixture
            .run_cargo(
                "xz",
                &[
                    "--format=lzma",
                    &format!("--lzma1={opts}"),
                    "-k",
                    &file_path,
                ],
            )
            .await;
        assert!(
            out.status.success(),
            "our xz failed for '{opts}': {}",
            out.stderr
        );

        fixture.remove_file(FILE_NAME);

        let Some(system_out) = fixture.run_upstream("xz", &["-d", &lzma_path]).await else {
            continue;
        };
        assert!(
            system_out.status.success(),
            "system xz -d failed for '{opts}': {}",
            system_out.stderr
        );
        fixture.assert_files(&[FILE_NAME], &[data]);

        // And the other way round.
        let mut fixture = Fixture::with_file(FILE_NAME, data);
        let file_path = fixture.path(FILE_NAME);
        let lzma_path = fixture.lzma_path(FILE_NAME);

        let lzma1_arg = format!("--lzma1={opts}");
        let Some(system_out) = fixture
            .run_upstream("xz", &["--format=lzma", &lzma1_arg, "-k", &file_path])
            .await
        else {
            continue;
        };
        assert!(
            system_out.status.success(),
            "system xz failed for '{opts}': {}",
            system_out.stderr
        );

        fixture.remove_file(FILE_NAME);

        let out = fixture.run_cargo("unlzma", &[&lzma_path]).await;
        assert!(
            out.status.success(),
            "unlzma failed for '{opts}': {}",
            out.stderr
        );
        fixture.assert_files(&[FILE_NAME], &[data]);
    }
});

// Our xz decompresses a file compressed by upstream xz.
add_test!(decompress_system_xz, async {
    const FILE_NAME: &str = "system_compressed.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    if let Some(output) = fixture.run_upstream("xz", &["--keep", &file_path]).await {
        assert!(output.status.success());

        fixture.remove_file(FILE_NAME);

        let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
        assert!(output.status.success());

        fixture.assert_files(&[FILE_NAME], &[data]);
    }
});

// Upstream xz decompresses a file compressed by our xz.
add_test!(system_decompress_our_xz, async {
    const FILE_NAME: &str = "our_compressed.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["--keep", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    if let Some(output) = fixture.run_upstream("xz", &["-d", &compressed_path]).await {
        assert!(output.status.success());

        fixture.assert_files(&[FILE_NAME], &[data]);
    }
});

// Files round-trip between our xz and upstream xz in both directions via stdout.
add_test!(bidirectional_compatibility, async {
    const FILE_NAME_1: &str = "system_test.txt";
    const FILE_NAME_2: &str = "our_test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_files(&[FILE_NAME_1, FILE_NAME_2], &[data, data]);

    let file_path_1 = fixture.path(FILE_NAME_1);
    let file_path_2 = fixture.path(FILE_NAME_2);
    let compressed_path_1 = fixture.compressed_path(FILE_NAME_1);
    let compressed_path_2 = fixture.compressed_path(FILE_NAME_2);

    if let Some(output) = fixture.run_upstream("xz", &["--keep", &file_path_1]).await {
        assert!(output.status.success());

        let output = fixture
            .run_cargo("xz", &["-d", "-c", &compressed_path_1])
            .await;
        assert!(output.status.success());
        assert!(output.stdout_raw == data);

        let output = fixture.run_cargo("xz", &["-k", &file_path_2]).await;
        assert!(output.status.success());

        if let Some(output) = fixture
            .run_upstream("xz", &["--decompress", "--stdout", &compressed_path_2])
            .await
        {
            assert!(output.status.success());
            assert!(output.stdout_raw == data);
        }
    }
});

// Upstream xz decompresses our output at several preset levels.
add_test!(system_compatibility_levels, async {
    const FILE_NAME: &str = "level_compat.txt";

    let data = generate_random_data(MB);

    for level in [1, 6, 9] {
        let mut fixture = Fixture::with_file(FILE_NAME, &data);

        let file_path = fixture.path(FILE_NAME);
        let compressed_path = fixture.compressed_path(FILE_NAME);

        let output = fixture
            .run_cargo("xz", &[&format!("-{level}"), "-k", &file_path])
            .await;
        assert!(
            output.status.success(),
            "Our compression at level {level} failed"
        );

        fixture.remove_file(FILE_NAME);

        if let Some(output) = fixture.run_upstream("xz", &["-d", &compressed_path]).await {
            assert!(
                output.status.success(),
                "System decompression of level {level} failed"
            );

            fixture.assert_files(&[FILE_NAME], &[&data]);
        }
    }
});

// Our xz decompresses upstream output for various file names.
add_test!(system_format_compatibility, async {
    const FILES: [&str; 3] = ["test.txt", "test.tar", "test"];

    let data = SAMPLE_TEXT.as_bytes();

    for file_name in FILES {
        let mut fixture = Fixture::with_file(file_name, data);

        let file_path = fixture.path(file_name);
        let compressed_path = fixture.compressed_path(file_name);

        if let Some(output) = fixture.run_upstream("xz", &["--keep", &file_path]).await {
            assert!(output.status.success(), "System xz failed for {file_name}");

            fixture.remove_file(file_name);

            let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
            assert!(
                output.status.success(),
                "Our xz decompression failed for {file_name}"
            );

            fixture.assert_files(&[file_name], &[data]);
        }
    }
});

// Upstream xz decompresses 1 MiB of random data compressed by our xz.
add_test!(large_file_backward_compat, async {
    const FILE_NAME: &str = "large_compat.bin";

    let data = generate_random_data(MB);
    let mut fixture = Fixture::with_file(FILE_NAME, &data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["--keep", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    if let Some(output) = fixture.run_upstream("xz", &["-d", &compressed_path]).await {
        assert!(output.status.success());

        fixture.assert_files(&[FILE_NAME], &[&data]);
    }
});

// Both implementations write compressed data to stdout.
add_test!(stdout_compatibility, async {
    const FILE_NAME: &str = "stdout_compat.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    let our_output = fixture.run_cargo("xz", &["-c", &file_path]).await;
    assert!(our_output.status.success());

    if let Some(system_output) = fixture.run_upstream("xz", &["--stdout", &file_path]).await {
        assert!(system_output.status.success());

        // The compressed bytes may legitimately differ, so they aren't compared.
        assert!(!our_output.stdout.is_empty());
        assert!(!system_output.stdout.is_empty());
    }
});
