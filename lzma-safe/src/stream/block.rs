//! Decoding of XZ Block Headers.

use crate::ffi;
use crate::Result;

/// Information decoded from an XZ Block Header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockHeader {
    /// Size of the Block Header in bytes.
    pub header_size: u32,
    /// Whether the Block Header stores the Compressed Size field.
    pub has_compressed_size: bool,
    /// The Uncompressed Size field, if the Block Header stores it.
    pub uncompressed_size: Option<u64>,
    /// Size of the Compressed Data field of the Block.
    pub compressed_size: u64,
    /// Filter IDs of the filter chain, in the order the filters are listed in the header.
    pub filter_ids: Vec<u64>,
    /// Memory needed to decode the filter chain in bytes, as `lzma_raw_decoder_memusage`
    /// reports it.
    pub decoder_memusage: u64,
    /// The filter chain with the options needed to decode it, written as `xz` command line
    /// options such as `--lzma2=dict=8MiB`.
    pub filter_chain: String,
}

impl BlockHeader {
    /// Decode the Block Header at the beginning of `input` of a Block that uses the Check
    /// `check_id` and whose Unpadded Size is `unpadded_size`, as stored in the Index.
    ///
    /// `input` may extend past the end of the Block Header, but must not extend past the end
    /// of the Block.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::DataError`] if the Block Header is corrupt, doesn't fit into
    /// `input` or doesn't match `unpadded_size`, [`crate::Error::OptionsError`] if it uses
    /// filters or options that are not supported, and [`crate::Error::MemError`] if memory
    /// allocation fails.
    pub fn decode(input: &[u8], check_id: u32, unpadded_size: u64) -> Result<Self> {
        ffi::lzma_block_header_decode(input, check_id, unpadded_size)
    }
}

#[cfg(test)]
mod tests {
    use crate::encoder::options::{Compression, IntegrityCheck};
    use crate::stream::{StreamFlags, HEADER_SIZE};
    use crate::{Action, Error, Index, IndexEntry, Stream};

    use super::*;

    /// Size of the CRC64 Check field.
    const CRC64_SIZE: u64 = 8;

    /// Returns the CRC32 of `data` as liblzma computes it.
    fn crc32(data: &[u8]) -> u32 {
        // SAFETY: `data` is valid for reads of `data.len()` bytes.
        unsafe { liblzma_sys::lzma_crc32(data.as_ptr(), data.len(), 0) }
    }

    /// Compresses `data` into a single-Block `.xz` stream with CRC64 and returns the Block,
    /// which starts with its Block Header, and its Unpadded Size.
    fn compress_block(data: &[u8]) -> (Vec<u8>, u64) {
        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level1, IntegrityCheck::Crc64)
            .unwrap();
        let mut stream = vec![0u8; 4096];
        let (_, mut total) = encoder.process(data, &mut stream, Action::Run).unwrap();
        while !encoder.is_finished() {
            let (_, written) = encoder
                .process(&[], &mut stream[total..], Action::Finish)
                .unwrap();
            total += written;
        }
        stream.truncate(total);

        let footer_start = stream.len() - HEADER_SIZE;
        let footer: [u8; HEADER_SIZE] = stream[footer_start..].try_into().unwrap();
        let index_size = StreamFlags::decode_footer(&footer)
            .unwrap()
            .backward_size
            .unwrap();
        let index_start = footer_start - usize::try_from(index_size).unwrap();
        let mut memlimit = u64::MAX;
        let index = Index::decode_xz_index_field(&stream[index_start..footer_start], &mut memlimit)
            .unwrap();
        let unpadded_size = index
            .iter_blocks()
            .find_map(|entry| match entry {
                IndexEntry::Block(block) => Some(block.unpadded_size),
                IndexEntry::Stream(_) => None,
            })
            .unwrap();

        (stream[HEADER_SIZE..index_start].to_vec(), unpadded_size)
    }

    /// Test that a Block Header written by the single-threaded encoder is decoded.
    #[test]
    fn decode_block_header() {
        let (block, unpadded_size) = compress_block(b"Hello, Block Header!");

        let header = BlockHeader::decode(&block, 4, unpadded_size).unwrap();

        assert_eq!(header.header_size, 12);
        assert!(!header.has_compressed_size);
        assert_eq!(header.uncompressed_size, None);
        assert_eq!(header.compressed_size, unpadded_size - 12 - CRC64_SIZE);
        assert_eq!(header.filter_ids, [0x21]);
        assert!(header.decoder_memusage > 1024 * 1024);
        assert_eq!(header.filter_chain, "--lzma2=dict=1MiB");
    }

    /// Test that a Block whose Unpadded Size leaves no room for Compressed Data is corrupt.
    #[test]
    fn decode_block_header_with_too_small_unpadded_size() {
        let (block, _) = compress_block(b"Hello, Block Header!");

        assert_eq!(
            BlockHeader::decode(&block, 4, 12 + CRC64_SIZE),
            Err(Error::DataError)
        );
    }

    /// Test that the Index Indicator, a Block Header that doesn't fit into the input and a
    /// Block Header with a bad CRC32 are corrupt.
    #[test]
    fn decode_corrupt_block_header() {
        let (block, unpadded_size) = compress_block(b"Hello, Block Header!");

        assert_eq!(
            BlockHeader::decode(&[], 4, unpadded_size),
            Err(Error::DataError)
        );
        assert_eq!(
            BlockHeader::decode(&[0; 16], 4, unpadded_size),
            Err(Error::DataError)
        );
        assert_eq!(
            BlockHeader::decode(&block[..11], 4, unpadded_size),
            Err(Error::DataError)
        );

        let mut corrupt = block.clone();
        corrupt[11] ^= 1;
        assert_eq!(
            BlockHeader::decode(&corrupt, 4, unpadded_size),
            Err(Error::DataError)
        );
    }

    /// Test that a Block Header with an unknown Filter ID is unsupported.
    #[test]
    fn decode_block_header_with_unsupported_filter() {
        let (mut block, unpadded_size) = compress_block(b"Hello, Block Header!");

        // The Filter Flags of LZMA2 start with its Filter ID after the Block Header Size and
        // the Block Flags.
        assert_eq!(block[2], 0x21);
        block[2] = 0x7F;
        let crc = crc32(&block[..8]);
        block[8..12].copy_from_slice(&crc.to_le_bytes());

        assert_eq!(
            BlockHeader::decode(&block, 4, unpadded_size),
            Err(Error::OptionsError)
        );
    }
}
