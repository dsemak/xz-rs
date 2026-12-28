//! High-level API for extracting metadata from XZ files.

use std::io::{self, Read, Seek, SeekFrom};
use std::num::NonZeroU64;

use lzma_safe::stream::{BlockHeader, StreamFlags, BLOCK_HEADER_SIZE_MAX};
use lzma_safe::{BlockInfo as LzmaBlockInfo, Index, IndexEntry, StreamInfo as LzmaStreamInfo};

use crate::{BackendError, Error, Result};

/// Size of an XZ Stream Header/Footer in bytes.
const STREAM_HEADER_SIZE: usize = lzma_safe::stream::HEADER_SIZE;
const STREAM_HEADER_SIZE_U64: u64 = STREAM_HEADER_SIZE as u64;

/// Stream Padding is a sequence of `0x00` bytes whose size is a multiple of four bytes.
const STREAM_PADDING_WORD_SIZE: usize = 4;
const STREAM_PADDING_ALIGNMENT_BYTES: u64 = STREAM_PADDING_WORD_SIZE as u64;

/// Minimum size of a valid XZ stream: header + footer.
const MIN_STREAM_SIZE: u64 = 2 * STREAM_HEADER_SIZE_U64;

/// Detailed information about an XZ file including streams and blocks.
pub struct FileInfo {
    /// Decoded Index for the whole file (may contain multiple Streams).
    index: Index,
    /// Total file size
    file_size: u64,
}

impl FileInfo {
    /// Get the number of streams in the file.
    pub fn stream_count(&self) -> u64 {
        self.index.stream_count()
    }

    /// Get the total number of blocks in all streams.
    pub fn block_count(&self) -> u64 {
        self.index.block_count()
    }

    /// Get the compressed file size.
    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    /// Get the total uncompressed size.
    pub fn uncompressed_size(&self) -> u64 {
        self.index.uncompressed_size()
    }

    /// Get the bitmask of integrity checks used.
    pub fn checks(&self) -> u32 {
        self.index.checks()
    }

    /// Collect all streams into a vector.
    ///
    /// # Returns
    ///
    /// Returns a vector of [`StreamInfo`] objects.
    pub fn streams(&self) -> Vec<StreamInfo> {
        self.index
            .iter_streams()
            .filter_map(|entry| {
                if let IndexEntry::Stream(info) = entry {
                    Some(StreamInfo::from_lzma_stream_info(&info))
                } else {
                    None
                }
            })
            .collect()
    }

    /// Returns a vector containing metadata for all blocks within the XZ file.
    pub fn blocks(&self) -> Vec<BlockInfo> {
        // Every Stream is reported before its Blocks.
        let mut stream = None;
        self.index
            .iter()
            .filter_map(|entry| match entry {
                IndexEntry::Stream(info) => {
                    stream = Some(StreamInfo::from_lzma_stream_info(&info));
                    None
                }
                IndexEntry::Block(info) => stream
                    .as_ref()
                    .map(|stream| BlockInfo::from_lzma_block_info(&info, stream)),
            })
            .collect()
    }
}

/// Information about a stream within an XZ file.
#[derive(Debug, Clone)]
pub struct StreamInfo {
    /// Stream number (1-based).
    pub number: u64,
    /// Number of blocks in the stream.
    pub block_count: u64,
    /// Compressed start offset.
    pub compressed_offset: u64,
    /// Uncompressed start offset.
    pub uncompressed_offset: u64,
    /// Compressed size (without padding).
    pub compressed_size: u64,
    /// Uncompressed size.
    pub uncompressed_size: u64,
    /// Padding size following the stream.
    pub padding: u64,
    /// Check ID of the integrity check used in the stream, which may be one that liblzma
    /// doesn't support.
    pub check_id: u32,
    /// Size in bytes of the Check field of each block in the stream.
    pub check_size: u32,
}

impl StreamInfo {
    fn from_lzma_stream_info(info: &LzmaStreamInfo) -> Self {
        // The flags of every Stream are known once its Stream Footer has been decoded.
        let check_id = info.flags.map_or(0, |flags| flags.check_id);
        Self {
            number: info.number,
            block_count: info.block_count,
            compressed_offset: info.compressed_offset,
            uncompressed_offset: info.uncompressed_offset,
            compressed_size: info.compressed_size,
            uncompressed_size: info.uncompressed_size,
            padding: info.padding,
            check_id,
            check_size: lzma_safe::lzma_check_size(check_id),
        }
    }
}

