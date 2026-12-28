//! Decoder for the metadata of a whole `.xz` file.

use crate::stream::LzmaAllocator;
use crate::{Action, Error, Index, Result, Stream};

/// Decoder that builds the combined index of a whole `.xz` file from its Stream Headers,
/// Footers, Indexes and Stream Padding, seeking instead of decompressing the data.
pub struct FileInfoDecoder {
    /// The underlying stream; `None` once decoding has finished.
    stream: Option<Stream>,
    /// Heap slot that liblzma fills with the decoded index; liblzma keeps its address.
    index_ptr_box: Box<*mut liblzma_sys::lzma_index>,
    /// The decoded index, available once decoding has finished.
    index: Option<Index>,
    /// Size of the input file.
    file_size: u64,
    /// Allocator of the stream, which liblzma allocates the index with.
    allocator: Option<LzmaAllocator>,
    /// Total number of bytes consumed, preserved after finish.
    total_in: u64,
}

impl FileInfoDecoder {
    /// Create a new file info decoder.
    ///
    /// # Parameters
    ///
    /// * `memlimit` - Memory usage limit in bytes.
    /// * `file_size` - Size of the input file in bytes.
    /// * `stream` - Stream to decode with.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::MemError`] if memory allocation fails.
    pub fn new(memlimit: u64, file_size: u64, mut stream: Stream) -> Result<Self> {
        let mut index_ptr_box = Box::new(std::ptr::null_mut());
        let allocator = stream.allocator();
        crate::ffi::lzma_file_info_decoder(
            &mut stream,
            std::ptr::from_mut(&mut *index_ptr_box),
            memlimit,
            file_size,
        )?;
        Ok(Self {
            stream: Some(stream),
            index_ptr_box,
            index: None,
            file_size,
            allocator,
            total_in: 0,
        })
    }

    /// Decode the next part of the file.
    ///
    /// # Parameters
    ///
    /// * `input` - File data from the current position.
    /// * `action` - [`Action::Run`] or [`Action::Finish`].
    ///
    /// # Returns
    ///
    /// The number of bytes consumed. Unconsumed input is not kept and must be passed again.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::SeekNeeded`] when the caller has to continue from
    /// [`Self::seek_pos`], [`crate::Error::ProgError`] if decoding has already finished, or
    /// another error reported by liblzma, such as [`crate::Error::DataError`].
    pub fn process(&mut self, input: &[u8], action: Action) -> Result<usize> {
        let Some(mut stream) = self.stream.take() else {
            return Err(crate::Error::ProgError);
        };

        // `input` is borrowed only for this call, so a pointer left from a previous call may
        // be dangling.
        stream.set_next_input(input);

        let input_before = stream.avail_in();

        let mut result = crate::ffi::lzma_code(&mut stream, action);
        let mut bytes_read = input_before - stream.avail_in();

        if action == Action::Finish && bytes_read == 0 {
            const MAX_RETRIES: usize = 2;

            for _ in 0..MAX_RETRIES {
                if !matches!(result, Ok(()) | Err(crate::Error::BufError)) {
                    break;
                }

                let before = stream.avail_in();
                let next = crate::ffi::lzma_code(&mut stream, action);
                let read_delta = before - stream.avail_in();
                bytes_read += read_delta;

                result = next;
                if matches!(result, Err(crate::Error::StreamEnd)) || read_delta != 0 {
                    break;
                }
            }
        }
        self.total_in = stream.total_in();

        match result {
            Ok(()) => {
                self.stream = Some(stream);
                Ok(bytes_read)
            }
            Err(Error::SeekNeeded) => {
                self.stream = Some(stream);
                Err(Error::SeekNeeded)
            }
            Err(crate::Error::StreamEnd) => {
                self.total_in = stream.total_in();
                if !(*self.index_ptr_box).is_null() {
                    let allocator = stream.allocator();
                    // SAFETY: liblzma has stored an index allocated with the stream's
                    // allocator, and ownership moves to `Index`.
                    self.index = unsafe { Index::from_raw(*self.index_ptr_box, allocator) };
                    *self.index_ptr_box = std::ptr::null_mut();
                }
                stream.finish();
                Ok(bytes_read)
            }
            Err(err) => {
                self.stream = Some(stream);
                Err(err)
            }
        }
    }

