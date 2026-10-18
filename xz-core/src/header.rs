//! Helpers for reading and inspecting XZ stream headers.

use std::io;

use crate::config::DecodeMode;
use crate::io::read_retrying;

/// Size of the legacy `LZMA_Alone` header in bytes.
pub const LZMA_ALONE_HEADER_SIZE: usize = lzma_safe::LZMA_ALONE_HEADER_SIZE;

/// Magic bytes at the beginning of an XZ Stream Header.
pub const XZ_STREAM_HEADER_MAGIC: [u8; 6] = lzma_safe::stream::HEADER_MAGIC;

/// Size of an `.xz` stream header in bytes.
pub const XZ_STREAM_HEADER_SIZE: usize = lzma_safe::stream::HEADER_SIZE;

/// Magic bytes at the beginning of an lzip member.
pub const LZIP_HEADER_MAGIC: [u8; 4] = *b"LZIP";

/// Number of bytes needed to distinguish the auto-detected decoder formats.
pub const DECODE_FORMAT_PROBE_SIZE: usize = LZMA_ALONE_HEADER_SIZE;

/// Largest `lc + lp` accepted by the LZMA1 decoder.
const LZMA_LCLP_MAX: u8 = 4;

/// Largest known uncompressed size of a plausible legacy `.lzma` file.
const LZMA_ALONE_SIZE_MAX: u64 = 1 << 38;

/// Reads enough bytes from `input` to identify the formats supported by auto-detection.
///
/// The returned prefix can be chained back into the decode stream after probing. Reads
/// interrupted by a signal are retried.
///
/// # Errors
///
/// Returns an error if reading from `input` fails.
pub fn read_decode_format_probe_prefix(input: &mut impl io::Read) -> io::Result<Vec<u8>> {
    let mut prefix = Vec::with_capacity(DECODE_FORMAT_PROBE_SIZE);
    let mut tmp = [0_u8; DECODE_FORMAT_PROBE_SIZE];

    while prefix.len() < tmp.len() {
        let offset = prefix.len();
        let n = read_retrying(input, &mut tmp[offset..])?;
        if n == 0 {
            break;
        }
        prefix.extend_from_slice(&tmp[offset..offset + n]);
    }

    Ok(prefix)
}

/// Container format of compressed input, which selects the decoder like upstream `xz`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputFormat {
    /// `.xz` Streams
    Xz,
    /// A legacy `.lzma` stream
    Lzma,
    /// lzip `.lz` members
    Lzip,
    /// A raw stream without any container
    Raw,
}

impl InputFormat {
    /// Returns the format of the input whose probe prefix (see
    /// [`read_decode_format_probe_prefix`]) is `prefix` when decoding in `mode`.
    ///
    /// Only [`DecodeMode::Auto`] depends on the input, which is detected like upstream `xz`
    /// does: `.xz` and `.lz` by their magic bytes and, as the least reliable detection
    /// comes last, `.lzma` by a plausible header. Input in none of these formats is taken
    /// as `.xz`, whose decoder then reports it as unrecognized.
    pub(crate) fn of_input(mode: DecodeMode, prefix: &[u8]) -> Self {
        match mode {
            DecodeMode::Auto => detect_decode_format(prefix).unwrap_or(Self::Xz),
            DecodeMode::Xz => Self::Xz,
            DecodeMode::Lzma => Self::Lzma,
            DecodeMode::Lzip => Self::Lzip,
            DecodeMode::Raw => Self::Raw,
        }
    }
}

/// Returns the format detected from the probe prefix like [`InputFormat::of_input`] does
/// in [`DecodeMode::Auto`], or `None` if the input is in none of the formats.
fn detect_decode_format(prefix: &[u8]) -> Option<InputFormat> {
    if prefix.starts_with(&XZ_STREAM_HEADER_MAGIC) {
        Some(InputFormat::Xz)
    } else if prefix.starts_with(&LZIP_HEADER_MAGIC) {
        Some(InputFormat::Lzip)
    } else if is_lzma_alone_header(prefix) {
        Some(InputFormat::Lzma)
    } else {
        None
    }
}

/// Returns `true` when the probe prefix looks like `.xz`, legacy `.lzma`, or `.lz`.
pub fn is_known_decode_format(prefix: &[u8]) -> bool {
    detect_decode_format(prefix).is_some()
}

/// Returns `true` when the probe prefix looks like a format accepted by `mode`.
///
/// This mirrors the format detection of upstream `xz`: `.xz` and `.lz` input is recognized
/// by its magic bytes and legacy `.lzma` input by a plausible header. Raw streams have no
/// header, so any prefix is accepted in [`DecodeMode::Raw`].
pub fn is_decode_format_for_mode(prefix: &[u8], mode: DecodeMode) -> bool {
    match mode {
        DecodeMode::Auto => is_known_decode_format(prefix),
        DecodeMode::Xz => prefix.starts_with(&XZ_STREAM_HEADER_MAGIC),
        DecodeMode::Lzma => is_lzma_alone_header(prefix),
        DecodeMode::Lzip => prefix.starts_with(&LZIP_HEADER_MAGIC),
        DecodeMode::Raw => true,
    }
}

