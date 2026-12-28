use crate::add_test;
use crate::common::{generate_random_data, Fixture};
use crate::KB;

/// Creates a fixture with the `.lzma` file `a.lzma` of `data` and the `.xz` file `a.xz` of
/// the same data.
async fn fixture_with_lzma_file(data: &[u8]) -> Fixture {
    let mut fixture = Fixture::with_file("a", data);
    let a = fixture.path("a");
    let output = fixture.run_cargo("xz", &["-k", "--format=lzma", &a]).await;
    assert!(output.status.success(), "{}", output.stderr);
    let output = fixture.run_cargo("xz", &["-k", &a]).await;
    assert!(output.status.success(), "{}", output.stderr);
    fixture
}

// Test that, like upstream, lzmadec decompresses `.lzma` files and standard input to
// standard output.
add_test!(decompresses_files_and_stdin_to_stdout, async {
    let data = generate_random_data(64 * KB);
    let mut fixture = fixture_with_lzma_file(&data).await;
    let lzma = fixture.lzma_path("a");
    let compressed = std::fs::read(&lzma).unwrap();

    let output = fixture
        .run_cargo_like_upstream("lzmadec", &[&lzma, "-", &lzma], &compressed)
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert!(output.stdout_raw == data.repeat(3));
    assert_eq!(output.stderr, "");

    // Like upstream, the options of xz that xzdec ignores are ignored.
    let output = fixture
        .run_cargo_like_upstream("lzmadec", &["-dkcQ", "-q"], &compressed)
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert!(output.stdout_raw == data);
});

// Test that, like upstream, lzmadec decompresses only the `.lzma` format, so that `.xz` input
// is not recognized.
add_test!(xz_format_is_not_recognized, async {
    let mut fixture = fixture_with_lzma_file(b"data").await;
    let xz = fixture.compressed_path("a");

    let output = fixture
        .run_cargo_like_upstream("lzmadec", &[&xz], b"")
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw.is_empty());
    assert_eq!(
        output.stderr,
        format!("lzmadec: {xz}: File format not recognized\n")
    );
});

// Test that, like upstream, lzmadec decompresses only one `.lzma` stream and reports any
// data after it as corrupt, after writing the decompressed data.
add_test!(data_after_stream_is_corrupt, async {
    let data = b"Hello\nWorld!\n".repeat(100);
    let mut fixture = fixture_with_lzma_file(&data).await;
    let compressed = std::fs::read(fixture.lzma_path("a")).unwrap();

    for trailing in [b"junk".as_slice(), &[0; 4], &compressed] {
        let input = [compressed.as_slice(), trailing].concat();
        let output = fixture
            .run_cargo_like_upstream("lzmadec", &[], &input)
            .await;
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout_raw == data);
        assert_eq!(output.stderr, "lzmadec: (stdin): File is corrupt\n");
    }
});

// Test that, like upstream, lzmadec leaves recognizing the format to its decoder: it accepts
// every header that the decoder accepts, even those that `xz --format=lzma` rejects, and
// reports unrecognized input as the decoder reads it.
add_test!(header_is_left_to_decoder, async {
    let data = b"Hello\nWorld!\n".repeat(100);
    let mut fixture = fixture_with_lzma_file(&data).await;
    let compressed = std::fs::read(fixture.lzma_path("a")).unwrap();

    // `xz` accepts only dictionary sizes of the form 2^n or 2^n + 2^(n-1).
    let mut odd_dict_size = compressed.clone();
    odd_dict_size[1..5].copy_from_slice(&0x13000_u32.to_le_bytes());
    let output = fixture
        .run_cargo_like_upstream("lzmadec", &[], &odd_dict_size)
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert!(output.stdout_raw == data);
    let output = fixture
        .run_with_stdin_raw(
            crate::common::BinaryType::cargo("xz"),
            &["--format=lzma", "-dc"],
            &odd_dict_size,
        )
        .await;
    assert_eq!(output.stderr, "xz: (stdin): File format not recognized\n");

    let cases = [
        (b"".as_slice(), "Unexpected end of input"),
        (&compressed[..5], "Unexpected end of input"),
        (&compressed[..13], "Unexpected end of input"),
        (b"\xe1", "File format not recognized"),
        (b"abc", "File format not recognized"),
    ];
    for (input, message) in cases {
        let output = fixture.run_cargo_like_upstream("lzmadec", &[], input).await;
        assert_eq!(output.status.code(), Some(1), "{input:?}");
        assert!(output.stdout_raw.is_empty(), "{input:?}");
        assert_eq!(output.stderr, format!("lzmadec: (stdin): {message}\n"));
    }
});

// Test that, like upstream, lzmadec exits as soon as it has reported an error, without
// decompressing the files after the one that failed.
add_test!(stops_at_first_error, async {
    let data = b"Hello\nWorld!\n".repeat(100);
    let mut fixture = fixture_with_lzma_file(&data).await;
    let [lzma, xz, nope] = [
        fixture.lzma_path("a"),
        fixture.compressed_path("a"),
        fixture.path("nope"),
    ];

    let output = fixture
        .run_cargo_like_upstream("lzmadec", &[&lzma, &nope, &lzma], b"")
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw == data);
    assert_eq!(
        output.stderr,
        format!("lzmadec: {nope}: No such file or directory\n")
    );

    let output = fixture
        .run_cargo_like_upstream("lzmadec", &["-qq", &xz, &lzma], b"")
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout_raw.is_empty());
    assert_eq!(output.stderr, "");
});

// Test that the help and the version name lzmadec and the `.lzma` format.
add_test!(help_and_version_name_lzmadec, async {
    let mut fixture = Fixture::with_files(&[], &[]);

    let output = fixture.run_cargo("lzmadec", &["--help"]).await;
    assert!(output.status.success());
    assert!(
        output.stdout.contains("Usage: lzmadec"),
        "{}",
        output.stdout
    );
    assert!(output.stdout.contains(".lzma"), "{}", output.stdout);
    assert!(
        !output.stdout.contains(".xz (and only .xz)"),
        "{}",
        output.stdout
    );

    let output = fixture.run_cargo("lzmadec", &["--version"]).await;
    assert!(output.status.success());
    assert!(output.stdout.starts_with("lzmadec "), "{}", output.stdout);
});