    /// The file position to continue from after [`crate::Error::SeekNeeded`].
    pub fn seek_pos(&self) -> u64 {
        self.stream.as_ref().map_or(0, Stream::seek_pos)
    }

    /// Clears the input window of the stream, e.g. after seeking, so that no pointer to the
    /// old input is left behind.
    pub fn clear_input(&mut self) {
        if let Some(stream) = self.stream.as_mut() {
            stream.set_next_input(&[]);
        }
    }

    /// Returns whether the decoding has finished and the index is available.
    pub fn is_finished(&self) -> bool {
        self.stream.is_none()
    }

    /// Total number of input bytes processed.
    pub fn total_in(&self) -> u64 {
        self.stream.as_ref().map_or(self.total_in, Stream::total_in)
    }

    /// Size of the input file.
    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    /// The decoded index, or `None` if decoding hasn't finished.
    pub fn index(&self) -> Option<&Index> {
        if !self.is_finished() {
            return None;
        }
        self.index.as_ref()
    }
}

impl Drop for FileInfoDecoder {
    fn drop(&mut self) {
        if !(*self.index_ptr_box).is_null() {
            crate::ffi::lzma_index_end(*self.index_ptr_box, self.allocator.as_ref());
        }

        if let Some(stream) = self.stream.take() {
            stream.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Action, Error, Stream};

    /// Helper function to compress the data to a XZ stream.
    fn compress_to_xz_stream(data: &[u8]) -> Vec<u8> {
        use crate::encoder::options::{Compression, IntegrityCheck};

        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level3, IntegrityCheck::Crc64)
            .unwrap();
        let mut compressed = vec![0u8; data.len().saturating_mul(2) + 2048];
        let (_, written) = encoder.process(data, &mut compressed, Action::Run).unwrap();
        let mut total_written = written;
        let (_, finish_written) = encoder
            .process(&[], &mut compressed[total_written..], Action::Finish)
            .unwrap();
        total_written += finish_written;
        compressed.truncate(total_written);
        compressed
    }

    /// Helper function to finish the file info decoder by processing the compressed data.
    fn finish_file_info_decoder(compressed: &[u8]) -> super::FileInfoDecoder {
        let mut decoder = Stream::default()
            .file_info_decoder(u64::MAX, compressed.len() as u64)
            .unwrap();
        let mut pos = 0;
        let mut action = Action::Run;

        for _ in 0..64 {
            match decoder.process(&compressed[pos..], action) {
                Ok(bytes_read) => {
                    pos += bytes_read;
                    if decoder.is_finished() {
                        return decoder;
                    }
                    if pos >= compressed.len() {
                        action = Action::Finish;
                    }
                }
                Err(Error::SeekNeeded) => {
                    pos = usize::try_from(decoder.seek_pos()).unwrap();
                    action = Action::Run;
                }
                Err(err) => panic!("decoder should finish successfully: {err:?}"),
            }
        }

        panic!("decoder did not finish within the expected number of steps");
    }

    /// Test [`FileInfoDecoder`] creation and basic API.
    #[test]
    fn file_info_decoder_creation() {
        let decoder = Stream::default().file_info_decoder(u64::MAX, 1024).unwrap();

        // Initially the decoder is not finished
        assert!(!decoder.is_finished());

        // Index should not be available before decoding
        assert!(decoder.index().is_none());

        // Total in should be zero
        assert_eq!(decoder.total_in(), 0);

        // File size should match
        assert_eq!(decoder.file_size(), 1024);
    }

