use crate::add_test;
use crate::common::{Fixture, BINARY_DATA, REPETITIVE_DATA, SAMPLE_TEXT};

// A file compressed with -k decompresses back to the original.
add_test!(compress_decompress, async {
    const FILE_NAME: &str = "input.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());
    assert!(fixture.file_exists(&format!("{FILE_NAME}.xz")));

    fixture.remove_file(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[data]);
});

// -k keeps the input file next to the compressed one.
add_test!(compress_keep_original, async {
    const FILE_NAME: &str = "keep_test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    assert!(fixture.file_exists(FILE_NAME));
    assert!(fixture.file_exists(&format!("{FILE_NAME}.xz")));
});

// -f overwrites an existing compressed file.
add_test!(compress_force_overwrite, async {
    const FILE_NAME: &str = "force_test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    // Recreate the input in the same directory so that its `.xz` file already exists.
    std::fs::write(&file_path, data).unwrap();

    let output = fixture.run_cargo("xz", &["-f", &file_path]).await;
    assert!(output.status.success());
});

// -c writes compressed data to stdout and keeps the input.
add_test!(compress_to_stdout, async {
    const FILE_NAME: &str = "stdout_test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-c", &file_path]).await;
    assert!(output.status.success());

    assert!(fixture.file_exists(FILE_NAME));

    assert!(!output.stdout.is_empty());
});

// -dc writes decompressed data to stdout and keeps the compressed file.
add_test!(decompress_to_stdout, async {
    const FILE_NAME: &str = "stdout_decompress_test.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    let output = fixture
        .run_cargo("xz", &["-d", "-c", &compressed_path])
        .await;
    assert!(output.status.success());
    assert!(output.stdout_raw == data);

    assert!(fixture.file_exists(&format!("{FILE_NAME}.xz")));
});

// Repetitive data survives a compression round trip.
add_test!(compress_repetitive_data, async {
    const FILE_NAME: &str = "repetitive.txt";

    let data = REPETITIVE_DATA.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[data]);
});

// Binary data survives a compression round trip.
add_test!(compress_binary_data, async {
    const FILE_NAME: &str = "binary.bin";

    let mut fixture = Fixture::with_file(FILE_NAME, BINARY_DATA);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-k", &file_path]).await;
    assert!(output.status.success());

    fixture.remove_file(FILE_NAME);

    let output = fixture.run_cargo("xz", &["-d", &compressed_path]).await;
    assert!(output.status.success());

    fixture.assert_files(&[FILE_NAME], &[BINARY_DATA]);
});

// -t accepts a freshly compressed file and keeps it.
add_test!(test_integrity, async {
    const FILE_NAME: &str = "test_integrity.txt";

    let data = SAMPLE_TEXT.as_bytes();
    let mut fixture = Fixture::with_file(FILE_NAME, data);

    let file_path = fixture.path(FILE_NAME);
    let compressed_path = fixture.compressed_path(FILE_NAME);

    let output = fixture.run_cargo("xz", &[&file_path]).await;
    assert!(output.status.success());

    let output = fixture.run_cargo("xz", &["-t", &compressed_path]).await;
    assert!(output.status.success());

    assert!(fixture.file_exists(&format!("{FILE_NAME}.xz")));
});
