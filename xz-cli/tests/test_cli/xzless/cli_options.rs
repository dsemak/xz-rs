use super::{run_lzless, run_xzless};
use crate::add_test;
use crate::common::Fixture;

/// Returns the usage of the program named `name`.
///
/// Unlike upstream's, it doesn't end with where to report bugs, but keeps the blank line
/// before that.
fn usage(name: &str) -> String {
    format!(
        "Usage: {name} [OPTION]... [FILE]...\n\
         Like 'less', but operate on the uncompressed contents of xz compressed FILEs.\n\
         \n\
         Options are the same as for 'less'.\n\
         \n"
    )
}

// `--help` prints the usage.
add_test!(help_option_prints_usage, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"pupupu");

    let out = fixture.run_cargo("xzless", &["--help"]).await;
    assert!(out.status.success(), "{}", out.stderr);
    assert_eq!(out.stdout, usage("xzless"));
});

// `--version` names this implementation instead of XZ Utils.
add_test!(version_option_succeeds, async {
    let mut fixture = Fixture::with_file("dummy.txt", b"yayayay");

    let out = fixture.run_cargo("xzless", &["--version"]).await;
    assert!(out.status.success());
    assert_eq!(
        out.stdout,
        format!("xzless (xz-rs) {}\n", env!("CARGO_PKG_VERSION"))
    );
});

// Arguments reach `less` unchanged: options may take their value from the next argument,
// `+cmd` is not taken for a file, and a missing option value is reported by `less`.
add_test!(arguments_are_given_to_less_as_they_are, async {
    let mut fixture = Fixture::with_file("a.txt", b"hello\n");
    let out = fixture
        .run_cargo("xz", &["-k", &fixture.path("a.txt")])
        .await;
    assert!(out.status.success(), "{}", out.stderr);
    let (a_txt, a_xz) = (fixture.path("a.txt"), fixture.compressed_path("a.txt"));

    let args = [
        "-p", "hello", "--tabs", "4", "+2", "++/hello", "--", &a_xz, &a_txt,
    ];
    let Some(out) = run_xzless(&mut fixture, &args, b"").await else {
        return;
    };
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert_eq!(out.stdout, "hello\nhello\n");

    let Some(out) = run_xzless(&mut fixture, &["-p"], b"").await else {
        return;
    };
    assert!(out.stderr.contains("-p"), "{}", out.stderr);
    assert_eq!(out.stdout, "");
});

#[cfg(unix)]
mod fake_less {
    use std::path::Path;

    use crate::common::{write_fake_less, xz_dir, BinaryType};

    /// What a fake `less` that reports `version` for `less -V` was run with.
    struct LessRun {
        /// Whether `less` was run in place of `xzless`, with the same process ID
        same_process: bool,
        /// `LESSOPEN`
        lessopen: String,
        /// `LESSMETACHARS`
        lessmetachars: String,
        /// The arguments
        args: Vec<String>,
    }

    /// Runs our `xzless` with `args` and the environment variables `env_vars`, with `PATH`
    /// set to `path_dirs` followed by a directory with a fake `less` that reports `version`
    /// for `less -V`.
    fn run_with_fake_less(
        version: &str,
        path_dirs: &[&Path],
        args: &[&str],
        env_vars: &[(&str, &str)],
    ) -> LessRun {
        let xzless = BinaryType::cargo("xzless").get_path();
        run_with_fake_less_as(Path::new(&xzless), version, path_dirs, args, env_vars)
    }

    /// Like [`run_with_fake_less`], but runs the `xzless` at `xzless`.
    ///
    /// `PATH` holds only the given directories, so that the `xz` in the `PATH` of the tests
    /// is not found. The fake `less` needs only shell builtins.
    fn run_with_fake_less_as(
        xzless: &Path,
        version: &str,
        path_dirs: &[&Path],
        args: &[&str],
        env_vars: &[(&str, &str)],
    ) -> LessRun {
        let dir = tempfile::tempdir().unwrap();
        write_fake_less(
            dir.path(),
            &format!(
                "if [ \"$1\" = -V ]; then echo 'less {version} (fake)'; exit; fi\n\
                 printf '%s\\000' \"$$\" \"$LESSOPEN\" \"${{LESSMETACHARS-unset}}\" \"$@\"\n"
            ),
        );
        let path = std::env::join_paths(path_dirs.iter().copied().chain([dir.path()])).unwrap();

        let mut command = std::process::Command::new(xzless);
        command
            .args(args)
            .envs(env_vars.iter().copied())
            .env("PATH", path);
        command.stdout(std::process::Stdio::piped());
        let child = command.spawn().unwrap();
        let pid = child.id();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{:?}", output.status);

        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut lines = stdout.split('\0').map(str::to_owned);
        let same_process = lines.next().unwrap() == pid.to_string();
        let lessopen = lines.next().unwrap();
        let lessmetachars = lines.next().unwrap();
        let mut args: Vec<String> = lines.collect();
        assert_eq!(args.pop().as_deref(), Some(""));
        LessRun {
            same_process,
            lessopen,
            lessmetachars,
            args,
        }
    }

    /// The `LESSMETACHARS` that `xzless` sets when it is unset.
    const LESS_METACHARS: &str = " \t\n';*?\"()<>[|&^`#\\$%=~";