/// Returns `true` when the probe prefix looks like a legacy `.lzma` header.
fn is_lzma_alone_header(prefix: &[u8]) -> bool {
    if prefix.len() < LZMA_ALONE_HEADER_SIZE {
        return false;
    }

    // The properties byte encodes `(pb * 5 + lp) * 9 + lc`; liblzma rejects
    // values out of range and `lc + lp > 4`.
    let properties = prefix[0];
    if properties >= 9 * 5 * 5 {
        return false;
    }
    let lc = properties % 9;
    let lp = (properties / 9) % 5;
    if lc + lp > LZMA_LCLP_MAX {
        return false;
    }

    let mut dict_size_bytes = [0_u8; 4];
    dict_size_bytes.copy_from_slice(&prefix[1..5]);
    let dict_size = u32::from_le_bytes(dict_size_bytes);
    if dict_size != u32::MAX && !is_picky_lzma_dict_size(dict_size) {
        return false;
    }

    let mut uncompressed_size_bytes = [0_u8; 8];
    uncompressed_size_bytes.copy_from_slice(&prefix[5..LZMA_ALONE_HEADER_SIZE]);
    let uncompressed_size = u64::from_le_bytes(uncompressed_size_bytes);
    // Like upstream, reject known sizes above 256 GiB as implausible.
    uncompressed_size == u64::MAX || uncompressed_size <= LZMA_ALONE_SIZE_MAX
}

/// Returns `true` when the LZMA dictionary size is valid.
fn is_picky_lzma_dict_size(dict_size: u32) -> bool {
    if dict_size == 0 {
        return false;
    }

    let mut rounded = dict_size - 1;
    rounded |= rounded >> 2;
    rounded |= rounded >> 3;
    rounded |= rounded >> 4;
    rounded |= rounded >> 8;
    rounded |= rounded >> 16;
    rounded = rounded.wrapping_add(1);

    rounded == dict_size
}

#[cfg(test)]
mod tests {
    use super::{
        is_decode_format_for_mode, is_known_decode_format, read_decode_format_probe_prefix,
        InputFormat, LZIP_HEADER_MAGIC, LZMA_ALONE_HEADER_SIZE, XZ_STREAM_HEADER_MAGIC,
    };
    use crate::config::DecodeMode;
    use crate::io::tests::InterruptingReader;

    /// Detect `.xz` input from the stream header magic.
    #[test]
    fn detects_xz_probe_prefix() {
        let mut prefix = Vec::from(XZ_STREAM_HEADER_MAGIC);
        prefix.resize(LZMA_ALONE_HEADER_SIZE, 0);
        assert!(is_known_decode_format(&prefix));
    }

    /// Detect lzip input from the member magic.
    #[test]
    fn detects_lzip_probe_prefix() {
        let mut prefix = Vec::from(LZIP_HEADER_MAGIC);
        prefix.resize(LZMA_ALONE_HEADER_SIZE, 0);
        assert!(is_known_decode_format(&prefix));
    }

    /// Detect a plausible legacy `.lzma` header.
    #[test]
    fn detects_lzma_alone_probe_prefix() {
        #[rustfmt::skip]
        let prefix = [
            0x5D,                                           // lc/lp/pb
            0x00, 0x00, 0x80, 0x00,                         // 8 MiB dictionary
            0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, // unknown size
        ];
        assert!(is_known_decode_format(&prefix));
    }

    /// Reject arbitrary input that doesn't match any supported format.
    #[test]
    fn rejects_unknown_probe_prefix() {
        assert!(!is_known_decode_format(b"foo"));
    }

    /// Reject a legacy `.lzma` header with `lc + lp > 4` like upstream `xz`.
    #[test]
    fn rejects_lzma_alone_probe_prefix_with_too_large_lc_lp() {
        #[rustfmt::skip]
        let prefix = [
            0x0D,                                           // lc = 4, lp = 1, pb = 0
            0x00, 0x00, 0x80, 0x00,                         // 8 MiB dictionary
            0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, // unknown size
        ];
        assert!(!is_known_decode_format(&prefix));
    }

    /// Accept a known `.lzma` uncompressed size up to 256 GiB like upstream `xz`.
    #[test]
    fn checks_lzma_alone_probe_prefix_uncompressed_size_limit() {
        let lzma_header = |uncompressed_size: u64| {
            let mut prefix = vec![0x5D, 0x00, 0x00, 0x80, 0x00];
            prefix.extend_from_slice(&uncompressed_size.to_le_bytes());
            prefix
        };

        assert!(is_known_decode_format(&lzma_header(0)));
        assert!(is_known_decode_format(&lzma_header(1 << 38)));
        assert!(is_known_decode_format(&lzma_header(u64::MAX)));
        assert!(!is_known_decode_format(&lzma_header((1 << 38) + 1)));
        assert!(!is_known_decode_format(&lzma_header(u64::MAX - 1)));
    }

