use crate::add_test;
#[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
use crate::common::BinaryType;
use crate::common::Fixture;

/// Returns the header of an `.lzma` file with the properties byte `props`, the dictionary
/// size `dict_size` and the uncompressed size `size`, or `u64::MAX` if it is unknown.
fn header(props: u8, dict_size: u32, size: u64) -> Vec<u8> {
    [&[props][..], &dict_size.to_le_bytes(), &size.to_le_bytes()].concat()
}

// Test that, like upstream, lzmainfo shows the information stored in the headers of `.lzma`
// files, surrounded by empty lines and each one after the name of its file.
add_test!(shows_header_of_files_like_upstream, async {
    let mut fixture = Fixture::with_files(
        &["default.lzma", "known.lzma", "zero.lzma", "large.lzma"],
        &[
            &[header(0x5d, 1 << 23, u64::MAX), b"data".to_vec()].concat(),
            &header(0x5d, 0x0001_3000, 526_336),
            &header(0, 0, 0),
            &header(0xd8, u32::MAX, u64::MAX - 1),
        ],
    );
    let files = ["default.lzma", "known.lzma", "zero.lzma", "large.lzma"].map(|f| fixture.path(f));
    let args: Vec<&str> = files.iter().map(String::as_str).collect();

    let output = fixture
        .run_cargo_like_upstream("lzmainfo", &args, b"")
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(output.stderr, "");
    assert_eq!(
        output.stdout,
        format!(
            "\n\
             {}\n\
             Uncompressed size:             Unknown\n\
             Dictionary size:               8 MB (2^23 bytes)\n\
             Literal context bits (lc):     3\n\
             Literal pos bits (lp):         0\n\
             Number of pos bits (pb):       2\n\
             \n\
             {}\n\
             Uncompressed size:             1 MB (526336 bytes)\n\
             Dictionary size:               0 MB (2^16 bytes)\n\
             Literal context bits (lc):     3\n\
             Literal pos bits (lp):         0\n\
             Number of pos bits (pb):       2\n\
             \n\
             {}\n\
             Uncompressed size:             0 MB (0 bytes)\n\
             Dictionary size:               0 MB (2^0 bytes)\n\
             Literal context bits (lc):     0\n\
             Literal pos bits (lp):         0\n\
             Number of pos bits (pb):       0\n\
             \n\
             {}\n\
             Uncompressed size:             17592186044416 MB (18446744073709551614 bytes)\n\
             Dictionary size:               4096 MB (2^31 bytes)\n\
             Literal context bits (lc):     0\n\
             Literal pos bits (lp):         4\n\
             Number of pos bits (pb):       4\n\
             \n",
            files[0], files[1], files[2], files[3]
        )
    );
});

// Test that, like upstream, lzmainfo shows the information of standard input without its name
// and, without file arguments, without empty lines, and reads the next header from where the
// previous one ended when standard input is given more than once.
add_test!(shows_header_of_stdin_like_upstream, async {
    let mut fixture = Fixture::with_file("a.lzma", &header(0x5d, 1 << 20, 12));
    let a = fixture.path("a.lzma");
    let stdin = [header(0x5d, 1 << 23, u64::MAX), header(0, 1 << 24, 0)].concat();

    let output = fixture
        .run_cargo_like_upstream("lzmainfo", &[], &stdin)
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(
        output.stdout,
        "Uncompressed size:             Unknown\n\
         Dictionary size:               8 MB (2^23 bytes)\n\
         Literal context bits (lc):     3\n\
         Literal pos bits (lp):         0\n\
         Number of pos bits (pb):       2\n"
    );

    let output = fixture
        .run_cargo_like_upstream("lzmainfo", &["-", &a, "-"], &stdin)
        .await;
    assert!(output.status.success(), "{}", output.stderr);
    assert_eq!(
        output.stdout,
        format!(
            "\n\
             Uncompressed size:             Unknown\n\
             Dictionary size:               8 MB (2^23 bytes)\n\
             Literal context bits (lc):     3\n\
             Literal pos bits (lp):         0\n\
             Number of pos bits (pb):       2\n\
             {a}\n\
             Uncompressed size:             0 MB (12 bytes)\n\
             Dictionary size:               1 MB (2^20 bytes)\n\
             Literal context bits (lc):     3\n\
             Literal pos bits (lp):         0\n\
             Number of pos bits (pb):       2\n\
             \n\
             Uncompressed size:             0 MB (0 bytes)\n\
             Dictionary size:               16 MB (2^24 bytes)\n\
             Literal context bits (lc):     0\n\
             Literal pos bits (lp):         0\n\
             Number of pos bits (pb):       0\n"
        )
    );
});

