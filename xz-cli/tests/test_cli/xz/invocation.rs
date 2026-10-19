//! The program that `xz` runs as, selected by the name it is invoked with, and that name in
//! its messages, like upstream, which installs `unxz`, `xzcat`, `lzma`, `unlzma` and
//! `lzcat` as links to `xz`.

use super::options::{getopt, try_help, BSD_GETOPT};
use crate::add_test;
use crate::common::{find_upstream_binary, BinaryType, Fixture, LinkKind, Output};

/// Uncompressed contents of the test files.
const DATA: &[u8] = b"hello, invocation\n";

/// Beginning of an `.xz` Stream.
const XZ_MAGIC: &[u8] = b"\xfd7zXZ\0";

/// Beginning of an `.lzma` file compressed with the default preset: the properties and the
/// dictionary size of 8 MiB.
const LZMA_HEADER: &[u8] = b"\x5d\0\0\x80\0";

/// Returns a fixture with `a.xz` and `a.lzma`, which contain [`DATA`].
async fn fixture() -> Fixture {
    let mut fixture = Fixture::with_file("a", DATA);
    let plain = fixture.path("a");
    for args in [&["-k"][..], &["-k", "--format=lzma"]] {
        let output = fixture.run_cargo("xz", &[args, &[&plain]].concat()).await;
        assert!(output.status.success(), "{args:?}: {}", output.stderr);
    }
    fixture.remove_file("a");
    fixture
}

/// Runs our `xz` through a link of kind `kind` named `link` with `argv0` as `argv[0]`, and
/// upstream `xz` the same way if it is installed in the reference release, which must behave
/// identically. Returns the output of our `xz`.
async fn run_xz_link(
    fixture: &mut Fixture,
    kind: LinkKind,
    link: &str,
    argv0: &str,
    args: &[&str],
    stdin: &[u8],
) -> Output {
    let ours = fixture
        .run_link(&BinaryType::cargo("xz"), kind, link, argv0, args, stdin)
        .await;
    if find_upstream_binary("xz").is_some() {
        let upstream = fixture
            .run_link(&BinaryType::system("xz"), kind, link, argv0, args, stdin)
            .await;
        assert_eq!(
            (ours.status.code(), &ours.stderr),
            (upstream.status.code(), &upstream.stderr),
            "{kind:?} {argv0:?} {args:?} differs from upstream"
        );
        assert!(
            ours.stdout_raw == upstream.stdout_raw,
            "stdout of {kind:?} {argv0:?} {args:?} differs from upstream"
        );
    }
    ours
}

// Test that `xz` invoked through a symbolic or hard link runs as the program whose full name
// is part of the file name of the link, looked for in the order `xzcat`, `unxz`, `lzcat`,
// `unlzma` and `lzma` and case-sensitively like upstream, and as `xz` otherwise.
add_test!(link_name_selects_program, async {
    let mut fixture = fixture().await;
    for (link, args, stdin, expected) in [
        ("unxz", &["-c", "a.xz"][..], &b""[..], DATA),
        ("xzcat", &["a.xz"], b"", DATA),
        ("lzcat", &["a.lzma"], b"", DATA),
        ("unlzma", &["-c", "a.lzma"], b"", DATA),
        ("lzma", &["-c"], DATA, LZMA_HEADER),
        ("xz", &["-c"], DATA, XZ_MAGIC),
        ("my-xzcat-1", &["a.xz"], b"", DATA),
        ("xz.unxz", &["-c", "a.xz"], b"", DATA),
        ("lzcat2", &["a.lzma"], b"", DATA),
        ("unxzcat", &["a.xz"], b"", DATA),
        ("x-lzma-y", &["-c"], DATA, LZMA_HEADER),
        ("x-lzma-y", &["-dc", "a.lzma"], b"", DATA),
        ("XZCAT", &["-c"], DATA, XZ_MAGIC),
        ("xz-rs", &["-c"], DATA, XZ_MAGIC),
    ] {
        for kind in [LinkKind::Symbolic, LinkKind::Hard] {
            let output = run_xz_link(&mut fixture, kind, link, link, args, stdin).await;
            assert_eq!(
                output.status.code(),
                Some(0),
                "{kind:?} {link} {args:?}: {}",
                output.stderr
            );
            assert!(
                output.stdout_raw.starts_with(expected),
                "{kind:?} {link} {args:?}: {:02x?}",
                output.stdout_raw
            );
        }
    }
});