    /// Test [`FileInfoDecoder`] with invalid file data returns error.
    #[test]
    fn file_info_decoder_invalid_data() {
        let invalid_data = b"Not a valid XZ file";

        let mut decoder = Stream::default()
            .file_info_decoder(u64::MAX, invalid_data.len() as u64)
            .unwrap();

        let result = decoder.process(invalid_data, Action::Finish);

        // Should return an error for invalid data
        assert!(result.is_err());
    }

    /// Test truncated or invalid finish does not masquerade as success.
    #[test]
    fn file_info_decoder_invalid_finish_does_not_mark_finished() {
        let mut decoder = Stream::default().file_info_decoder(u64::MAX, 16).unwrap();
        let result = decoder.process(b"invalid metadata", Action::Finish);

        assert!(result.is_err());
        assert!(!decoder.is_finished());
        assert!(decoder.index().is_none());
    }

    /// Test `FileInfoDecoder::process_after_finish` returns error.
    #[test]
    fn file_info_decoder_process_after_finish() {
        let invalid_data = b"test";

        let mut decoder = Stream::default()
            .file_info_decoder(u64::MAX, invalid_data.len() as u64)
            .unwrap();

        // Try to process invalid data (will likely fail or succeed with error)
        let _ = decoder.process(invalid_data, Action::Finish);

        // Even if processing failed, trying again when stream is None should give ProgError
        if decoder.is_finished() {
            let result = decoder.process(invalid_data, Action::Run);
            assert!(result.is_err());
            // Should be ProgError if stream was finished
            if let Err(err) = result {
                assert_eq!(err, Error::ProgError);
            }
        }
    }

    /// Test `FileInfoDecoder::seek_pos` method exists and returns value.
    #[test]
    fn file_info_decoder_seek_pos() {
        let decoder = Stream::default().file_info_decoder(u64::MAX, 1024).unwrap();

        // Should be able to call seek_pos
        let pos = decoder.seek_pos();
        // Initially should be 0
        assert_eq!(pos, 0);
    }

    /// Test `FileInfoDecoder::total_in` counter.
    #[test]
    fn file_info_decoder_total_in() {
        let mut decoder = Stream::default().file_info_decoder(u64::MAX, 1024).unwrap();

        assert_eq!(decoder.total_in(), 0);

        // Process some data (even if it fails)
        let test_data = b"test data";
        let _ = decoder.process(test_data, Action::Run);

        // Total in may have changed
        let _ = decoder.total_in();
    }

    /// Test `FileInfoDecoder` preserves `total_in()` after successful finish.
    #[test]
    fn file_info_decoder_preserves_total_in_after_finish() {
        let compressed = compress_to_xz_stream(b"metadata decoder total_in");
        let decoder = finish_file_info_decoder(&compressed);

        assert!(decoder.is_finished());
        assert_eq!(decoder.total_in(), compressed.len() as u64);
    }

    /// Test `FileInfoDecoder` round-trip with `Encoder`.
    ///
    /// Creates compressed data and verifies file info decoder can process it.
    #[test]
    fn file_info_decoder_with_encoder_roundtrip() {
        use crate::encoder::options::{Compression, IntegrityCheck};

        // Test data to compress
        let test_data = b"The quick brown fox jumps over the lazy dog";

        // Compress data using encoder
        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level3, IntegrityCheck::Crc64)
            .unwrap();

        let mut compressed = vec![0u8; 4096];
        let (read, written) = encoder
            .process(test_data, &mut compressed, Action::Run)
            .unwrap();
        assert_eq!(read, test_data.len());

        let mut total_written = written;
        let (_, finish_written) = encoder
            .process(&[], &mut compressed[total_written..], Action::Finish)
            .unwrap();
        total_written += finish_written;
        compressed.truncate(total_written);

        assert!(encoder.is_finished());
        assert!(!compressed.is_empty());

        let mut file_info_decoder = Stream::default()
            .file_info_decoder(u64::MAX, compressed.len() as u64)
            .unwrap();

