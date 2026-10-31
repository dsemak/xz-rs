//! Numbers in the output and the messages of `xz`, which like upstream `xz` 5.8 are
//! formatted in the conventions of the locale (`LC_NUMERIC`): with the thousands separator
//! and the decimal point of the locale, except with `--robot`.
//!
//! The locale is set explicitly, and the tests of a locale that doesn't exist are skipped.
//! If upstream `xz` is installed, the output is also compared with it.

use crate::add_test;
use crate::common::Fixture;

/// Creates a fixture with the files `a.xz`, compressed from 1200000 bytes of random data
/// followed by as many zero bytes, and `s.xz` and `t.xz`, compressed from 2200 bytes of text
/// each.
async fn fixture() -> Fixture {
    let mut n = 1_u64;
    let mut a: Vec<u8> = (0..1_200_000)
        .map(|_| {
            n = n
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            n.to_be_bytes()[0]
        })
        .collect();
    a.resize(2_400_000, 0);
    let text = b"0123456789\n".repeat(200);
    let mut fixture = Fixture::with_files(&["a", "s", "t"], &[&a, &text, &text]);

    let paths = ["a", "s", "t"].map(|name| fixture.path(name));
    let mut args = vec!["-T1", "-0"];
    args.extend(paths.iter().map(String::as_str));
    let output = fixture.run_cargo("xz", &args).await;
    assert!(output.status.success(), "{}", output.stderr);
    fixture
}

/// Returns whether the locale `name` exists, which `newlocale()` tells in the C libraries of
/// macOS, the BSDs and glibc, but not in musl, which accepts any name.
fn locale_exists(name: &std::ffi::CStr) -> bool {
    // SAFETY: the name is a valid C string, and the locale is freed only if it exists.
    let locale =
        unsafe { libc::newlocale(libc::LC_NUMERIC_MASK, name.as_ptr(), std::ptr::null_mut()) };
    if locale.is_null() {
        return false;
    }
    // SAFETY: the locale exists and isn't used after it is freed.
    unsafe { libc::freelocale(locale) };
    true
}

/// Runs `xz` with `args`, in which `@` stands for the directory of `fixture`, like upstream
/// with the environment variables `env_vars`, and returns its exit code, standard output and
/// diagnostics with the directory of the fixture removed.
///
/// Unless `like_upstream` is `false`, the results are also compared with upstream, if it is
/// installed.
async fn run_xz_with_env(
    fixture: &mut Fixture,
    env_vars: &[(&str, &str)],
    args: &[&str],
    like_upstream: bool,
) -> (Option<i32>, String, String) {
    let dir = format!("{}/", fixture.root_dir_path().display());
    let args: Vec<String> = args.iter().map(|arg| arg.replace('@', &dir)).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = if like_upstream {
        fixture
            .run_cargo_like_upstream_with_env("xz", &args, b"", env_vars)
            .await
    } else {
        fixture.run_cargo_with_env("xz", &args, env_vars).await
    };
    (
        output.status.code(),
        output.stdout.replace(&dir, ""),
        output.stderr.replace(&dir, ""),
    )
}

/// Runs `xz` with `args` like [`run_xz_with_env`] in the locale `locale`, and compares the
/// results with upstream.
async fn run_xz(
    fixture: &mut Fixture,
    locale: &str,
    args: &[&str],
) -> (Option<i32>, String, String) {
    run_xz_with_env(fixture, &[("LC_ALL", locale)], args, true).await
}