// Test that, like upstream, lzmainfo reports the files whose header it can't show and goes
// on with the next ones, exiting with status 1.
add_test!(reports_errors_like_upstream, async {
    let mut fixture = Fixture::with_files(
        &["small.lzma", "props.lzma", "lclp.lzma", "a.lzma"],
        &[
            b"abc",
            &header(0xe1, 1 << 23, u64::MAX),
            &header((2 * 5 + 1) * 9 + 4, 1 << 23, u64::MAX),
            &header(0x5d, 1 << 23, u64::MAX),
        ],
    );
    std::fs::create_dir(fixture.path("dir")).unwrap();
    let [small, props, lclp, a, dir, nope] = [
        "small.lzma",
        "props.lzma",
        "lclp.lzma",
        "a.lzma",
        "dir",
        "nope",
    ]
    .map(|f| fixture.path(f));

    let output = fixture
        .run_cargo_like_upstream("lzmainfo", &[&small, &props, &nope, &lclp, &dir, &a], b"")
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        format!(
            "lzmainfo: {small}: File is too small to be a .lzma file\n\
             lzmainfo: {props}: Not a .lzma file\n\
             lzmainfo: {nope}: No such file or directory\n\
             lzmainfo: {lclp}: Not a .lzma file\n\
             lzmainfo: {dir}: Is a directory\n"
        )
    );
    // An empty line follows each file that has been opened, like the information of `a`.
    assert_eq!(
        output.stdout,
        format!(
            "\n\n\n\n\n{a}\n\
             Uncompressed size:             Unknown\n\
             Dictionary size:               8 MB (2^23 bytes)\n\
             Literal context bits (lc):     3\n\
             Literal pos bits (lp):         0\n\
             Number of pos bits (pb):       2\n\
             \n"
        )
    );

    let output = fixture.run_cargo_like_upstream("lzmainfo", &[], b"").await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, "");
    assert_eq!(
        output.stderr,
        "lzmainfo: (stdin): File is too small to be a .lzma file\n"
    );

    let output = fixture
        .run_cargo_like_upstream("lzmainfo", &[""], b"")
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, "\n");
    assert_eq!(output.stderr, "lzmainfo: : No such file or directory\n");
});

// Test that, like upstream, the non-printable characters of file names are masked both in the
// output and in the error messages.
#[cfg(unix)]
add_test!(masks_file_names_like_upstream, async {
    let mut fixture = Fixture::with_files(
        &["a\nb.lzma", "c\u{1b}d.lzma"],
        &[&header(0x5d, 1 << 23, u64::MAX), b"abc"],
    );
    let [ab, cd] = ["a\nb.lzma", "c\u{1b}d.lzma"].map(|f| fixture.path(f));

    let output = fixture
        .run_cargo_like_upstream("lzmainfo", &[&ab, &cd], b"")
        .await;
    assert_eq!(output.status.code(), Some(1));
    let masked = |name: &str| name.replace(['\n', '\u{1b}'], "?");
    assert!(output.stdout.starts_with(&format!("\n{}\n", masked(&ab))));
    assert_eq!(
        output.stderr,
        format!(
            "lzmainfo: {}: File is too small to be a .lzma file\n",
            masked(&cd)
        )
    );
});

// Test that, like upstream, whose C library writes the output to a regular file in blocks of
// the preferred block size of the file (on glibc, if smaller than `BUFSIZ`), the error
// messages are written between such blocks when both go to the same file.
#[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
#[test]
fn output_is_written_in_blocks_like_upstream() {
    use std::os::unix::fs::MetadataExt;

    let fixture = Fixture::with_file("a.lzma", &header(0x5d, 1 << 23, u64::MAX));
    let a = fixture.path("a.lzma");
    let nope = fixture.path("nope");
    let merged_path = fixture.path("merged");
    let merged = std::fs::File::create(&merged_path).unwrap();
    let block_size = usize::try_from(merged.metadata().unwrap().blksize()).unwrap();
    let block_size = if cfg!(target_env = "gnu") {
        block_size.min(8192)
    } else {
        block_size
    };

    // Enough files for the output before the error to fill more than one block.
    let files = 3 * block_size / a.len().max(100);
    let mut args = vec![a.as_str(); files];
    args.push(&nope);
    let status = BinaryType::cargo("lzmainfo")
        .command()
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(merged.try_clone().unwrap())
        .stderr(merged)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1));

    let info = format!(
        "{a}\n\
         Uncompressed size:             Unknown\n\
         Dictionary size:               8 MB (2^23 bytes)\n\
         Literal context bits (lc):     3\n\
         Literal pos bits (lp):         0\n\
         Number of pos bits (pb):       2\n\
         \n"
    );
    let stdout = format!("\n{}", info.repeat(files));
    let written = stdout.len() / block_size * block_size;
    assert!(written > 0);
    assert_eq!(
        std::fs::read_to_string(&merged_path).unwrap(),
        format!(
            "{}lzmainfo: {nope}: No such file or directory\n{}",
            &stdout[..written],
            &stdout[written..]
        )
    );
}