    // `less` replaces the `xzless` process with the arguments unchanged, with `xz` as the
    // input preprocessor (run by name when it is ours) and `--show-preproc-errors` for
    // less 632 and later.
    #[test]
    fn less_is_executed_with_xz_as_input_preprocessor() {
        let args = ["-p", "x", "+2", "--", "a.xz", "-", "b"];
        let env_vars = [("PAGER", "cat -n"), ("LESSOPEN", "|echo PRE %s")];
        let run = run_with_fake_less("668", &[&xz_dir()], &args, &env_vars);

        assert!(run.same_process);
        assert_eq!(run.lessopen, "||-xz --format=auto -cdfqQ -- %s");
        assert_eq!(run.lessmetachars, LESS_METACHARS);
        let mut expected = vec!["--show-preproc-errors"];
        expected.extend(args);
        assert_eq!(run.args, expected);
    }

    // The input preprocessor and the options depend on the version of `less`, and
    // `LESSMETACHARS` is kept if it is set, even to nothing.
    #[test]
    fn input_preprocessor_depends_on_less_version() {
        for (version, lessopen) in [
            ("632.1", "||-"),
            ("631", "||-"),
            ("451", "||-"),
            ("450", "|-"),
            ("429", "|-"),
            ("428", "|"),
            ("unknown", "|"),
        ] {
            let run =
                run_with_fake_less(version, &[&xz_dir()], &["a.xz"], &[("LESSMETACHARS", "")]);
            assert_eq!(
                run.lessopen,
                format!("{lessopen}xz --format=auto -cdfqQ -- %s"),
                "{version}"
            );
            assert_eq!(run.lessmetachars, "", "{version}");
            let preproc_errors = version.starts_with("632");
            assert_eq!(
                run.args.first().map(String::as_str) == Some("--show-preproc-errors"),
                preproc_errors,
                "{version}"
            );
        }
    }

    // If our `xz` is not the `xz` in `PATH`, the input preprocessor runs it by its path,
    // quoted for the shell.
    #[test]
    fn xz_not_in_path_is_run_by_its_path() {
        let run = run_with_fake_less("668", &[], &["a.xz"], &[]);

        let xz = xz_dir().join("xz");
        let xz = xz.to_str().unwrap();
        assert!(!xz.contains(['\'', '%']), "{xz}");
        assert_eq!(
            run.lessopen,
            format!("||-'{xz}' --format=auto -cdfqQ -- %s")
        );
    }

    // `less` reads `LESSOPEN` as a format in which `%s` is the file name, so `%` is doubled
    // in the path of `xz`, as well as `'` quoted for the shell.
    #[test]
    fn xz_path_is_escaped_for_lessopen() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("a%s'b%d");
        std::fs::create_dir(&bin).unwrap();
        for name in ["xz", "xzless"] {
            std::fs::copy(BinaryType::cargo(name).get_path(), bin.join(name)).unwrap();
        }

        let run = run_with_fake_less_as(&bin.join("xzless"), "668", &[], &["a.xz"], &[]);

        let dir = dir.path().to_str().unwrap();
        assert!(!dir.contains(['\'', '%']), "{dir}");
        assert_eq!(
            run.lessopen,
            format!("||-'{dir}/a%%s'\\''b%%d/xz' --format=auto -cdfqQ -- %s")
        );
    }

    // A `less` that cannot be found is reported under the invoked name, for both `less -V`
    // and `exec` as a shell would, and the exit status is 127.
    #[test]
    fn missing_less_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        for program in ["xzless", "lzless"] {
            let output = BinaryType::cargo(program)
                .command()
                .arg("a.xz")
                .env("PATH", dir.path())
                .output()
                .unwrap();

            assert_eq!(output.status.code(), Some(127), "{program}");
            assert_eq!(
                String::from_utf8_lossy(&output.stderr),
                format!("{program}: less: command not found\n{program}: exec: less: not found\n")
            );
        }
    }
}

// `lzless` is installed, prints the version of `xzless` and shows decompressed `.lzma` files.
add_test!(lzless_is_xzless, async {
    let mut fixture = Fixture::with_file("a", b"line one\nline two\n");

    let lzless = fixture.run_cargo("lzless", &["--version"]).await;
    let xzless = fixture.run_cargo("xzless", &["--version"]).await;
    assert!(lzless.status.success(), "{}", lzless.stderr);
    assert!(lzless.stdout.starts_with("xzless "), "{}", lzless.stdout);
    assert!(lzless == xzless);

    let out = fixture.run_cargo("lzma", &["-k", &fixture.path("a")]).await;
    assert!(out.status.success(), "{}", out.stderr);
    let file = fixture.lzma_path("a");
    let Some(out) = run_lzless(&mut fixture, &[&file]).await else {
        return;
    };
    assert_eq!(out.status.code(), Some(0), "{}", out.stderr);
    assert!(out.stdout_raw == b"line one\nline two\n");
});

// `lzless` prints its usage under the name it was invoked as.
add_test!(lzless_prints_its_own_name, async {
    let mut fixture = Fixture::with_files(&[], &[]);

    let out = fixture.run_cargo("lzless", &["--help"]).await;
    assert!(out.status.success(), "{}", out.stderr);
    assert_eq!(out.stdout, usage("lzless"));
});