// Like upstream, the sizes and counts are grouped with the thousands separator of the
// locale, and the decimal numbers have its decimal point, in the listing, in the final
// statistics of --verbose and in the messages about the memory usage limit.
add_test!(numbers_are_formatted_in_the_locale, async {
    let mut fixture = fixture().await;
    let cases = [
        (
            c"C",
            concat!(
                "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename\n",
                "    1       1   1173.1 KiB   2343.8 KiB  0.501  CRC64   a.xz\n",
                "    1       1         96 B       2200 B  0.044  CRC64   s.xz\n",
                "-------------------------------------------------------------------------------\n",
                "    2       2   1173.2 KiB   2345.9 KiB  0.500  CRC64   2 files\n",
            ),
            "  Uncompressed size: 2343.8 KiB (2400000 B)\n",
            "s.xz: 96 B / 2200 B = 0.044\n",
            "1 MiB of memory is required. The limit is 5000 B.\n",
        ),
        (
            c"en_US.UTF-8",
            concat!(
                "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename\n",
                "    1       1  1,173.1 KiB  2,343.8 KiB  0.501  CRC64   a.xz\n",
                "    1       1         96 B      2,200 B  0.044  CRC64   s.xz\n",
                "-------------------------------------------------------------------------------\n",
                "    2       2  1,173.2 KiB  2,345.9 KiB  0.500  CRC64   2 files\n",
            ),
            "  Uncompressed size: 2,343.8 KiB (2,400,000 B)\n",
            "s.xz: 96 B / 2,200 B = 0.044\n",
            "1 MiB of memory is required. The limit is 5,000 B.\n",
        ),
        (
            c"de_DE.UTF-8",
            concat!(
                "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename\n",
                "    1       1  1.173,1 KiB  2.343,8 KiB  0,501  CRC64   a.xz\n",
                "    1       1         96 B      2.200 B  0,044  CRC64   s.xz\n",
                "-------------------------------------------------------------------------------\n",
                "    2       2  1.173,2 KiB  2.345,9 KiB  0,500  CRC64   2 files\n",
            ),
            "  Uncompressed size: 2.343,8 KiB (2.400.000 B)\n",
            "s.xz: 96 B / 2.200 B = 0,044\n",
            "1 MiB of memory is required. The limit is 5.000 B.\n",
        ),
    ];
    for (locale, list, verbose_list, statistics, memlimit) in cases {
        if !locale_exists(locale) {
            continue;
        }
        let locale = locale.to_str().unwrap();

        let (code, stdout, stderr) = run_xz(&mut fixture, locale, &["-l", "@a.xz", "@s.xz"]).await;
        assert_eq!(
            (code, stdout.as_str(), stderr.as_str()),
            (Some(0), list, ""),
            "{locale}"
        );

        let (code, stdout, _) = run_xz(&mut fixture, locale, &["-lv", "@a.xz"]).await;
        assert_eq!(code, Some(0), "{locale}");
        assert!(stdout.contains(verbose_list), "{locale}: {stdout}");

        // The final statistics are followed by the elapsed time if it is at least a second,
        // so they are neither compared with upstream nor with the time.
        let (code, _, stderr) = run_xz_with_env(
            &mut fixture,
            &[("LC_ALL", locale)],
            &["-tv", "-T1", "@s.xz"],
            false,
        )
        .await;
        let stderr = stderr
            .split_once(", ")
            .map_or(stderr.as_str(), |(stats, _)| stats);
        assert_eq!(
            (code, stderr.trim_end()),
            (Some(0), statistics.trim_end()),
            "{locale}"
        );

        let (code, _, stderr) =
            run_xz(&mut fixture, locale, &["-dc", "-T1", "-M5000", "@a.xz"]).await;
        assert_eq!(code, Some(1), "{locale}");
        assert!(stderr.ends_with(memlimit), "{locale}: {stderr}");
    }
});

// Like upstream, the numbers of the totals of the listing are padded to a width in bytes
// instead of characters, which differs if the thousands separator isn't ASCII, such as the
// no-break space of the French and the Russian locales.
add_test!(totals_are_padded_to_bytes, async {
    let mut fixture = fixture().await;
    let Some(locale) = [c"fr_FR.UTF-8", c"ru_RU.UTF-8"]
        .into_iter()
        .find(|&locale| locale_exists(locale))
    else {
        return;
    };
    let locale = locale.to_str().unwrap();

    let (code, stdout, stderr) = run_xz(&mut fixture, locale, &["-l", "@s.xz", "@t.xz"]).await;
    assert_eq!((code, stderr.as_str()), (Some(0), ""), "{locale}");
    let lines: Vec<&str> = stdout.lines().collect();
    let sep = lines[1]
        .split_once('2')
        .and_then(|(_, rest)| rest.strip_suffix("200 B  0,044  CRC64   s.xz"))
        .unwrap_or_else(|| panic!("{locale}: {stdout}"));
    assert!(
        sep.chars().count() == 1 && !sep.is_ascii(),
        "{locale}: {stdout}"
    );
    let total = format!("4{sep}400 B");
    let width = 11 - (total.len() - total.chars().count());
    assert_eq!(
        lines,
        [
            "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename",
            &format!("    1       1         96 B      2{sep}200 B  0,044  CRC64   s.xz"),
            &format!("    1       1         96 B      2{sep}200 B  0,044  CRC64   t.xz"),
            "-------------------------------------------------------------------------------",
            &format!("    2       2        192 B  {total:>width$}  0,044  CRC64   2 files"),
        ],
        "{locale}"
    );
});

