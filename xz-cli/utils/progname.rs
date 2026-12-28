//! The program name used as the prefix of messages.

use std::ffi::{OsStr, OsString};

/// Returns the program name for message prefixes: `argv[0]` as given (path included), or
/// `default` if it is missing.
///
/// On Windows, where `argv[0]` is always a full `.exe` path, the lowercase file stem is used.
/// Invalid UTF-8 is replaced (XZ Utils would print the raw bytes).
pub fn progname(default: &str) -> String {
    std::env::args_os()
        .next()
        .map_or_else(|| default.to_owned(), |argv0| from_argv0(&argv0))
}

/// Returns a wrapper's name like the scripts' `${0##*/}`: what follows the last `/` (or `\`
/// on Windows) of `argv0`, or `default` if `argv0` is empty (a script's `$0` never is).
///
/// On Windows, a `.exe` suffix is removed too.
pub fn script_name(argv0: &OsStr, default: &str) -> OsString {
    if argv0.is_empty() {
        return OsString::from(default);
    }
    last_component(argv0)
}

/// Returns a wrapper's path, the equivalent of a script's `$0`: `argv0` as given, or `default`
/// if it is empty.
///
/// A script found via `PATH` would see the resolved path in `$0`. We don't search `PATH`
/// again, since the caller may have found us elsewhere or set a different `argv[0]`, so
/// `xzgrep` reports itself as `xzgrep` rather than `/usr/bin/xzgrep`.
///
/// On Windows, where `argv0` is always a full `.exe` path, this is the same as [`script_name`].
pub fn script_path(argv0: &OsStr, default: &str) -> OsString {
    if cfg!(windows) {
        script_name(argv0, default)
    } else if argv0.is_empty() {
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

/// Returns what follows the last path separator of `path`, or all of it if it has none,
/// without a `.exe` suffix.
#[cfg(not(unix))]
fn last_component(path: &OsStr) -> OsString {
    let path = path.to_string_lossy();
    let start = path.rfind(['/', '\\']).map_or(0, |separator| separator + 1);
    OsString::from(without_exe_suffix(&path[start..]))
}

/// Returns `name` without its `.exe` suffix in any case, if it has one.
#[cfg(any(not(unix), test))]
fn without_exe_suffix(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, extension)) if extension.eq_ignore_ascii_case("exe") => stem,
        _ => name,
    }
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

/// Returns the program name on DOS-like systems: the file name without directory and last
/// extension, ASCII-lowercased.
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

    /// Test that only a `.exe` suffix is removed, in any case.
    #[test]
    fn exe_suffix_is_removed() {
        for (name, expected) in [
            ("xzdiff.exe", "xzdiff"),
            ("XZCMP.EXE", "XZCMP"),
            ("xz.grep.exe", "xz.grep"),
            ("xzgrep", "xzgrep"),
            ("xz.more", "xz.more"),
            ("..", ".."),
            ("€€", "€€"),
        ] {
            assert_eq!(without_exe_suffix(name), expected, "{name:?}");
        }
    }

    /// Test that the path of a wrapper is `argv[0]` as it is given, like `$0`, or the default
    /// if `argv[0]` is empty. On Windows it is just the name.
    #[test]
    fn script_path_is_argv0() {
        for (argv0, expected) in [
            ("xzmore", "xzmore"),
            ("./lzgrep", "./lzgrep"),
            ("/usr/bin/xzcmp", "/usr/bin/xzcmp"),
            ("dir/", "dir/"),
            ("", "xzgrep"),
        ] {
            let expected = if cfg!(windows) {
                script_name(OsStr::new(argv0), "xzgrep")
            } else {
                OsString::from(expected)
            };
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

    /// Test that DOS-like names drop the path and extension and are lowercased.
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
