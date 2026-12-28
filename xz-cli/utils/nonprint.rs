//! Masking of non-printable characters in messages, like upstream's `tuklib_mask_nonprint()`.
//!
//! Like upstream, which decodes the text with `mbrtowc()` and asks `iswprint()` whether each
//! character is printable, what is masked depends on the character set of the locale
//! (`LC_CTYPE`), which [`init_locale`] selects from the environment:
//!
//! - In a UTF-8 locale, each non-printable character is masked, and so is each byte of an
//!   invalid UTF-8 sequence, except that an incomplete sequence at the end is masked as one
//!   character.
//! - In the C and POSIX locales, whose character set is ASCII, each byte that isn't a
//!   printable ASCII character is masked, so that every byte of a multibyte character is.
//! - In the other, rare character sets, such as ISO-8859-1, every byte above 0x7F is masked
//!   too, like in the C locale. Upstream prints the bytes that are printable characters in
//!   such a character set as they are, so that it prints the UTF-8 bytes C3 A9 as C3 and `?`
//!   in ISO-8859-1. This is deliberately not reproduced, so that the messages stay valid
//!   UTF-8.
//!
//! On Windows, where names are WTF-8, the three bytes of an unpaired surrogate are masked
//! each, and control characters are those that aren't printable.
//!
//! Like upstream, the program and the option names in the messages aren't masked. The
//! values of the options are, but they are text, which can't hold the bytes of an argument
//! that aren't valid UTF-8. [`arg_text`] keeps those bytes in the text of an argument for
//! [`mask_arg`].

use std::borrow::Cow;
use std::ffi::OsStr;
use std::sync::OnceLock;

use crate::utils::numeric::init_numeric_locale;

/// Character set of the locale, which decides which characters are printable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Charset {
    /// ASCII, the character set of the C and POSIX locales
    Ascii,
    /// UTF-8
    Utf8,
}

/// Character set of the locale selected by [`init_locale`].
static CHARSET: OnceLock<Charset> = OnceLock::new();

/// First of the characters that stand for the bytes 0 to 255 in the text that [`arg_text`]
/// returns: the last 256 code points of the Supplementary Private Use Area-B.
const BYTE_CHARS: u32 = 0x10_FF00;

/// Selects the locale for classifying characters and for formatting numbers from the
/// environment (`LC_ALL`, `LC_CTYPE`, `LC_NUMERIC` and `LANG`), like upstream
/// `setlocale(LC_ALL, "")` does for masking non-printable characters in messages and for
/// formatting numbers (see [`crate::utils::numeric`]). Without it, the C locale is used.
///
/// The other categories of the locale are kept, since the messages aren't translated. Like
/// with upstream, whose `setlocale(LC_ALL, "")` fails as a whole, the C locale is kept for
/// every category if the locale of any category in the environment doesn't exist, such as
/// with `LC_CTYPE=UTF-8`, which an SSH client on macOS may pass to a server.
///
/// Call it at the start of the program, before other threads are started, as upstream does:
/// it calls `setlocale()`, which isn't thread-safe, so calling it while another thread uses
/// the locale, such as with a locale-dependent function of the C library, is undefined
/// behaviour in the C library. Only the first call selects the locale.
pub fn init_locale() {
    CHARSET.get_or_init(|| {
        if !environment_locale_exists() {
            return Charset::Ascii;
        }
        init_numeric_locale();
        locale_charset()
    });
}

/// Returns whether the locale of every category in the environment exists, so that upstream
/// `setlocale(LC_ALL, "")` would succeed.
#[cfg(unix)]
fn environment_locale_exists() -> bool {
    // SAFETY: the locale name is a valid C string. Like setlocale(LC_ALL, ""), newlocale()
    // reads the locale of each category from the environment, and fails if any is missing.
    let locale = unsafe { libc::newlocale(libc::LC_ALL_MASK, c"".as_ptr(), std::ptr::null_mut()) };
    if locale.is_null() {
        return false;
    }
    // SAFETY: the locale exists and isn't used after it is freed.
    unsafe { libc::freelocale(locale) };
    true
}

