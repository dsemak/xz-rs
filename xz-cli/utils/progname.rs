//! Name of a program in its messages, like upstream's `tuklib_progname`.

use std::ffi::OsStr;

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