// Like upstream, numbers are formatted as in the C locale with --robot.
add_test!(robot_numbers_are_formatted_in_c_locale, async {
    let mut fixture = fixture().await;
    for locale in [c"en_US.UTF-8", c"de_DE.UTF-8"] {
        if !locale_exists(locale) {
            continue;
        }
        let locale = locale.to_str().unwrap();

        let (code, stdout, stderr) =
            run_xz(&mut fixture, locale, &["--robot", "-l", "@a.xz"]).await;
        assert_eq!(
            (code, stdout.as_str(), stderr.as_str()),
            (
                Some(0),
                concat!(
                    "name\ta.xz\n",
                    "file\t1\t1\t1201212\t2400000\t0.501\tCRC64\t0\n",
                    "totals\t1\t1\t1201212\t2400000\t0.501\tCRC64\t0\t1\n",
                ),
                ""
            ),
            "{locale}"
        );

        let (code, _, stderr) =
            run_xz(&mut fixture, locale, &["--robot", "-l", "-M1200", "@a.xz"]).await;
        assert_eq!(code, Some(1), "{locale}");
        assert!(
            stderr.ends_with("1 MiB of memory is required. The limit is 1200 B.\n"),
            "{locale}: {stderr}"
        );
    }
});

// Like upstream, whose setlocale(LC_ALL, "") fails as a whole, numbers are formatted as in the
// C locale if the locale of another category in the environment doesn't exist, as it may on
// a server reached with SSH from macOS, which passes LC_CTYPE=UTF-8. Of the locales, en_US is
// the one most likely to exist, such as on CI runners.
add_test!(invalid_locale_category_keeps_c_locale, async {
    let mut fixture = fixture().await;
    for (locale, localized) in [
        (c"de_DE.UTF-8", "2.200 B  0,044"),
        (c"en_US.UTF-8", "2,200 B  0.044"),
    ] {
        if !locale_exists(locale) {
            continue;
        }
        let locale = locale.to_str().unwrap();

        let cases: [&[(&str, &str)]; 4] = [
            &[("LANG", locale), ("LC_CTYPE", "xx_XX.bogus")],
            &[("LANG", locale), ("LC_TIME", "xx_XX")],
            &[("LANG", locale), ("LC_MESSAGES", "xx_XX.UTF-8")],
            &[("LANG", "xx_XX"), ("LC_NUMERIC", locale)],
        ];
        for env_vars in cases {
            let (code, stdout, stderr) =
                run_xz_with_env(&mut fixture, env_vars, &["-l", "@s.xz"], true).await;
            assert_eq!(
                (code, stdout.as_str(), stderr.as_str()),
                (
                    Some(0),
                    concat!(
                        "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename\n",
                        "    1       1         96 B       2200 B  0.044  CRC64   s.xz\n",
                    ),
                    ""
                ),
                "{env_vars:?}"
            );
        }

        // With every category valid, the locale is used.
        let (code, stdout, _) = run_xz_with_env(
            &mut fixture,
            &[("LANG", locale), ("LC_CTYPE", "C")],
            &["-l", "@s.xz"],
            true,
        )
        .await;
        assert_eq!(code, Some(0), "{locale}");
        assert!(stdout.contains(localized), "{locale}: {stdout}");
    }
});