/// Information about a block within an XZ file.
#[derive(Debug, Clone)]
pub struct BlockInfo {
    /// Number of the stream containing the block (1-based).
    pub stream_number: u64,
    /// Check ID of the integrity check used in the stream containing the block.
    pub check_id: u32,
    /// Block number within the current stream (1-based).
    pub number_in_stream: u64,
    /// Block number within the entire file (1-based).
    pub number_in_file: u64,
    /// Compressed start offset within the file.
    pub compressed_file_offset: u64,
    /// Uncompressed start offset within the file.
    pub uncompressed_file_offset: u64,
    /// Total compressed size (including headers).
    pub total_size: u64,
    /// Uncompressed size.
    pub uncompressed_size: u64,
    /// Unpadded size.
    pub unpadded_size: u64,
}

impl BlockInfo {
    fn from_lzma_block_info(info: &LzmaBlockInfo, stream: &StreamInfo) -> Self {
        Self {
            stream_number: stream.number,
            check_id: stream.check_id,
            number_in_stream: info.number_in_stream,
            number_in_file: info.number_in_file,
            compressed_file_offset: info.compressed_file_offset,
            uncompressed_file_offset: info.uncompressed_file_offset,
            total_size: info.total_size,
            uncompressed_size: info.uncompressed_size,
            unpadded_size: info.unpadded_size,
        }
    }
}

/// Details of a block that are read from its Block Header and Check field rather than from
/// the Index.
#[derive(Debug, Clone)]
pub struct BlockDetails {
    /// The decoded Block Header.
    pub header: BlockHeader,
    /// The value of the Check field, which is empty if the block has no integrity check.
    pub check: Vec<u8>,
}

/// Reads the details of `block` from the XZ file `reader` that its [`FileInfo`] has been
/// extracted from, like upstream `xz --list` does when it is very verbose.
///
/// # Errors
///
/// Returns [`Error::Backend`] with [`BackendError::DataError`] if the Block Header is corrupt
/// or doesn't match the Index, with [`BackendError::OptionsError`] if it uses unsupported
/// filters or options, or with another error that liblzma reports for it, and
/// [`Error::Read`] or [`Error::Io`] if reading or seeking fails.
pub fn read_block_details<R: Read + Seek>(
    reader: &mut R,
    block: &BlockInfo,
) -> Result<BlockDetails> {
    let check_size = u64::from(lzma_safe::lzma_check_size(block.check_id));

    // Like upstream, the whole Block Header is read at once, without reading past the end of
    // the Block or even into its Check field.
    let header_len = block
        .total_size
        .saturating_sub(check_size)
        .min(BLOCK_HEADER_SIZE_MAX as u64);
    let mut header = vec![0u8; usize::try_from(header_len).map_err(|_| corrupt())?];
    read_exact_at(reader, block.compressed_file_offset, &mut header)?;
    let header = BlockHeader::decode(&header, block.check_id, block.unpadded_size)
        .map_err(Error::Backend)?;
    if header
        .uncompressed_size
        .is_some_and(|size| size != block.uncompressed_size)
    {
        return Err(corrupt());
    }

    let mut check = vec![0u8; usize::try_from(check_size).map_err(|_| corrupt())?];
    if !check.is_empty() {
        let check_offset = block
            .compressed_file_offset
            .checked_add(block.total_size)
            .and_then(|end| end.checked_sub(check_size))
            .ok_or_else(corrupt)?;
        read_exact_at(reader, check_offset, &mut check)?;
    }

    Ok(BlockDetails { header, check })
}

/// Returns the error that liblzma's file info decoder reports when the structure of the file
/// is invalid.
fn corrupt() -> Error {
    Error::Backend(BackendError::DataError)
}

/// Converts `err` of decoding a part of the file other than the first Stream Header like
/// liblzma's file info decoder does: once the file is known to begin with a Stream Header,
/// Magic Bytes that don't match mean that the data is corrupt, not that its format is
/// unknown.
fn hide_format_error(err: BackendError) -> Error {
    match err {
        BackendError::FormatError => corrupt(),
        err => Error::Backend(err),
    }
}

