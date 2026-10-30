//! Decoding of the LZMA1 properties stored in the header of `.lzma` files.

use crate::ffi;
use crate::Result;

/// Size of the encoded LZMA1 properties in bytes, which begin the header of an `.lzma` file.
pub const LZMA1_PROPERTIES_SIZE: usize = 5;

/// Options of the LZMA1 filter that its encoded properties hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lzma1Properties {
    /// Dictionary size in bytes, which may be any value, including zero.
    pub dict_size: u32,
    /// Number of literal context bits.
    pub lc: u32,
    /// Number of literal position bits.
    pub lp: u32,
    /// Number of position bits.
    pub pb: u32,
}

impl Lzma1Properties {
    /// Decode the LZMA1 properties `props` with `lzma_properties_decode`, like upstream
    /// `lzmainfo` does with the first bytes of an `.lzma` file.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::OptionsError`] if the properties are invalid or unsupported,
    /// and [`crate::Error::MemError`] if memory allocation fails.
    pub fn decode(props: &[u8; LZMA1_PROPERTIES_SIZE]) -> Result<Self> {
        ffi::lzma_lzma1_properties_decode(props)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    /// Test that the properties of the default preset are decoded.
    #[test]
    fn decodes_default_properties() {
        let props = Lzma1Properties::decode(&[0x5d, 0x00, 0x00, 0x80, 0x00]).unwrap();
        assert_eq!(
            props,
            Lzma1Properties {
                dict_size: 1 << 23,
                lc: 3,
                lp: 0,
                pb: 2,
            }
        );
    }

    /// Test that any dictionary size is accepted, and that the properties byte decodes as
    /// `(pb * 5 + lp) * 9 + lc`.
    #[test]
    fn decodes_any_dictionary_size() {
        let props = Lzma1Properties::decode(&[0xa3, 0x00, 0x00, 0x00, 0x00]).unwrap();
        assert_eq!(
            props,
            Lzma1Properties {
                dict_size: 0,
                lc: 1,
                lp: 3,
                pb: 3,
            }
        );
        let props = Lzma1Properties::decode(&[0x00, 0xff, 0xff, 0xff, 0xff]).unwrap();
        assert_eq!(props.dict_size, u32::MAX);
    }

    /// Test that invalid properties bytes and `lc + lp > 4` are rejected.
    #[test]
    fn rejects_invalid_properties() {
        for byte in [0xe1, 0xff, (2 * 5 + 1) * 9 + 4] {
            assert_eq!(
                Lzma1Properties::decode(&[byte, 0x00, 0x00, 0x80, 0x00]),
                Err(Error::OptionsError),
                "{byte:#x}"
            );
        }
    }
}