/// Returns `true`: on Windows, the locale doesn't depend on the environment.
#[cfg(not(unix))]
fn environment_locale_exists() -> bool {
    true
}

/// Selects the locale for classifying characters from the environment and returns its
/// character set.
#[cfg(unix)]
fn locale_charset() -> Charset {
    // SAFETY: the locale name is a valid C string, and like upstream, the locale is selected
    // once at the start of the program, when no other thread uses it.
    if unsafe { libc::setlocale(libc::LC_CTYPE, c"".as_ptr()) }.is_null() {
        // The locale of the environment doesn't exist, so the C locale is kept.
        return Charset::Ascii;
    }
    // SAFETY: nl_langinfo() returns a valid C string, which is copied before the locale can
    // change again.
    let codeset = unsafe { std::ffi::CStr::from_ptr(libc::nl_langinfo(libc::CODESET)) };
    codeset_charset(codeset.to_bytes())
}

/// Returns the character set in which to mask for the name `codeset` of the character set of
/// the locale: UTF-8 for UTF-8, and ASCII, like in the C locale, for every other one.
#[cfg(unix)]
fn codeset_charset(codeset: &[u8]) -> Charset {
    if codeset.eq_ignore_ascii_case(b"UTF-8") || codeset.eq_ignore_ascii_case(b"UTF8") {
        Charset::Utf8
    } else {
        Charset::Ascii
    }
}

/// Returns the character set of the locale, which is UTF-8 on Windows, where upstream uses
/// the UTF-8 code page, as elsewhere without a C library locale.
#[cfg(not(unix))]
fn locale_charset() -> Charset {
    Charset::Utf8
}

/// Returns the character set of the locale selected by [`init_locale`], or ASCII of the C
/// locale if none has been selected.
fn charset() -> Charset {
    CHARSET.get().copied().unwrap_or(Charset::Ascii)
}

/// Returns `text` with each non-printable character replaced by `?`, like upstream
/// `tuklib_mask_nonprint()` (see the [module documentation](self)).
///
/// The bytes of `text`, such as a file name, are masked as they are, even if they aren't
/// valid UTF-8.
pub(crate) fn mask_nonprint(text: &(impl AsRef<OsStr> + ?Sized)) -> String {
    mask_bytes(text.as_ref().as_encoded_bytes())
}

/// Returns the text of the argument `arg` for parsing the value of an option and for
/// reporting it with [`mask_arg`].
///
/// A valid UTF-8 argument is its text, except that each character among the last 256 code
/// points of Unicode, which are for private use, is replaced by the characters of its bytes,
/// like each byte that isn't valid UTF-8. Such an argument is never a valid value, and
/// [`mask_arg`] masks the bytes of the argument as they are.
pub(crate) fn arg_text(arg: &OsStr) -> Cow<'_, str> {
    let bytes = arg.as_encoded_bytes();
    if let Ok(text) = std::str::from_utf8(bytes) {
        if !text.chars().any(is_byte_char) {
            return Cow::Borrowed(text);
        }
    }

    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            if is_byte_char(c) {
                text.extend(c.encode_utf8(&mut [0; 4]).bytes().map(byte_char));
            } else {
                text.push(c);
            }
        }
        text.extend(chunk.invalid().iter().copied().map(byte_char));
    }
    Cow::Owned(text)
}

/// Returns a part of the text of an argument returned by [`arg_text`] with each
/// non-printable character replaced by `?`, like upstream `tuklib_mask_nonprint()` masks the
/// same part of the argument (see the [module documentation](self)).
pub(crate) fn mask_arg(text: &str) -> String {
    mask_bytes(&arg_bytes(text))
}

/// Returns the number of bytes of the part of an argument whose text [`arg_text`] returns
/// as `text`.
pub(crate) fn arg_len(text: &str) -> usize {
    arg_bytes(text).len()
}

/// Returns whether `c` stands for a byte in the text that [`arg_text`] returns.
fn is_byte_char(c: char) -> bool {
    u32::from(c) >= BYTE_CHARS
}

