use crate::add_test;
use crate::common::Fixture;

/// Returns the usage text of upstream for the program named `name`, without the line
/// `Report bugs to <xz@tukaani.org>.`, which is left out deliberately, but with the blank line
/// before it.
fn usage(name: &str) -> String {
    format!(
        "Usage: {name} [OPTION]... [FILE]...\n\
         Like 'more', but operate on the uncompressed contents of xz compressed FILEs.\n\
         \n"
    )
}

// Test that `--help` exits successfully and prints the usage text of upstream, without the
// line saying where to report bugs.
add_test!(help_option_prints_usage, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"pupupu");

    let out = fixture
        .run_cargo_with_env("xzmore", &["--help"], &[("PAGER", "cat")])
        .await;
    assert!(out.status.success(), "{}", out.stderr);
    assert_eq!(out.stdout, usage("xzmore"));
});

// Test that `--version` exits successfully and, unlike upstream, names this implementation.
add_test!(version_option_succeeds, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"yayayay");

    let out = fixture
        .run_cargo_with_env("xzmore", &["--version"], &[("PAGER", "cat")])
        .await;
    assert!(out.status.success());
    assert_eq!(
        out.stdout,
        format!("xzmore (xz-rs) {}\n", env!("CARGO_PKG_VERSION"))
    );
});

// Test that `lzmore`, which upstream installs as a link to xzmore, is installed and is
// xzmore, which upstream prints the version of under that name too, and that it shows the
// decompressed content of `.lzma` files after a header.
add_test!(lzmore_is_xzmore, async {
    let mut fixture = Fixture::with_file("a", b"line one\nline two\n");

    let lzmore = fixture.run_cargo("lzmore", &["--version"]).await;
    let xzmore = fixture.run_cargo("xzmore", &["--version"]).await;
    assert!(lzmore.status.success(), "{}", lzmore.stderr);
    assert!(lzmore.stdout.starts_with("xzmore "), "{}", lzmore.stdout);
    assert!(lzmore == xzmore);

    let out = fixture.run_cargo("lzma", &["-k", &fixture.path("a")]).await;
    assert!(out.status.success(), "{}", out.stderr);
    let file = fixture.lzma_path("a");
    let out = fixture
        .run_cargo_with_env("lzmore", &[&file], &[("PAGER", "cat")])
        .await;
    assert!(out.status.success(), "{}", out.stderr);
    assert!(out.stdout_raw == format!("------> {file} <------\nline one\nline two\n").as_bytes());
});

// Like upstream, whose links run the script with `$0` set to their name, `lzmore` prints its
// usage and messages with the name it was invoked as.
add_test!(lzmore_prints_its_own_name, async {
    let mut fixture = Fixture::with_files(&[], &[]);

    let out = fixture.run_cargo("lzmore", &["--help"]).await;
    assert!(out.status.success(), "{}", out.stderr);
    assert_eq!(out.stdout, usage("lzmore"));

    let missing = fixture.path("missing");
    let out = fixture
        .run_cargo_with_env("lzmore", &[&missing], &[("PAGER", "cat")])
        .await;
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert!(
        out.stderr.starts_with(&format!("lzmore: {missing}: ")),
        "{}",
        out.stderr
    );
    assert_eq!(out.stdout, "");
});