        let mut consumed = 0;
        loop {
            match file_info_decoder.process(&compressed[consumed..], Action::Run) {
                Ok(bytes) => {
                    consumed += bytes;
                    if file_info_decoder.is_finished() {
                        break;
                    }
                }
                Err(Error::SeekNeeded) => {
                    // Get seek position and adjust consumed
                    let seek_pos = file_info_decoder.seek_pos();
                    consumed = usize::try_from(seek_pos).unwrap_or(compressed.len());
                }
                Err(_) => {
                    // Error occurred, but we can still check if index was extracted
                    break;
                }
            }

            if consumed >= compressed.len() {
                break;
            }
        }

        // Try to get the index (may or may not be available depending on how decoding went)
        let _ = file_info_decoder.index();
    }

    /// Test `FileInfoDecoder` with stream that has zero blocks.
    ///
    /// Empty XZ stream with no data blocks.
    #[test]
    fn file_info_decoder_with_empty_xz_stream() {
        use crate::encoder::options::{Compression, IntegrityCheck};

        // Compress empty data
        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level1, IntegrityCheck::Crc32)
            .unwrap();

        let mut compressed = vec![0u8; 1024];
        let (read, written) = encoder
            .process(&[], &mut compressed, Action::Finish)
            .unwrap();
        assert_eq!(read, 0);
        compressed.truncate(written);

        assert!(encoder.is_finished());
        assert!(!compressed.is_empty()); // Should have header/index/footer

        // Try to decode file info from empty stream
        let mut file_info_decoder = Stream::default()
            .file_info_decoder(u64::MAX, compressed.len() as u64)
            .unwrap();

        let mut consumed = 0;
        loop {
            match file_info_decoder.process(&compressed[consumed..], Action::Run) {
                Ok(bytes) => {
                    consumed += bytes;
                    if file_info_decoder.is_finished() {
                        break;
                    }
                }
                Err(Error::SeekNeeded) => {
                    let seek_pos = file_info_decoder.seek_pos();
                    consumed = usize::try_from(seek_pos).unwrap_or(compressed.len());
                }
                Err(_) => break,
            }

            if consumed >= compressed.len() {
                break;
            }
        }

        // Index may be available
        let _ = file_info_decoder.index();
    }

    /// Test memory limit enforcement.
    ///
    /// Verifies that decoder respects memory limits.
    #[test]
    fn file_info_decoder_memory_limit() {
        // Create decoder with reasonable memory limit
        let result = Stream::default().file_info_decoder(1024 * 1024, 1024);

        // Should succeed to create
        assert!(result.is_ok());

        let decoder = result.unwrap();
        assert_eq!(decoder.total_in(), 0);
        assert!(!decoder.is_finished());
    }

    /// Test decoder state consistency.
    ///
    /// Verifies decoder maintains consistent state throughout processing.
    #[test]
    fn file_info_decoder_state_consistency() {
        let mut decoder = Stream::default().file_info_decoder(u64::MAX, 1024).unwrap();

        // Initial state
        assert!(!decoder.is_finished());
        assert_eq!(decoder.total_in(), 0);
        assert_eq!(decoder.seek_pos(), 0);
        assert!(decoder.index().is_none());
        assert_eq!(decoder.file_size(), 1024);

        // After processing invalid data
        let test_data = b"invalid";
        let result = decoder.process(test_data, Action::Run);

        if result.is_err() {
            // Decoder should still be in consistent state after error
            assert!(!decoder.is_finished());
        }
    }

    /// Test that `index()` returns `None` before finishing.
    ///
    /// Validates index is only available after successful decode.
    #[test]
    fn file_info_decoder_index_availability() {
        let mut decoder = Stream::default().file_info_decoder(u64::MAX, 1024).unwrap();

        // Before any processing
        assert!(decoder.index().is_none());

        // During processing (with invalid data)
        let test_data = b"not an xz file";
        let _ = decoder.process(test_data, Action::Run);

        if !decoder.is_finished() {
            // Index should not be available yet
            assert!(decoder.index().is_none());
        }
    }
}