/// Read exactly `buf.len()` bytes at an absolute file offset.
///
/// A file that ends before is reported like liblzma reports input that ends too early.
fn read_exact_at<R: Read + Seek>(reader: &mut R, offset: u64, buf: &mut [u8]) -> Result<()> {
    reader.seek(SeekFrom::Start(offset))?;
    reader.read_exact(buf).map_err(|err| {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            Error::Backend(BackendError::BufError)
        } else {
            Error::Read(err)
        }
    })
}

/// Read an XZ Stream Header (`LZMA_STREAM_HEADER_SIZE`) at an absolute file offset.
fn read_stream_header_at<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
) -> Result<[u8; STREAM_HEADER_SIZE]> {
    let mut header = [0u8; STREAM_HEADER_SIZE];
    read_exact_at(reader, offset, &mut header)?;
    Ok(header)
}

/// Read an XZ Stream Footer (`LZMA_STREAM_HEADER_SIZE`) at an absolute file offset.
fn read_stream_footer_at<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
) -> Result<[u8; STREAM_HEADER_SIZE]> {
    let mut footer = [0u8; STREAM_HEADER_SIZE];
    read_exact_at(reader, offset, &mut footer)?;
    Ok(footer)
}

/// Returns `true` if the given padding word is all zero bytes.
fn is_zero_padding_word(word: [u8; STREAM_PADDING_WORD_SIZE]) -> bool {
    word.iter().all(|b| *b == 0)
}

/// Consume Stream Padding bytes preceding `pos`.
///
/// Returns `(new_pos, padding_len)` where `new_pos` points to the end of the Stream Footer.
fn consume_stream_padding<R: Read + Seek>(reader: &mut R, mut pos: u64) -> Result<(u64, u64)> {
    let mut padding: u64 = 0;

    while pos >= STREAM_PADDING_ALIGNMENT_BYTES {
        let mut word = [0u8; STREAM_PADDING_WORD_SIZE];
        read_exact_at(reader, pos - STREAM_PADDING_ALIGNMENT_BYTES, &mut word)?;
        if is_zero_padding_word(word) {
            padding += STREAM_PADDING_ALIGNMENT_BYTES;
            pos -= STREAM_PADDING_ALIGNMENT_BYTES;
        } else {
            break;
        }
    }

    Ok((pos, padding))
}

/// Validate the Index size from Stream Footer and convert it to `usize`.
///
/// The XZ format stores Index size (Backward Size) in bytes and it must be
/// a multiple of four bytes.
fn checked_index_len(index_size: u64) -> Result<usize> {
    if !index_size.is_multiple_of(STREAM_PADDING_ALIGNMENT_BYTES) {
        return Err(corrupt());
    }

    // An Index that doesn't fit into the address space cannot be decoded.
    usize::try_from(index_size).map_err(|_| Error::Backend(BackendError::MemError))
}

/// Decode the Index field `index_buf` when the Indexes decoded before it already use
/// `memused` bytes of `memlimit`.
///
/// Like liblzma's file info decoder, the limit applies to all the Indexes together, and the
/// memory needed is reported for all of them.
fn decode_index(index_buf: &[u8], memlimit: u64, memused: u64) -> Result<Index> {
    // The subtraction cannot saturate: the Indexes decoded so far fitted in the limit
    // separately, and combining them never uses more memory than they did.
    let mut required = memlimit.saturating_sub(memused);
    Index::decode_xz_index_field(index_buf, &mut required).map_err(|err| match err {
        BackendError::MemLimitError => Error::MemlimitExceeded {
            required: memused.saturating_add(required),
            limit: memlimit,
        },
        // The Index field is decoded from a buffer of its exact size, so needing more input
        // means that it is corrupt.
        BackendError::BufError => corrupt(),
        err => hide_format_error(err),
    })
}

