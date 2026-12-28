use crate::add_test;
use crate::common::{Fixture, SAMPLE_TEXT};

// Checks that unlzma warns about and skips a `.lzma` file with an unknown suffix.
add_test!(unknown_suffix_is_skipped, async {
    const FILE_NAME: &str = "no_suffix";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);
    let file_path = fixture.path(FILE_NAME);
    let output = fixture.run_cargo("lzma", &[&file_path]).await;
    assert!(output.status.success(), "{}", output.stderr);
    std::fs::rename(fixture.lzma_path(FILE_NAME), &file_path).unwrap();

    // The output name comes from removing the suffix, so a file without one is skipped.
    let out = fixture
        .run_cargo_like_upstream("unlzma", &[&file_path], b"")
        .await;
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        out.stderr,
        format!("unlzma: {file_path}: Filename has an unknown suffix, skipping\n")
    );
});

// Checks that `.xz` input is reported as unrecognized rather than as an existing output
// file: the format is detected before the output file is named.
add_test!(
    unrecognized_input_is_reported_before_existing_output,
    async {
        const FILE_NAME: &str = "data.txt";

        let mut fixture = Fixture::with_file(FILE_NAME, b"compressed\n");
        let file_path = fixture.path(FILE_NAME);
        let xz_path = fixture.compressed_path(FILE_NAME);
        let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
        assert!(output.status.success(), "{}", output.stderr);

        let output = fixture
            .run_cargo_like_upstream("unlzma", &[&xz_path], b"")
            .await;
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            output.stderr,
            format!("unlzma: {xz_path}: File format not recognized\n")
        );
        fixture.assert_files(&[FILE_NAME], &[b"compressed\n"]);
        assert!(fixture.file_exists(&format!("{FILE_NAME}.xz")));
    }
);

// Checks that `unlzma -cf` copies non-`.lzma` input verbatim, `.xz` included.
add_test!(stdout_force_copies_unknown_input, async {
    const FILE_NAME: &str = "data.txt";

    let mut fixture = Fixture::with_file(FILE_NAME, b"compressed\n");
    let file_path = fixture.path(FILE_NAME);
    let xz_path = fixture.compressed_path(FILE_NAME);
    let lzma_path = fixture.lzma_path(FILE_NAME);
    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());
    let output = fixture.run_cargo("lzma", &["-k", &file_path]).await;
    assert!(output.status.success());
    let xz_data = std::fs::read(&xz_path).unwrap();

    let output = fixture
        .run_cargo_like_upstream("unlzma", &["-cf", &xz_path, &lzma_path, &file_path], b"")
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(
        output.stdout_raw,
        [xz_data.as_slice(), b"compressed\ncompressed\n"].concat()
    );

    let output = fixture
        .run_cargo_like_upstream("unlzma", &["-c", &xz_path], b"")
        .await;
    assert!(!output.status.success());
    assert!(output.stdout_raw.is_empty());
    assert_eq!(
        output.stderr,
        format!("unlzma: {xz_path}: File format not recognized\n")
    );
});