// Test that the program is selected by the file name in `argv[0]`, without the directories,
// rather than by the name of the executable file.
add_test!(argv0_selects_program, async {
    let mut fixture = fixture().await;
    for (link, argv0, args, stdin, expected) in [
        ("xz", "unxz", &["-c", "a.xz"][..], &b""[..], DATA),
        ("xz", "/usr/local/bin/xzcat", &["a.xz"], b"", DATA),
        ("xzcat", "xz", &["-c"], DATA, XZ_MAGIC),
        ("xz", "xzcat/xz", &["-c"], DATA, XZ_MAGIC),
        ("xz", "bin/lzcat/", &["-c"], DATA, XZ_MAGIC),
        ("xz", "", &["-c"], DATA, XZ_MAGIC),
    ] {
        let output = run_xz_link(&mut fixture, LinkKind::Symbolic, link, argv0, args, stdin).await;
        assert_eq!(
            output.status.code(),
            Some(0),
            "{argv0:?}: {}",
            output.stderr
        );
        assert!(
            output.stdout_raw.starts_with(expected),
            "{argv0:?}: {:02x?}",
            output.stdout_raw
        );
    }
});

// Test that the messages are prefixed with `argv[0]` as it is given, path included, like
// upstream, except for those of `getopt_long()`, which the BSD C library prefixes with the
// file name of the program.
add_test!(messages_name_program_like_argv0, async {
    let mut fixture = fixture().await;

    let output = run_xz_link(
        &mut fixture,
        LinkKind::Symbolic,
        "unxz",
        "./unxz",
        &["nonexist"],
        b"",
    )
    .await;
    assert_eq!(
        (output.status.code(), output.stderr.as_str()),
        (Some(1), "./unxz: nonexist: No such file or directory\n")
    );

    let output = run_xz_link(
        &mut fixture,
        LinkKind::Symbolic,
        "xz",
        "",
        &["nonexist"],
        b"",
    )
    .await;
    assert_eq!(output.stderr, ": nonexist: No such file or directory\n");

    let output = run_xz_link(
        &mut fixture,
        LinkKind::Symbolic,
        "unxz",
        "./unxz",
        &["--format=foo"],
        b"",
    )
    .await;
    assert_eq!(output.stderr, "./unxz: foo: Unknown file format type\n");

    // Only the first line is compared, since our help leaves out the bug report address and
    // the home page of upstream.
    let output = fixture
        .run_link(
            &BinaryType::cargo("xz"),
            LinkKind::Symbolic,
            "lzma",
            "/opt/xz/lzma",
            &["--help"],
            b"",
        )
        .await;
    assert!(
        output
            .stdout
            .starts_with("Usage: /opt/xz/lzma [OPTION]... [FILE]...\n"),
        "{}",
        output.stdout
    );

    let output = run_xz_link(
        &mut fixture,
        LinkKind::Symbolic,
        "unxz",
        "./unxz",
        &["-x"],
        b"",
    )
    .await;
    let getopt_program = if BSD_GETOPT { "unxz" } else { "./unxz" };
    assert_eq!(
        (output.status.code(), output.stderr),
        (
            Some(1),
            getopt(
                getopt_program,
                "invalid option -- x",
                "invalid option -- 'x'"
            ) + &try_help("./unxz")
        )
    );

    let output = run_xz_link(
        &mut fixture,
        LinkKind::Symbolic,
        "xzcat",
        "xzcat",
        &["--block-list=1", "a.xz"],
        b"",
    )
    .await;
    assert_eq!(
        output.stderr,
        "xzcat: --block-list is ignored unless compressing to the .xz format\n"
    );
});

// Test that the binaries of the other names of `xz` are `xz` too, which runs as the program
// selected by the name it is invoked with.
add_test!(alias_binaries_run_as_invoked_name, async {
    let mut fixture = fixture().await;
    for (binary, link, args, stdin, expected) in [
        ("xzcat", "xz", &["-c"][..], DATA, XZ_MAGIC),
        ("lzma", "unxz", &["-c", "a.xz"], &b""[..], DATA),
        ("unxz", "lzcat", &["a.lzma"], b"", DATA),
        ("unlzma", "lzma", &["-c"], DATA, LZMA_HEADER),
        ("lzcat", "xzcat", &["a.xz"], b"", DATA),
        ("xz", "unlzma", &["-c", "a.lzma"], b"", DATA),
    ] {
        let output = fixture
            .run_link(
                &BinaryType::cargo(binary),
                LinkKind::Symbolic,
                link,
                link,
                args,
                stdin,
            )
            .await;
        assert_eq!(
            output.status.code(),
            Some(0),
            "{binary} as {link}: {}",
            output.stderr
        );
        assert!(
            output.stdout_raw.starts_with(expected),
            "{binary} as {link}: {:02x?}",
            output.stdout_raw
        );
    }

    let output = fixture
        .run_link(
            &BinaryType::cargo("xzcat"),
            LinkKind::Symbolic,
            "unxz",
            "./unxz",
            &["nonexist"],
            b"",
        )
        .await;
    assert_eq!(
        output.stderr,
        "./unxz: nonexist: No such file or directory\n"
    );
});