/// Parse a single XZ Stream by reading the Stream Footer, Index field, and Stream Header.
///
/// `memused` is the memory used by the Indexes of the Streams that follow it, which counts
/// towards `memlimit` as well.
///
/// Returns the decoded [`Index`] and the Stream start offset.
fn parse_stream_from_end<R: Read + Seek>(
    reader: &mut R,
    footer_end: u64,
    memlimit: u64,
    memused: u64,
) -> Result<(Index, u64)> {
    if footer_end < MIN_STREAM_SIZE {
        return Err(corrupt());
    }

    let footer_start = footer_end - STREAM_HEADER_SIZE_U64;
    let footer = read_stream_footer_at(reader, footer_start)?;

    let footer_flags = StreamFlags::decode_footer(&footer).map_err(hide_format_error)?;
    let Some(index_size_u64) = footer_flags.backward_size else {
        return Err(corrupt());
    };

    let index_len = checked_index_len(index_size_u64)?;

    let index_end = footer_start;
    if index_end < index_size_u64 {
        return Err(corrupt());
    }
    let index_start = index_end - index_size_u64;

    let mut index_buf = vec![0u8; index_len];
    read_exact_at(reader, index_start, &mut index_buf)?;

    let mut index = decode_index(&index_buf, memlimit, memused)?;
    index
        .set_stream_flags_from_footer(&footer)
        .map_err(hide_format_error)?;

    let stream_size = index.stream_size();
    if stream_size < MIN_STREAM_SIZE || stream_size > footer_end {
        return Err(corrupt());
    }

    let stream_start = footer_end - stream_size;
    let header = read_stream_header_at(reader, stream_start)?;
    StreamFlags::compare_header_footer(&header, &footer).map_err(hide_format_error)?;

    Ok((index, stream_start))
}