    /// Recognize only the format selected by the decode mode.
    #[test]
    fn detects_probe_prefix_for_mode() {
        let mut xz = Vec::from(XZ_STREAM_HEADER_MAGIC);
        xz.resize(LZMA_ALONE_HEADER_SIZE, 0);
        let mut lzip = Vec::from(LZIP_HEADER_MAGIC);
        lzip.resize(LZMA_ALONE_HEADER_SIZE, 0);
        #[rustfmt::skip]
        let lzma = [
            0x5D,                                           // lc/lp/pb
            0x00, 0x00, 0x80, 0x00,                         // 8 MiB dictionary
            0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, // unknown size
        ];

        for prefix in [xz.as_slice(), &lzip, &lzma] {
            assert!(is_decode_format_for_mode(prefix, DecodeMode::Auto));
        }
        assert!(is_decode_format_for_mode(&xz, DecodeMode::Xz));
        assert!(!is_decode_format_for_mode(&lzma, DecodeMode::Xz));
        assert!(!is_decode_format_for_mode(&lzip, DecodeMode::Xz));
        assert!(is_decode_format_for_mode(&lzma, DecodeMode::Lzma));
        assert!(!is_decode_format_for_mode(&xz, DecodeMode::Lzma));
        assert!(!is_decode_format_for_mode(&lzip, DecodeMode::Lzma));
        assert!(is_decode_format_for_mode(&lzip, DecodeMode::Lzip));
        assert!(!is_decode_format_for_mode(&xz, DecodeMode::Lzip));
        assert!(!is_decode_format_for_mode(&lzma, DecodeMode::Lzip));
        assert!(is_decode_format_for_mode(b"foo", DecodeMode::Raw));

        for mode in [
            DecodeMode::Auto,
            DecodeMode::Xz,
            DecodeMode::Lzma,
            DecodeMode::Lzip,
        ] {
            assert!(!is_decode_format_for_mode(b"", mode));
            assert!(!is_decode_format_for_mode(b"foo", mode));
        }
    }

    /// Select the format of the input from the probe prefix only in automatic detection,
    /// where unrecognized input is taken as `.xz`.
    #[test]
    fn selects_input_format_for_mode() {
        let mut xz = Vec::from(XZ_STREAM_HEADER_MAGIC);
        xz.resize(LZMA_ALONE_HEADER_SIZE, 0);
        let mut lzip = Vec::from(LZIP_HEADER_MAGIC);
        lzip.resize(LZMA_ALONE_HEADER_SIZE, 0);
        let lzma = [
            0x5D, 0x00, 0x00, 0x80, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ];

        for (prefix, format) in [
            (xz.as_slice(), InputFormat::Xz),
            (&lzip, InputFormat::Lzip),
            (&lzma, InputFormat::Lzma),
            (b"foo", InputFormat::Xz),
            (b"", InputFormat::Xz),
        ] {
            assert_eq!(InputFormat::of_input(DecodeMode::Auto, prefix), format);
        }
        for (mode, format) in [
            (DecodeMode::Xz, InputFormat::Xz),
            (DecodeMode::Lzma, InputFormat::Lzma),
            (DecodeMode::Raw, InputFormat::Raw),
        ] {
            assert_eq!(InputFormat::of_input(mode, &lzip), format);
        }
        for prefix in [xz.as_slice(), &lzip, &lzma, b""] {
            assert_eq!(
                InputFormat::of_input(DecodeMode::Lzip, prefix),
                InputFormat::Lzip
            );
        }
    }

    /// Read at most the auto-detect probe size from the input.
    #[test]
    fn reads_decode_probe_prefix_without_requiring_eof() {
        #[rustfmt::skip]
        let input = [
            0x5D,                                           // lc/lp/pb
            0x00, 0x00, 0x80, 0x00,                         // 8 MiB dictionary
            0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, // unknown size
            b'x',                                           // trailing bytes
            b'y',
        ];
        let mut cursor = std::io::Cursor::new(input);

        let prefix = read_decode_format_probe_prefix(&mut cursor).unwrap();

        assert_eq!(prefix.len(), LZMA_ALONE_HEADER_SIZE);
    }

    /// Test that reads interrupted by a signal are retried while reading the probe prefix.
    #[test]
    fn reads_decode_probe_prefix_retrying_interrupted_reads() {
        let mut reader = InterruptingReader::new(&XZ_STREAM_HEADER_MAGIC);

        let prefix = read_decode_format_probe_prefix(&mut reader).unwrap();

        assert_eq!(prefix, XZ_STREAM_HEADER_MAGIC);
    }
}