/// Returns the character that stands for `byte` in the text that [`arg_text`] returns.
fn byte_char(byte: u8) -> char {
    // The code points from `BYTE_CHARS` to U+10FFFF are all characters.
    char::from_u32(BYTE_CHARS + u32::from(byte)).unwrap_or(char::REPLACEMENT_CHARACTER)
}

/// Returns the bytes of the part of an argument whose text [`arg_text`] returns as `text`.
fn arg_bytes(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    for c in text.chars() {
        match u32::from(c).checked_sub(BYTE_CHARS) {
            Some(byte) => bytes.extend(u8::try_from(byte).ok()),
            None => bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    bytes
}

/// Returns `bytes` with each non-printable character in the character set of the locale
/// replaced by `?`.
fn mask_bytes(bytes: &[u8]) -> String {
    mask_in(charset(), bytes)
}

/// Returns `bytes` with each non-printable character in the character set `charset`
/// replaced by `?`.
fn mask_in(charset: Charset, bytes: &[u8]) -> String {
    match charset {
        Charset::Ascii => bytes
            .iter()
            .map(|&byte| {
                if byte == b' ' || byte.is_ascii_graphic() {
                    char::from(byte)
                } else {
                    '?'
                }
            })
            .collect(),
        Charset::Utf8 => mask_utf8(bytes, is_printable),
    }
}

/// Returns the UTF-8 `bytes` with each character that isn't `printable` replaced by `?`, as
/// is each byte of an invalid UTF-8 sequence, except that an incomplete sequence at the end
/// is masked as one character, like `mbrtowc()` decodes it.
fn mask_utf8(bytes: &[u8], printable: impl Fn(char) -> bool) -> String {
    let mut masked = String::with_capacity(bytes.len());
    let mut chunks = bytes.utf8_chunks().peekable();
    while let Some(chunk) = chunks.next() {
        masked.extend(
            chunk
                .valid()
                .chars()
                .map(|c| if printable(c) { c } else { '?' }),
        );

        // An invalid part of more than one byte is a truncated sequence, which is an
        // incomplete character only at the end.
        let invalid = chunk.invalid().len();
        let masks = if chunks.peek().is_none() {
            invalid.min(1)
        } else {
            invalid
        };
        masked.extend(std::iter::repeat_n('?', masks));
    }
    masked
}

/// Returns whether `c` is printable in the UTF-8 locale selected by [`init_locale`], as
/// upstream asks `iswprint()`.
#[cfg(unix)]
fn is_printable(c: char) -> bool {
    extern "C" {
        // `wint_t` is a 32-bit integer, unsigned with glibc and musl and signed on macOS and
        // the BSDs, which holds every code point either way.
        fn iswprint(wc: u32) -> libc::c_int;
    }

    // SAFETY: iswprint() accepts any wide character, which is a code point in a UTF-8
    // locale.
    unsafe { iswprint(u32::from(c)) != 0 }
}

/// Returns whether `c` is printable, which control characters aren't.
#[cfg(not(unix))]
fn is_printable(c: char) -> bool {
    !c.is_control()
}

/// The tests don't call [`init_locale`], which selects the locale for the whole process, so
/// that the functions that mask in the character set of the locale use the C locale.
#[cfg(test)]
mod tests {
    use super::*;

    /// Returns `bytes` masked in a UTF-8 locale in which control characters aren't
    /// printable.
    fn mask_utf8_controls(bytes: &[u8]) -> String {
        mask_utf8(bytes, |c| !c.is_control())
    }

    /// Test that the characters that aren't printable are masked in a UTF-8 locale.
    #[test]
    fn mask_utf8_replaces_nonprintable() {
        assert_eq!(mask_utf8_controls(b"a\tb\nc.xz"), "a?b?c.xz");
        assert_eq!(mask_utf8_controls("\u{1b}[0m\u{7f}".as_bytes()), "?[0m?");
        assert_eq!(
            mask_utf8_controls("h\u{e9}llo\u{85}".as_bytes()),
            "h\u{e9}llo?"
        );
        assert_eq!(mask_utf8(b"a\xc3\xa9b", |c| c.is_ascii()), "a?b");
    }

    /// Test that each byte of an invalid UTF-8 sequence is masked in a UTF-8 locale, but an
    /// incomplete sequence at the end as one character.
    #[test]
    fn mask_utf8_invalid_sequences() {
        assert_eq!(mask_utf8_controls(b"a\xffb"), "a?b");
        assert_eq!(mask_utf8_controls(b"\xff\xfe"), "??");
        assert_eq!(mask_utf8_controls(b"a\xe2\x82b"), "a??b");
        assert_eq!(mask_utf8_controls(b"a\xe2\x82"), "a?");
        assert_eq!(mask_utf8_controls(b"\xff\xe2\x82"), "??");
    }

    /// Test that each byte that isn't a printable ASCII character is masked in the C locale.
    #[test]
    fn mask_in_c_locale() {
        let mask_ascii = |text: &str| mask_in(Charset::Ascii, text.as_bytes());
        assert_eq!(mask_ascii("a b~\t\u{7f}\n"), "a b~???");
        assert_eq!(mask_ascii("h\u{e9}llo"), "h??llo");
        assert_eq!(mask_ascii("\u{200b}"), "???");
    }

    /// Test that a character set other than UTF-8, such as ISO-8859-1, is masked like
    /// ASCII, unlike with upstream, so that the bytes above 0x7F are masked and the messages
    /// stay valid UTF-8.
    #[cfg(unix)]
    #[test]
    fn non_utf8_codeset_is_masked_like_ascii() {
        for codeset in [&b"UTF-8"[..], b"utf8"] {
            assert_eq!(codeset_charset(codeset), Charset::Utf8);
        }
        for codeset in [&b"US-ASCII"[..], b"ISO8859-1", b"ISO-8859-15", b"CP1252"] {
            assert_eq!(codeset_charset(codeset), Charset::Ascii);
        }
        assert_eq!(mask_in(Charset::Ascii, b"h\xe9llo"), "h?llo");
    }

    /// Test that the bytes of a name that isn't valid UTF-8 are masked as they are.
    #[cfg(unix)]
    #[test]
    fn mask_nonprint_invalid_utf8() {
        use std::os::unix::ffi::OsStrExt;

        assert_eq!(mask_nonprint(OsStr::from_bytes(b"n\xff\xfe.xz")), "n??.xz");
    }

    /// Test that the text of a valid UTF-8 argument is the argument itself.
    #[test]
    fn arg_text_of_unicode() {
        assert!(matches!(
            arg_text(OsStr::new("dict=1\u{e9}")),
            Cow::Borrowed("dict=1\u{e9}")
        ));
        assert_eq!(mask_arg("dict=\u{1}"), "dict=?");
    }

    /// Test that the bytes of an argument that isn't valid UTF-8 are masked as they are in
    /// any part of its text, of which the length in bytes is that of the part of the
    /// argument.
    #[cfg(unix)]
    #[test]
    fn arg_text_keeps_bytes() {
        use std::os::unix::ffi::OsStrExt;

        let arg = OsStr::from_bytes(b"1\xe2\x82,\xc3\xa9\xff");
        let text = arg_text(arg);
        let (size, rest) = text.split_once(',').unwrap();
        assert_eq!(size.strip_prefix('1').map(arg_len), Some(2));
        assert_eq!(mask_arg(rest), "???");
        assert_eq!(arg_len(&text), arg.len());
        assert_eq!(arg_bytes(&text), arg.as_bytes());
    }

    /// Test that a private use character among those that stand for bytes is kept as its
    /// bytes.
    #[test]
    fn arg_text_of_byte_char() {
        let arg = OsStr::new("x\u{10ff41}\u{10fffd}");
        let text = arg_text(arg);
        assert_eq!(text.chars().count(), 9);
        assert_eq!(arg_bytes(&text), arg.as_encoded_bytes());
        assert_eq!(mask_arg(&text), "x????????");
    }
}