/// Extracts file information from an XZ file.
///
/// This function reads the XZ file index without decompressing the actual data,
/// providing metadata about streams, blocks, sizes, and compression ratios.
///
/// # Parameters
///
/// * `reader` - A readable and seekable input containing the XZ file
/// * `memlimit` - Optional memory limit for the decoder (defaults to `u64::MAX`)
///
/// # Returns
///
/// Returns [`FileInfo`] containing detailed metadata about the XZ file.
///
/// # Errors
///
/// Errors are reported like liblzma's file info decoder reports them:
///
/// - [`Error::Backend`] with [`BackendError::FormatError`] if the file doesn't begin with
///   the Magic Bytes of an XZ Stream Header
/// - [`Error::Backend`] with [`BackendError::DataError`] if the file is corrupt, or with
///   [`BackendError::BufError`] if it ends earlier than its structure says
/// - [`Error::MemlimitExceeded`] if the Indexes of all Streams together need more memory
///   than `memlimit`
/// - [`Error::Read`] if reading fails, or [`Error::Io`] if seeking fails
pub fn extract_file_info<R: Read + Seek>(
    reader: &mut R,
    memlimit: Option<NonZeroU64>,
) -> Result<FileInfo> {
    let file_size = reader.seek(SeekFrom::End(0))?;

    // Like liblzma, the Stream Header at the beginning of the file is checked first, so that
    // only a file whose Magic Bytes don't match is reported as having an unknown format.
    if file_size < STREAM_HEADER_SIZE_U64 {
        return Err(Error::Backend(BackendError::FormatError));
    }
    StreamFlags::decode_header(&read_stream_header_at(reader, 0)?).map_err(Error::Backend)?;
    if !file_size.is_multiple_of(STREAM_PADDING_ALIGNMENT_BYTES) {
        return Err(corrupt());
    }

    let memlimit_value = memlimit.map_or(u64::MAX, std::num::NonZero::get);

    // Parse concatenated Streams from the end of the file.
    let mut pos = file_size;
    let mut combined: Option<Index> = None;

    while pos > 0 {
        // Stream Padding consists of 0x00 bytes and its size is a multiple of four bytes.
        let (footer_end, padding) = consume_stream_padding(reader, pos)?;

        let memused = combined.as_ref().map_or(0, Index::memused);
        let (mut index, stream_start) =
            parse_stream_from_end(reader, footer_end, memlimit_value, memused)?;
        index.set_stream_padding(padding).map_err(Error::Backend)?;

        // Like upstream, the Streams parsed so far are appended to the Index of the earlier
        // Stream. `lzma_index_cat()` moves the Streams of its destination into the source,
        // so growing the combined Index as the destination would be quadratic.
        if let Some(later) = combined.take() {
            index.append(later).map_err(Error::Backend)?;
        }
        combined = Some(index);
        pos = stream_start;
    }

    // The file is not empty, so at least one Stream has been parsed.
    Ok(FileInfo {
        index: combined.ok_or_else(corrupt)?,
        file_size,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use lzma_safe::{Action, Stream};

    use crate::ratio;

    use super::*;

    /// Test that a `FileInfo` can be sent to another thread.
    #[test]
    fn file_info_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<FileInfo>();
    }

    /// Test basic file info extraction.
    #[test]
    fn test_extract_file_info_basic() {
        use lzma_safe::encoder::options::{Compression, IntegrityCheck};

        // Create test data
        let test_data = b"The quick brown fox jumps over the lazy dog".repeat(10);

        // Compress it
        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level6, IntegrityCheck::Crc64)
            .unwrap();

        let mut compressed = vec![0u8; test_data.len() * 2];
        let (_, written) = encoder
            .process(&test_data, &mut compressed, Action::Run)
            .unwrap();
        let mut total = written;
        let (_, finish) = encoder
            .process(&[], &mut compressed[total..], Action::Finish)
            .unwrap();
        total += finish;
        compressed.truncate(total);

        // Extract file info
        let mut cursor = Cursor::new(compressed);
        let info = extract_file_info(&mut cursor, None).unwrap();

        assert!(info.stream_count() > 0);
        assert!(info.block_count() > 0);
        assert!(info.file_size() > 0);
        assert_eq!(info.uncompressed_size(), test_data.len() as u64);
    }

    /// Test extraction with large data to verify buffer handling.
    #[test]
    fn test_extract_file_info_large_data() {
        use lzma_safe::encoder::options::{Compression, IntegrityCheck};

        // Create large test data (10 MB)
        let test_data = vec![b'x'; 10 * 1024 * 1024];

        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level3, IntegrityCheck::Sha256)
            .unwrap();

        let mut compressed = Vec::new();
        let mut temp_buffer = vec![0u8; 64 * 1024];

        let mut offset = 0;
        while offset < test_data.len() {
            let chunk_size = (test_data.len() - offset).min(8192);
            let (consumed, written) = encoder
                .process(
                    &test_data[offset..offset + chunk_size],
                    &mut temp_buffer,
                    Action::Run,
                )
                .unwrap();
            compressed.extend_from_slice(&temp_buffer[..written]);
            offset += consumed;
        }

        loop {
            let (_, written) = encoder
                .process(&[], &mut temp_buffer, Action::Finish)
                .unwrap();
            compressed.extend_from_slice(&temp_buffer[..written]);
            if encoder.is_finished() {
                break;
            }
        }

        let mut cursor = Cursor::new(&compressed);
        let info = extract_file_info(&mut cursor, None).unwrap();

        assert_eq!(info.uncompressed_size(), test_data.len() as u64);
        assert!(info.file_size() < test_data.len() as u64);
        assert!(ratio(info.file_size(), info.uncompressed_size()) < 100.0);
        assert_eq!(info.stream_count(), 1);
    }

    /// Test extraction with empty data.
    #[test]
    fn test_extract_file_info_empty() {
        use lzma_safe::encoder::options::{Compression, IntegrityCheck};

        let test_data = b"";

        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level6, IntegrityCheck::Crc32)
            .unwrap();

        let mut compressed = vec![0u8; 1024];
        let (_, written) = encoder
            .process(test_data, &mut compressed, Action::Finish)
            .unwrap();
        compressed.truncate(written);

        let mut cursor = Cursor::new(compressed);
        let info = extract_file_info(&mut cursor, None).unwrap();

        assert_eq!(info.uncompressed_size(), 0);
        assert!(info.file_size() > 0);
    }

    /// Test stream and block metadata extraction.
    #[test]
    fn test_extract_file_info_streams_and_blocks() {
        use lzma_safe::encoder::options::{Compression, IntegrityCheck};

        let test_data = b"Hello, World!".repeat(100);

        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level6, IntegrityCheck::Crc64)
            .unwrap();

        let mut compressed = vec![0u8; test_data.len() * 2];
        let (_, written) = encoder
            .process(&test_data, &mut compressed, Action::Run)
            .unwrap();
        let mut total = written;
        let (_, finish) = encoder
            .process(&[], &mut compressed[total..], Action::Finish)
            .unwrap();
        total += finish;
        compressed.truncate(total);

        let mut cursor = Cursor::new(compressed);
        let info = extract_file_info(&mut cursor, None).unwrap();

        // Check streams
        let streams = info.streams();
        assert!(!streams.is_empty());
        for stream in &streams {
            assert!(stream.number > 0);
            assert!(stream.uncompressed_size > 0);
            assert!(stream.compressed_size > 0);
        }

        // Check blocks
        let blocks = info.blocks();
        assert!(!blocks.is_empty());
        for block in &blocks {
            assert!(block.number_in_file > 0);
            assert!(block.uncompressed_size > 0);
            assert!(block.total_size > 0);
        }
    }

    /// Test compression ratio calculation.
    #[test]
    fn test_extract_file_info_compression_ratio() {
        use lzma_safe::encoder::options::{Compression, IntegrityCheck};

        // Highly compressible data
        let test_data = b"aaaaaaaaaa".repeat(1000);

        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level9, IntegrityCheck::Crc64)
            .unwrap();

        let mut compressed = vec![0u8; test_data.len() * 2];
        let (_, written) = encoder
            .process(&test_data, &mut compressed, Action::Run)
            .unwrap();
        let mut total = written;
        let (_, finish) = encoder
            .process(&[], &mut compressed[total..], Action::Finish)
            .unwrap();
        total += finish;
        compressed.truncate(total);

        let mut cursor = Cursor::new(compressed);
        let info = extract_file_info(&mut cursor, None).unwrap();

        // Highly compressible data should have good ratio
        assert!(ratio(info.file_size(), info.uncompressed_size()) < 10.0);
        assert_eq!(info.uncompressed_size(), test_data.len() as u64);
    }

    /// Test with different compression levels.
    #[test]
    fn test_extract_file_info_different_levels() {
        use lzma_safe::encoder::options::{Compression, IntegrityCheck};

        let test_data = b"The quick brown fox jumps over the lazy dog".repeat(20);

        for level in [
            Compression::Level0,
            Compression::Level3,
            Compression::Level6,
            Compression::Level9,
        ] {
            let mut encoder = Stream::default()
                .easy_encoder(level, IntegrityCheck::Crc64)
                .unwrap();

            let mut compressed = vec![0u8; test_data.len() * 2];
            let (_, written) = encoder
                .process(&test_data, &mut compressed, Action::Run)
                .unwrap();
            let mut total = written;
            let (_, finish) = encoder
                .process(&[], &mut compressed[total..], Action::Finish)
                .unwrap();
            total += finish;
            compressed.truncate(total);

            let mut cursor = Cursor::new(compressed);
            let info = extract_file_info(&mut cursor, None).unwrap();

            assert_eq!(info.uncompressed_size(), test_data.len() as u64);
            assert!(info.file_size() > 0);
            assert!(info.stream_count() > 0);
        }
    }

    /// Test with different integrity checks.
    #[test]
    fn test_extract_file_info_integrity_checks() {
        use lzma_safe::encoder::options::{Compression, IntegrityCheck};

        let test_data = b"Test data for integrity checks".repeat(10);

        for check in [
            IntegrityCheck::Crc32,
            IntegrityCheck::Crc64,
            IntegrityCheck::Sha256,
        ] {
            let mut encoder = Stream::default()
                .easy_encoder(Compression::Level6, check)
                .unwrap();

            let mut compressed = vec![0u8; test_data.len() * 2];
            let (_, written) = encoder
                .process(&test_data, &mut compressed, Action::Run)
                .unwrap();
            let mut total = written;
            let (_, finish) = encoder
                .process(&[], &mut compressed[total..], Action::Finish)
                .unwrap();
            total += finish;
            compressed.truncate(total);

            let mut cursor = Cursor::new(compressed);
            let info = extract_file_info(&mut cursor, None).unwrap();

            assert_eq!(info.uncompressed_size(), test_data.len() as u64);
            assert!(info.checks() != 0);
        }
    }

    /// Test block and stream ratio calculations.
    #[test]
    fn test_block_and_stream_ratios() {
        use lzma_safe::encoder::options::{Compression, IntegrityCheck};

        let test_data = b"Sample data ".repeat(50);

        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level6, IntegrityCheck::Crc64)
            .unwrap();

        let mut compressed = vec![0u8; test_data.len() * 2];
        let (_, written) = encoder
            .process(&test_data, &mut compressed, Action::Run)
            .unwrap();
        let mut total = written;
        let (_, finish) = encoder
            .process(&[], &mut compressed[total..], Action::Finish)
            .unwrap();
        total += finish;
        compressed.truncate(total);

        let mut cursor = Cursor::new(compressed);
        let info = extract_file_info(&mut cursor, None).unwrap();

        // Check stream ratios
        for stream in info.streams() {
            let ratio = ratio(stream.compressed_size, stream.uncompressed_size);
            assert!(ratio > 0.0);
            assert!(ratio < 100.0);
        }

        // Check block ratios
        for block in info.blocks() {
            let ratio = ratio(block.total_size, block.uncompressed_size);
            assert!(ratio > 0.0);
        }
    }

    /// Compresses `data` into a single XZ Stream with the default options.
    fn compress_to_xz(data: &[u8]) -> Vec<u8> {
        let mut compressed = Vec::new();
        crate::pipeline::compress(
            data,
            &mut compressed,
            &crate::options::CompressionOptions::default(),
        )
        .unwrap();
        compressed
    }

    /// Test that errors are classified like liblzma's file info decoder does: only a file that
    /// doesn't begin with the Magic Bytes has an unrecognized format, and any other problem in
    /// its structure means that it is corrupt.
    #[test]
    fn test_extract_file_info_errors_match_liblzma() {
        let compressed = compress_to_xz(b"The quick brown fox jumps over the lazy dog");
        let mut padded_unaligned = compressed.clone();
        padded_unaligned.extend_from_slice(&[0; 3]);
        let mut trailing_garbage = compressed.clone();
        trailing_garbage.extend_from_slice(b"garbage!");
        let mut corrupt_index = compressed.clone();
        let index_byte = compressed.len() - STREAM_HEADER_SIZE - 2;
        corrupt_index[index_byte] ^= 0xFF;

        let cases: [(&str, Vec<u8>, BackendError); 8] = [
            ("empty", Vec::new(), BackendError::FormatError),
            (
                "shorter than a header",
                b"short".to_vec(),
                BackendError::FormatError,
            ),
            ("text", vec![b'x'; 64], BackendError::FormatError),
            (
                "header only",
                compressed[..STREAM_HEADER_SIZE].to_vec(),
                BackendError::DataError,
            ),
            (
                "truncated",
                compressed[..compressed.len() - 4].to_vec(),
                BackendError::DataError,
            ),
            (
                "unaligned padding",
                padded_unaligned,
                BackendError::DataError,
            ),
            (
                "trailing garbage",
                trailing_garbage,
                BackendError::DataError,
            ),
            ("corrupt index", corrupt_index, BackendError::DataError),
        ];
        for (name, data, expected) in cases {
            let result = extract_file_info(&mut Cursor::new(data), None);
            assert!(
                matches!(&result, Err(Error::Backend(err)) if *err == expected),
                "{name}: {:?}",
                result.err()
            );
        }
    }

    /// Test that an Index that needs more memory than the limit reports the memory needed.
    #[test]
    fn test_extract_file_info_memlimit() {
        let compressed = compress_to_xz(b"The quick brown fox jumps over the lazy dog");

        let result = extract_file_info(&mut Cursor::new(compressed), NonZeroU64::new(1));

        assert!(
            matches!(result, Err(Error::MemlimitExceeded { required, limit: 1 }) if required > 1),
            "{:?}",
            result.err()
        );
    }

    /// Test that the memory usage limit applies to the Indexes of all Streams together, like
    /// in liblzma's file info decoder, rather than to each of them separately.
    #[test]
    fn test_extract_file_info_memlimit_of_all_streams() {
        const STREAMS: usize = 100;

        let stream = compress_to_xz(b"a");
        let one = extract_file_info(&mut Cursor::new(&stream), None).unwrap();
        let file = stream.repeat(STREAMS);
        let all = extract_file_info(&mut Cursor::new(&file), None).unwrap();
        let one_memused = one.index.memused();
        let two = extract_file_info(&mut Cursor::new(stream.repeat(2)), None).unwrap();
        let two_memused = two.index.memused();
        let all_memused = all.index.memused();
        assert!(all_memused > 2 * one_memused);

        // Each Index fits in this limit, and so do the last two together, but adding the
        // third one doesn't. The memory needed is that of the two combined Indexes plus the
        // third Index, as liblzma reports it.
        let limit = 2 * one_memused;
        assert!(two_memused + one_memused > limit);
        let result = extract_file_info(&mut Cursor::new(&file), NonZeroU64::new(limit));
        assert!(
            matches!(
                result,
                Err(Error::MemlimitExceeded { required, limit: l })
                    if l == limit && required == two_memused + one_memused
            ),
            "{:?}",
            result.err()
        );

        // The Indexes decoded so far never use more than the combined Index of the file.
        let limit = NonZeroU64::new(all_memused + one_memused);
        let info = extract_file_info(&mut Cursor::new(&file), limit).unwrap();
        assert_eq!(info.stream_count(), STREAMS as u64);
    }

    /// Test that the Indexes of many concatenated Streams are combined in linear time and in
    /// file order. Combining them in the wrong order takes minutes for this many Streams.
    #[test]
    fn test_extract_file_info_many_streams() {
        const STREAMS: u64 = 50_000;

        let stream = compress_to_xz(b"");
        let stream_size = stream.len() as u64;
        let file = stream.repeat(STREAMS as usize);

        let start = std::time::Instant::now();
        let info = extract_file_info(&mut Cursor::new(file), None).unwrap();
        let elapsed = start.elapsed();

        assert!(
            elapsed < std::time::Duration::from_secs(20),
            "took {elapsed:?}"
        );
        assert_eq!(info.stream_count(), STREAMS);
        assert_eq!(info.file_size(), STREAMS * stream_size);
        for (i, stream) in (0..).zip(info.streams()) {
            assert_eq!(stream.number, i + 1);
            assert_eq!(stream.compressed_offset, i * stream_size);
        }
    }

    /// Test that failing to read the file is reported as a read error.
    #[test]
    fn test_extract_file_info_read_error() {
        /// A seekable reader whose reads fail.
        struct FailingReader;

        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("read failed"))
            }
        }

        impl Seek for FailingReader {
            fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
                Ok(64)
            }
        }

        let result = extract_file_info(&mut FailingReader, None);

        assert!(matches!(result, Err(Error::Read(_))), "{:?}", result.err());
    }

    /// Compresses `data` into a single XZ Stream with the integrity check `check`.
    fn compress_with_check(
        data: &[u8],
        check: lzma_safe::encoder::options::IntegrityCheck,
    ) -> Vec<u8> {
        let mut compressed = Vec::new();
        crate::pipeline::compress(
            data,
            &mut compressed,
            &crate::options::CompressionOptions::default().with_check(check),
        )
        .unwrap();
        compressed
    }

    /// Test that each block knows its stream and the integrity check used in it, and that
    /// the details of each block are read from the file.
    #[test]
    fn test_read_block_details() {
        use lzma_safe::encoder::options::IntegrityCheck;

        let mut file = compress_with_check(b"first stream", IntegrityCheck::Crc32);
        file.extend(compress_with_check(
            b"second stream",
            IntegrityCheck::Sha256,
        ));
        let mut cursor = Cursor::new(file);
        let info = extract_file_info(&mut cursor, None).unwrap();

        let streams = info.streams();
        assert_eq!(
            streams
                .iter()
                .map(|stream| (stream.check_id, stream.check_size))
                .collect::<Vec<_>>(),
            [(1, 4), (10, 32)]
        );

        let blocks = info.blocks();
        assert_eq!(
            blocks
                .iter()
                .map(|block| (block.stream_number, block.check_id))
                .collect::<Vec<_>>(),
            [(1, 1), (2, 10)]
        );

        for (block, check_size) in blocks.iter().zip([4, 32]) {
            let details = read_block_details(&mut cursor, block).unwrap();
            assert_eq!(
                details.header.compressed_size,
                block.unpadded_size - u64::from(details.header.header_size) - check_size
            );
            assert!(details.header.filter_chain.starts_with("--lzma2=dict="));
            assert_eq!(details.check.len() as u64, check_size);
        }
    }

    /// Test that a corrupt Block Header is reported like liblzma reports corrupt data.
    #[test]
    fn test_read_block_details_corrupt_header() {
        let mut file = compress_to_xz(b"The quick brown fox jumps over the lazy dog");
        let info = extract_file_info(&mut Cursor::new(&file), None).unwrap();
        let block = info.blocks().remove(0);
        // Flip a bit of the CRC32 of the Block Header, which ends with it.
        let header_end = usize::try_from(block.compressed_file_offset).unwrap()
            + (usize::from(file[STREAM_HEADER_SIZE]) + 1) * 4;
        file[header_end - 1] ^= 1;

        let result = read_block_details(&mut Cursor::new(file), &block);

        assert!(
            matches!(result, Err(Error::Backend(BackendError::DataError))),
            "{:?}",
            result.err()
        );
    }
}
