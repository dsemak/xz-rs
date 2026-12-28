//! Masking of non-printable characters in messages with `?`.
//!
//! What counts as printable depends on the locale's character set (`LC_CTYPE`), selected by
//! [`init_locale`]:
//!
//! - UTF-8: non-printable characters (per `iswprint()`) are masked, as is each byte of an
//!   invalid sequence; an incomplete sequence at the end counts as one character.
//! - C/POSIX (ASCII): every byte that isn't printable ASCII is masked.
//! - Other character sets (e.g. ISO-8859-1): treated like ASCII. XZ Utils would print bytes
//!   printable in that charset as is, which can break UTF-8 output; we deliberately don't.
//!
//! On Windows, names are WTF-8: each byte of an unpaired surrogate is masked, and control
//! characters are the non-printable ones.
//!
//! Program and option names aren't masked; option values are. Since values are `str`,
//! [`arg_text`] encodes non-UTF-8 argument bytes so [`mask_arg`] can mask the original
//! bytes.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::sync::OnceLock;

use crate::utils::numeric::init_numeric_locale;

/// Locale character set, which decides what is printable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Charset {
    /// ASCII, the character set of the C and POSIX locales
    Ascii,
    /// UTF-8
    Utf8,
}

/// Character set of the locale selected by [`init_locale`].
static CHARSET: OnceLock<Charset> = OnceLock::new();

/// First of the 256 characters that encode raw bytes in [`arg_text`] output: the last 256
/// code points of Supplementary Private Use Area-B.
const BYTE_CHARS: u32 = 0x10_FF00;

/// Selects the character classification and numeric locales from the environment
/// (`LC_ALL`, `LC_CTYPE`, `LC_NUMERIC`, `LANG`). Without this call the C locale is used.
///
/// Other categories are left alone since messages aren't translated. If any category's
/// locale doesn't exist (e.g. `LC_CTYPE=UTF-8` forwarded by macOS SSH clients), everything
/// stays in the C locale, as `setlocale(LC_ALL, "")` would fail as a whole.
///
/// Call it at startup before other threads exist: `setlocale()` isn't thread-safe. Only the
/// first call has an effect.
pub fn init_locale() {
    CHARSET.get_or_init(|| {
        if !environment_locale_exists() {
            return Charset::Ascii;
        }
        init_numeric_locale();
        locale_charset()
    });
}

/// Returns whether `setlocale(LC_ALL, "")` would succeed, i.e. every category's locale exists.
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

/// Always `true`: on non-Unix platforms the locale doesn't come from the environment.
#[cfg(not(unix))]
fn environment_locale_exists() -> bool {
    true
}

/// Selects the environment's `LC_CTYPE` locale and returns its character set.
#[cfg(unix)]
fn locale_charset() -> Charset {
    // SAFETY: the locale name is a valid C string, and this runs once at startup, before
    // other threads exist.
    if unsafe { libc::setlocale(libc::LC_CTYPE, c"".as_ptr()) }.is_null() {
        // The requested locale doesn't exist; keep the C locale.
        return Charset::Ascii;
    }
    // SAFETY: nl_langinfo() returns a valid C string, copied before the locale can change.
    let codeset = unsafe { std::ffi::CStr::from_ptr(libc::nl_langinfo(libc::CODESET)) };
    codeset_charset(codeset.to_bytes())
}

/// Maps a `CODESET` name to the masking character set: UTF-8, or ASCII for anything else.
#[cfg(unix)]
fn codeset_charset(codeset: &[u8]) -> Charset {
    if codeset.eq_ignore_ascii_case(b"UTF-8") || codeset.eq_ignore_ascii_case(b"UTF8") {
        Charset::Utf8
    } else {
        Charset::Ascii
    }
}

/// Always UTF-8 on non-Unix platforms (Windows builds use the UTF-8 code page).
#[cfg(not(unix))]
fn locale_charset() -> Charset {
    Charset::Utf8
}

/// Returns the character set selected by [`init_locale`], or ASCII if none was.
fn charset() -> Charset {
    CHARSET.get().copied().unwrap_or(Charset::Ascii)
}

/// Returns `text` (e.g. a file name, possibly not UTF-8) with non-printable characters
/// replaced by `?` (see the [module documentation](self)).
pub(crate) fn mask_nonprint(text: &(impl AsRef<OsStr> + ?Sized)) -> String {
    mask_bytes(text.as_ref().as_encoded_bytes())
}

/// Returns `arg` as text for option parsing and for [`mask_arg`].
///
/// Valid UTF-8 is returned as is. Invalid bytes, and characters that collide with the byte
/// encoding range, are replaced by one [`BYTE_CHARS`] character per byte. Such text is
/// never a valid option value, and [`mask_arg`] recovers the original bytes.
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

/// Masks (part of) an [`arg_text`] string as the original argument bytes would be masked.
pub(crate) fn mask_arg(text: &str) -> String {
    mask_bytes(&arg_bytes(text))
}

/// Returns the original byte length of (part of) an [`arg_text`] string.
pub(crate) fn arg_len(text: &str) -> usize {
    arg_bytes(text).len()
}

/// Returns whether `c` encodes a raw byte in [`arg_text`] output.
fn is_byte_char(c: char) -> bool {
    u32::from(c) >= BYTE_CHARS
}

/// Returns the [`arg_text`] character that encodes `byte`.
fn byte_char(byte: u8) -> char {
    // BYTE_CHARS..=U+10FFFF are all valid chars, so the fallback is unused.
    char::from_u32(BYTE_CHARS + u32::from(byte)).unwrap_or(char::REPLACEMENT_CHARACTER)
}

/// Decodes (part of) an [`arg_text`] string back to the original bytes.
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

/// Masks `bytes` in the locale's character set.
fn mask_bytes(bytes: &[u8]) -> String {
    mask_in(charset(), bytes)
}

/// Masks `bytes` in `charset`.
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

/// Masks UTF-8 `bytes`: each non-`printable` character and each invalid byte becomes `?`,
/// except a trailing incomplete sequence, which becomes a single `?` (as `mbrtowc()` sees
/// it).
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

/// Returns whether `c` is printable in the selected UTF-8 locale, per `iswprint()`.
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

/// Returns whether `c` is printable, i.e. not a control character.
#[cfg(not(unix))]
fn is_printable(c: char) -> bool {
    !c.is_control()
}

/// The tests don't call [`init_locale`] (it is process-wide), so locale-dependent masking
/// uses the C locale here.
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

    /// Test that non-UTF-8 character sets such as ISO-8859-1 are masked like ASCII, keeping
    /// messages valid UTF-8.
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
