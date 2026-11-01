//! Name of a program in its messages, like upstream's `tuklib_progname`.

use std::ffi::{OsStr, OsString};

/// Returns the name of this program, which prefixes its messages, like upstream
/// `tuklib_progname_init()` sets it from `argv[0]`, or `default` if the arguments of the
/// process lack the program name.
///
/// Like upstream, the name is `argv[0]` as it is given, path included, except on Windows,
/// where `argv[0]` always has the full path and the `.exe` suffix: there the name is the
/// file name without its suffix, in lowercase. Bytes that aren't valid UTF-8 are replaced,
/// while upstream prints them as they are.
pub fn progname(default: &str) -> String {
    std::env::args_os()
        .next()
        .map_or_else(|| default.to_owned(), |argv0| from_argv0(&argv0))
}

/// Returns the name of a wrapper invoked as `argv0`, like `${0##*/}` in the upstream scripts:
/// what follows the last `/` (or `\` on Windows) of `argv[0]`, which is empty if it ends in
/// one, or `default` if `argv[0]` is missing or empty, since upstream's `$0` is always the
/// path of the script.
pub fn script_name(argv0: &OsStr, default: &str) -> OsString {
    if argv0.is_empty() {
        return OsString::from(default);
    }
    last_component(argv0)
}

/// Returns the path of a wrapper invoked as `argv0`, which like `$0` in the upstream scripts
/// prefixes its messages and those of the shell commands that it runs: `argv[0]` as it is
/// given, or `default` if it is missing or empty, since upstream's `$0` is always the path of
/// the script.
///
/// When a script is run by a name that is searched for in `PATH`, its `$0` is the path that
/// was found there, which `argv[0]` doesn't tell: `PATH` isn't searched again since the
/// caller may have found this program elsewhere or given it another `argv[0]`, so a wrapper
/// run as `xzgrep` reports itself as `xzgrep` rather than e.g. `/usr/bin/xzgrep`.
pub fn script_path(argv0: &OsStr, default: &str) -> OsString {
    if argv0.is_empty() {
        OsString::from(default)
    } else {
        argv0.to_os_string()
    }
}

/// Returns what follows the last path separator of `path`, or all of it if it has none.
#[cfg(unix)]
fn last_component(path: &OsStr) -> OsString {
    use std::os::unix::ffi::OsStrExt;

    let bytes = path.as_bytes();
    let start = bytes
        .iter()
        .rposition(|&byte| byte == b'/')
        .map_or(0, |separator| separator + 1);
    OsStr::from_bytes(&bytes[start..]).to_os_string()
}

/// Returns what follows the last path separator of `path`, or all of it if it has none.
#[cfg(not(unix))]
fn last_component(path: &OsStr) -> OsString {
    let path = path.to_string_lossy();
    let start = path.rfind(['/', '\\']).map_or(0, |separator| separator + 1);
    OsString::from(&path[start..])
}

/// Returns the name of the program invoked as `argv0` (see [`progname`]).
fn from_argv0(argv0: &OsStr) -> String {
    let name = argv0.to_string_lossy();
    if cfg!(windows) {
        dos_progname(&name)
    } else {
        name.into_owned()
    }
}

/// Returns the name of the program invoked as `argv0` on a DOS-like system like Windows:
/// the file name without the leading path and the suffix after its last dot, with the ASCII
/// letters in lowercase.
fn dos_progname(argv0: &str) -> String {
    let file_name = argv0
        .rfind(['/', '\\'])
        .map_or(argv0, |separator| &argv0[separator + 1..]);
    let stem = file_name
        .rfind('.')
        .map_or(file_name, |dot| &file_name[..dot]);
    stem.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that the name is `argv[0]` as it is given, except on Windows.
    #[test]
    fn name_is_argv0() {
        for argv0 in ["xz", "./unxz", "/usr/bin/xzcat", "a/b/", ""] {
            let expected = if cfg!(windows) {
                dos_progname(argv0)
            } else {
                argv0.to_owned()
            };
            assert_eq!(from_argv0(OsStr::new(argv0)), expected, "{argv0:?}");
        }
    }

    /// Test that the name of a wrapper is what follows the last `/` of `argv[0]`, like
    /// `${0##*/}`, or the default if `argv[0]` is empty.
    #[test]
    fn script_name_is_basename_of_argv0() {
        for (argv0, expected) in [
            ("lzmore", "lzmore"),
            ("/usr/local/bin/lzless", "lzless"),
            ("bin/xzegrep", "xzegrep"),
            ("x/..", ".."),
            (".", "."),
            ("dir/", ""),
            ("/", ""),
            ("", "xzgrep"),
        ] {
            assert_eq!(
                script_name(OsStr::new(argv0), "xzgrep"),
                expected,
                "{argv0:?}"
            );
        }

        let expected = if cfg!(windows) {
            "lzgrep"
        } else {
            "bin\\lzgrep"
        };
        assert_eq!(script_name(OsStr::new("bin\\lzgrep"), "xzgrep"), expected);
    }

    /// Test that the path of a wrapper is `argv[0]` as it is given, like `$0`, or the default
    /// if `argv[0]` is empty.
    #[test]
    fn script_path_is_argv0() {
        for (argv0, expected) in [
            ("xzmore", "xzmore"),
            ("./lzgrep", "./lzgrep"),
            ("/usr/bin/xzcmp", "/usr/bin/xzcmp"),
            ("dir/", "dir/"),
            ("", "xzgrep"),
        ] {
            assert_eq!(
                script_path(OsStr::new(argv0), "xzgrep"),
                expected,
                "{argv0:?}"
            );
        }
    }

    /// Test that bytes that aren't valid UTF-8 are kept in the name of a wrapper.
    #[cfg(unix)]
    #[test]
    fn script_name_keeps_bytes_of_argv0() {
        use std::os::unix::ffi::OsStrExt;

        let argv0 = OsStr::from_bytes(b"/bin/\xffcmp");
        assert_eq!(
            script_name(argv0, "xzdiff").as_bytes(),
            b"\xffcmp".as_slice()
        );
    }

    /// Test that on DOS-like systems, the path and the suffix are removed from the name,
    /// which is put in lowercase, like upstream.
    #[test]
    fn dos_name_is_lowercase_file_name_without_suffix() {
        for (argv0, expected) in [
            ("xz", "xz"),
            ("C:\\Program Files\\XZ\\UNXZ.EXE", "unxz"),
            ("C:/bin/XzCat.exe", "xzcat"),
            ("bin\\x.y/lzma.exe", "lzma"),
            ("xz.unxz.exe", "xz.unxz"),
            ("xz.unxz", "xz"),
            ("dir.d\\lzcat", "lzcat"),
            ("C:\\bin\\", ""),
            ("Ünxz.EXE", "Ünxz"),
            ("", ""),
        ] {
            assert_eq!(dos_progname(argv0), expected, "{argv0:?}");
        }
    }
}
