//! Safe RAII wrappers around `lzma_index` and iterators over its contents.

use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ptr::NonNull;

use crate::encoder::options::IntegrityCheck;
use crate::ffi;
use crate::stream::LzmaAllocator;
use crate::{Error, Result};

/// Owned handle to a liblzma `lzma_index`.
///
/// The index is freed automatically via [`liblzma_sys::lzma_index_end`] when
/// this struct is dropped.
pub struct Index {
    inner: NonNull<liblzma_sys::lzma_index>,
    /// Optional custom allocator, kept alive for the stream's lifetime.
    allocator: Option<LzmaAllocator>,
}

impl Index {
    /// Construct an [`Index`] from a raw pointer returned by liblzma.
    ///
    /// # Safety
    ///
    /// * `ptr` must be a valid pointer obtained from liblzma.
    /// * The caller relinquishes ownership of the pointer to the returned
    ///   `Index` instance.
    /// * If `allocator` is provided, it must be the same allocator that was
    ///   used to create the index.
    pub(crate) unsafe fn from_raw(
        ptr: *mut liblzma_sys::lzma_index,
        allocator: Option<LzmaAllocator>,
    ) -> Option<Self> {
        NonNull::new(ptr).map(|inner| Self { inner, allocator })
    }

    /// Expose the raw pointer for FFI calls that only need shared access.
    pub(crate) fn as_ptr(&self) -> *const liblzma_sys::lzma_index {
        self.inner.as_ptr().cast_const()
    }

    /// Expose the raw pointer for FFI calls that need mutable access.
    pub(crate) fn as_mut_ptr(&mut self) -> *mut liblzma_sys::lzma_index {
        self.inner.as_ptr()
    }

    /// Return the number of streams stored in the index.
    pub fn stream_count(&self) -> u64 {
        ffi::lzma_index_stream_count(self)
    }

    /// Return the number of blocks stored in the index.
    pub fn block_count(&self) -> u64 {
        ffi::lzma_index_block_count(self)
    }

    /// Return the total compressed size tracked by the index.
    pub fn file_size(&self) -> u64 {
        ffi::lzma_index_file_size(self)
    }

    /// Return the total uncompressed size tracked by the index.
    pub fn uncompressed_size(&self) -> u64 {
        ffi::lzma_index_uncompressed_size(self)
    }

    /// Return the total size of the Stream represented by this index.
    pub fn stream_size(&self) -> u64 {
        ffi::lzma_index_stream_size(self)
    }

    /// Return the bitmask of integrity checks seen in the index.
    pub fn checks(&self) -> u32 {
        ffi::lzma_index_checks(self)
    }

    /// Return the approximate amount of memory in bytes that the index uses, as liblzma
    /// accounts for it when checking a memory usage limit.
    pub fn memused(&self) -> u64 {
        ffi::lzma_index_memused(self)
    }

    /// Decode an XZ Index field (as stored in the Stream) into an [`Index`].
    ///
    /// If decoding fails with [`Error::MemLimitError`], `memlimit` is set to the amount of
    /// memory that would have been needed, which is left unchanged otherwise.
    ///
    /// # Errors
    ///
    /// Returns an error if the Index field is corrupted, truncated, or if
    /// decoding exceeds `memlimit`.
    pub fn decode_xz_index_field(index_field: &[u8], memlimit: &mut u64) -> Result<Self> {
        let (index, consumed) = ffi::decode_xz_index_field(memlimit, index_field, None)?;
        if consumed != index_field.len() {
            // The caller should provide exactly the Index field bytes.
            return Err(Error::DataError);
        }
        Ok(index)
    }

    /// Encode this [`Index`] into the raw XZ Index field bytes stored in a Stream.
    ///
    /// # Errors
    ///
    /// Returns an error if liblzma fails to encode the current index.
    pub fn encode_xz_index_field(&self) -> Result<Vec<u8>> {
        ffi::encode_xz_index_field(self)
    }

    /// Set Stream Flags for the last (and typically the only) Stream in this index.
    ///
    /// This is needed for functions like `checks()` to report meaningful values and for
    /// downstream code that needs to know the integrity check type.
    ///
    /// # Errors
    ///
    /// Returns an error if `footer` is not a valid XZ Stream Footer or if liblzma
    /// rejects the decoded flags.
    pub fn set_stream_flags_from_footer(
        &mut self,
        footer: &[u8; crate::stream::HEADER_SIZE],
    ) -> Result<()> {
        let flags = StreamFlags::decode_footer(footer)?;
        ffi::lzma_index_stream_flags(self, &flags)
    }

    /// Set Stream Padding for the last Stream in this index.
    ///
    /// # Errors
    ///
    /// Returns an error if liblzma rejects the padding value for the current index.
    pub fn set_stream_padding(&mut self, padding: u64) -> Result<()> {
        ffi::lzma_index_stream_padding(self, padding)
    }

    /// Append `other` after `self`, concatenating Stream information.
    ///
    /// On success, `other` is consumed and must not be used again.
    ///
    /// # Errors
    ///
    /// Returns an error if liblzma fails to concatenate the indexes (for example due
    /// to invalid index state or memory allocation failure). On error, `other`
    /// remains unchanged and will be dropped normally.
    pub fn append(&mut self, other: Index) -> Result<()> {
        if !allocators_are_compatible(self.allocator.as_ref(), other.allocator.as_ref()) {
            return Err(Error::ProgError);
        }

        // Take a local clone to avoid borrowing `self` immutably while it is mutably borrowed.
        let allocator = self.allocator.clone();
        let mut other = ManuallyDrop::new(other);
        match ffi::lzma_index_cat(self, &mut other, allocator.as_ref()) {
            Ok(()) => {
                // liblzma has taken over (and freed) the source `lzma_index`, so
                // only the allocator handle that `other` still holds is released.
                drop(other.allocator.take());
                Ok(())
            }
            Err(err) => {
                // SAFETY: Concatenation failed, `other` still owns its resources.
                unsafe { ManuallyDrop::drop(&mut other) };
                Err(err)
            }
        }
    }

    /// Create an iterator over items stored in the index.
    ///
    /// By default, iterates in [`IndexIterMode::Any`] mode.
    /// Use [`Index::iter_streams()`] or [`Index::iter_blocks()`] for specific modes.
    pub fn iter(&self) -> IndexIterator<'_> {
        IndexIterator::new(self)
    }

    /// Create an iterator over streams only.
    pub fn iter_streams(&self) -> IndexIterator<'_> {
        IndexIterator::with_mode(self, IndexIterMode::Stream)
    }

    /// Create an iterator over blocks only.
    pub fn iter_blocks(&self) -> IndexIterator<'_> {
        IndexIterator::with_mode(self, IndexIterMode::Block)
    }

    /// Create an iterator over non-empty blocks only.
    pub fn iter_non_empty_blocks(&self) -> IndexIterator<'_> {
        IndexIterator::with_mode(self, IndexIterMode::NonEmptyBlock)
    }
}

/// Check if two allocators are compatible.
///
/// `None` selects liblzma's default allocator, so it is compatible with an
/// explicit [`LzmaAllocator::default()`].
fn allocators_are_compatible(left: Option<&LzmaAllocator>, right: Option<&LzmaAllocator>) -> bool {
    let default = LzmaAllocator::default();
    left.unwrap_or(&default)
        .is_compatible_with(right.unwrap_or(&default))
}

impl Drop for Index {
    fn drop(&mut self) {
        ffi::lzma_index_end(self.inner.as_ptr(), self.allocator.as_ref());
    }
}

// SAFETY: Index exclusively owns its `lzma_index`, which is plain heap data that liblzma
// doesn't tie to the thread that created it, and its allocator, whose Rust allocator is
// `Send + Sync`. Sync is deliberately not implemented: nothing needs shared access to an
// index from several threads.
unsafe impl Send for Index {}

impl<'a> IntoIterator for &'a Index {
    type Item = IndexEntry;
    type IntoIter = IndexIterator<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Entry returned by [`IndexIterator`].
#[derive(Debug, Clone)]
pub enum IndexEntry {
    /// Stream entry with its information.
    Stream(StreamInfo),
    /// Block entry with its information.
    Block(BlockInfo),
}

/// Iterator over streams and blocks stored in an [`Index`].
///
/// In [`IndexIterMode::Any`] mode every Stream is reported before its Blocks:
/// the iterator yields [`IndexEntry::Stream`] followed by one
/// [`IndexEntry::Block`] per Block in that Stream, in order. A Stream without
/// Blocks yields only its [`IndexEntry::Stream`] entry.
pub struct IndexIterator<'a> {
    inner: liblzma_sys::lzma_index_iter,
    mode: IndexIterMode,
    /// Number of the Stream the iterator currently points to, if any.
    stream_number: Option<u64>,
    /// Whether the iterator points to the first Block of a Stream that has
    /// been reported as [`IndexEntry::Stream`] but whose Block has not been
    /// reported yet.
    pending_block: bool,
    _owner: PhantomData<&'a Index>,
}

impl<'a> IndexIterator<'a> {
    fn new(index: &'a Index) -> Self {
        Self::with_mode(index, IndexIterMode::Any)
    }

    /// Create an iterator with a specific iteration mode.
    pub fn with_mode(index: &'a Index, mode: IndexIterMode) -> Self {
        let mut inner = unsafe { std::mem::zeroed::<liblzma_sys::lzma_index_iter>() };
        // SAFETY: The index pointer is valid and owned by the caller.
        ffi::lzma_index_iter_init(&mut inner, index);

        Self {
            inner,
            mode,
            stream_number: None,
            pending_block: false,
            _owner: PhantomData,
        }
    }

    /// Set the iteration mode for this iterator.
    ///
    /// Iteration continues from the current position using the new mode.
    pub fn set_mode(&mut self, mode: IndexIterMode) {
        self.mode = mode;
    }

    /// Information about the current stream entry.
    pub fn stream(&self) -> StreamInfo {
        // SAFETY: The flags pointer comes from liblzma and is valid for the lifetime of the iterator
        let flags = unsafe { StreamFlags::from_raw(self.inner.stream.flags) };

        StreamInfo {
            number: self.inner.stream.number,
            block_count: self.inner.stream.block_count,
            compressed_offset: self.inner.stream.compressed_offset,
            uncompressed_offset: self.inner.stream.uncompressed_offset,
            compressed_size: self.inner.stream.compressed_size,
            uncompressed_size: self.inner.stream.uncompressed_size,
            padding: self.inner.stream.padding,
            flags,
        }
    }

    /// Information about the current block entry.
    pub fn block(&self) -> BlockInfo {
        BlockInfo {
            number_in_stream: self.inner.block.number_in_stream,
            number_in_file: self.inner.block.number_in_file,
            compressed_file_offset: self.inner.block.compressed_file_offset,
            uncompressed_file_offset: self.inner.block.uncompressed_file_offset,
            total_size: self.inner.block.total_size,
            uncompressed_size: self.inner.block.uncompressed_size,
            unpadded_size: self.inner.block.unpadded_size,
        }
    }

    /// Report the current Stream and remember whether its first Block is
    /// still to be reported.
    fn stream_entry(&mut self) -> IndexEntry {
        self.pending_block = self.inner.stream.block_count > 0;
        IndexEntry::Stream(self.stream())
    }

    /// Report the Block that was left pending by a previous Stream entry, if
    /// the current mode wants it.
    fn take_pending_block(&mut self) -> Option<IndexEntry> {
        if !std::mem::take(&mut self.pending_block) {
            return None;
        }

        let wanted = match self.mode {
            IndexIterMode::Any | IndexIterMode::Block => true,
            IndexIterMode::NonEmptyBlock => self.inner.block.uncompressed_size > 0,
            IndexIterMode::Stream => false,
        };
        wanted.then(|| IndexEntry::Block(self.block()))
    }

    /// Returns a mutable reference to the underlying raw `lzma_index_iter` struct.
    #[inline]
    pub(crate) fn as_mut_raw(&mut self) -> &mut liblzma_sys::lzma_index_iter {
        &mut self.inner
    }
}

impl Iterator for IndexIterator<'_> {
    type Item = IndexEntry;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(entry) = self.take_pending_block() {
            return Some(entry);
        }

        if !ffi::lzma_index_iter_next(self, self.mode) {
            return None;
        }

        // liblzma's ANY mode moves to the next Block, or to the next Stream
        // when the current one has no Blocks left. On entering a Stream that
        // has Blocks it already points to the first Block, so the Stream is
        // reported first and that Block is left pending for the next call.
        let stream_number = self.inner.stream.number;
        let entered_stream = self.stream_number != Some(stream_number);
        self.stream_number = Some(stream_number);

        Some(match self.mode {
            IndexIterMode::Stream => self.stream_entry(),
            IndexIterMode::Any if entered_stream => self.stream_entry(),
            IndexIterMode::Any | IndexIterMode::Block | IndexIterMode::NonEmptyBlock => {
                IndexEntry::Block(self.block())
            }
        })
    }
}

/// Iteration mode for [`IndexIterator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexIterMode {
    /// Iterate over any entry (streams and blocks).
    Any,
    /// Iterate over streams only.
    Stream,
    /// Iterate over blocks only.
    Block,
    /// Iterate over blocks that contain uncompressed data.
    NonEmptyBlock,
}

impl From<IndexIterMode> for liblzma_sys::lzma_index_iter_mode {
    fn from(mode: IndexIterMode) -> Self {
        match mode {
            IndexIterMode::Any => liblzma_sys::lzma_index_iter_mode_LZMA_INDEX_ITER_ANY,
            IndexIterMode::Stream => liblzma_sys::lzma_index_iter_mode_LZMA_INDEX_ITER_STREAM,
            IndexIterMode::Block => liblzma_sys::lzma_index_iter_mode_LZMA_INDEX_ITER_BLOCK,
            IndexIterMode::NonEmptyBlock => {
                liblzma_sys::lzma_index_iter_mode_LZMA_INDEX_ITER_NONEMPTY_BLOCK
            }
        }
    }
}

/// Stream flags containing metadata about the stream format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamFlags {
    /// Stream format version (currently always 0).
    pub version: u32,
    /// Size of the Index field (in the Stream Footer).
    /// Set to `None` when read from Stream Header.
    pub backward_size: Option<u64>,
    /// Check ID of the integrity check used for this stream. It may be one that this
    /// crate or the linked liblzma doesn't support (see [`StreamFlags::check`]).
    pub check_id: u32,
}

impl StreamFlags {
    /// Convert from a raw liblzma stream flags pointer.
    ///
    /// # Safety
    ///
    /// The pointer must be valid and point to a properly initialized `lzma_stream_flags`.
    pub(crate) unsafe fn from_raw(ptr: *const liblzma_sys::lzma_stream_flags) -> Option<Self> {
        // backward_size is set to LZMA_VLI_UNKNOWN when not available (e.g., from Stream Header)
        const LZMA_VLI_UNKNOWN: u64 = u64::MAX;

        if ptr.is_null() {
            return None;
        }

        let raw = &*ptr;

        let backward_size = if raw.backward_size == LZMA_VLI_UNKNOWN {
            None
        } else {
            Some(raw.backward_size)
        };

        Some(Self {
            version: raw.version,
            backward_size,
            check_id: raw.check,
        })
    }

    /// Convert this value into a raw `liblzma_sys::lzma_stream_flags`.
    ///
    /// When `backward_size` is `None`, the returned struct will have `backward_size`
    /// set to `LZMA_VLI_UNKNOWN` (represented as `u64::MAX`).
    pub(crate) fn to_raw(self) -> liblzma_sys::lzma_stream_flags {
        // backward_size is set to LZMA_VLI_UNKNOWN when not available (e.g., from Stream Header).
        const LZMA_VLI_UNKNOWN: u64 = u64::MAX;

        // SAFETY: `lzma_stream_flags` is a plain C struct; all-zero initialization is valid.
        let mut raw: liblzma_sys::lzma_stream_flags = unsafe { std::mem::zeroed() };
        raw.version = self.version;
        raw.backward_size = self.backward_size.unwrap_or(LZMA_VLI_UNKNOWN);
        raw.check = self.check_id;
        raw
    }

    /// Returns the integrity check used for this stream, or `None` if its Check ID is not
    /// one of those known to [`IntegrityCheck`].
    pub fn check(&self) -> Option<IntegrityCheck> {
        IntegrityCheck::try_from(self.check_id).ok()
    }

    /// Decode an XZ Stream Header.
    ///
    /// # Errors
    ///
    /// Returns an error if `input` is not a valid XZ Stream Header.
    pub fn decode_header(input: &[u8; crate::stream::HEADER_SIZE]) -> Result<Self> {
        ffi::decode_stream_header_flags(input)
    }

    /// Decode an XZ Stream Footer.
    ///
    /// # Errors
    ///
    /// Returns an error if `input` is not a valid XZ Stream Footer.
    pub fn decode_footer(input: &[u8; crate::stream::HEADER_SIZE]) -> Result<Self> {
        ffi::decode_stream_footer_flags(input)
    }

    /// Decode and compare Stream Header and Stream Footer flags.
    ///
    /// # Errors
    ///
    /// Returns an error if either `header` or `footer` is invalid, or if the flags
    /// do not match according to liblzma's rules.
    pub fn compare_header_footer(
        header: &[u8; crate::stream::HEADER_SIZE],
        footer: &[u8; crate::stream::HEADER_SIZE],
    ) -> Result<()> {
        ffi::compare_stream_header_footer(header, footer)
    }
}

/// Information about a stream stored within an index.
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
    /// Stream flags containing format metadata.
    pub flags: Option<StreamFlags>,
}

/// Information about a block stored within an index.
#[derive(Debug, Clone)]
pub struct BlockInfo {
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use crate::encoder::options::{Compression, IntegrityCheck};
    use crate::stream::Allocator;
    use crate::{Action, Error, Stream};

    use super::*;

    /// Dummy allocator for testing.
    #[derive(Default)]
    struct DummyAllocator;

    // SAFETY: delegates to `malloc`/`free`.
    unsafe impl Allocator for DummyAllocator {
        /// Allocate a block of memory for `nmemb` elements of `size` bytes each.
        fn alloc(&self, nmemb: usize, size: usize) -> *mut std::ffi::c_void {
            match nmemb.checked_mul(size) {
                Some(total) if total > 0 => unsafe { libc::malloc(total) },
                _ => std::ptr::null_mut(),
            }
        }

        /// Free a previously allocated memory block.
        unsafe fn free(&self, ptr: *mut std::ffi::c_void) {
            if !ptr.is_null() {
                libc::free(ptr);
            }
        }
    }

    /// Allocator that counts allocations and frees going through it.
    #[derive(Default)]
    struct CountingAllocator {
        allocs: AtomicUsize,
        frees: AtomicUsize,
    }

    // SAFETY: delegates to `malloc`/`free`.
    unsafe impl Allocator for CountingAllocator {
        fn alloc(&self, nmemb: usize, size: usize) -> *mut std::ffi::c_void {
            match nmemb.checked_mul(size) {
                Some(total) if total > 0 => {
                    // SAFETY: `total` is non-zero; the pointer is released by
                    // `free` below.
                    let ptr = unsafe { libc::malloc(total) };
                    if !ptr.is_null() {
                        self.allocs.fetch_add(1, Ordering::Relaxed);
                    }
                    ptr
                }
                _ => std::ptr::null_mut(),
            }
        }

        unsafe fn free(&self, ptr: *mut std::ffi::c_void) {
            if !ptr.is_null() {
                self.frees.fetch_add(1, Ordering::Relaxed);
                libc::free(ptr);
            }
        }
    }

    /// Helper function to create a `FileInfoDecoder` from already compressed `.xz` data.
    fn create_test_decoder_from_compressed(compressed: &[u8]) -> Option<crate::FileInfoDecoder> {
        // Create a decoder to extract the index and file info.
        let mut decoder = Stream::default()
            .file_info_decoder(u64::MAX, compressed.len() as u64)
            .ok()?;

        let mut pos = 0;
        let mut pending_action = Action::Run;
        // Drive the decoder with all input, respecting seek requests.
        while !decoder.is_finished() {
            match decoder.process(&compressed[pos..], pending_action) {
                Ok(bytes_read) => {
                    pos += bytes_read;
                    // If input is exhausted, switch to Finish action to complete.
                    if pos >= compressed.len() && pending_action != Action::Finish {
                        pending_action = Action::Finish;
                    }
                }
                Err(crate::Error::SeekNeeded) => {
                    // Handle random-access request by updating position.
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        pos = decoder.seek_pos() as usize;
                    }
                    pending_action = Action::Run; // Always resume with Run after seek.
                }
                Err(crate::Error::StreamEnd) => break,
                Err(_) => return None,
            }

            // If we've finished processing the buffer and issued Finish, we're done.
            if pos >= compressed.len() && pending_action == Action::Finish {
                break;
            }
        }

        // Decoder should be finished, and index extractable.
        Some(decoder)
    }

    /// Helper function to create a standalone `.xz` stream from input bytes.
    fn compress_to_xz_stream(data: &[u8]) -> Option<Vec<u8>> {
        // Compress input data.
        let mut encoder = Stream::default()
            .easy_encoder(Compression::Level6, IntegrityCheck::Crc64)
            .ok()?;

        // Allocate sufficient buffer for compression output.
        let mut compressed = vec![0u8; data.len().saturating_mul(2) + 2048];
        let (_, written) = encoder.process(data, &mut compressed, Action::Run).ok()?;
        let mut total_written = written;

        // Ensure all data is compressed by finishing the stream.
        let (_, finish_written) = encoder
            .process(&[], &mut compressed[total_written..], Action::Finish)
            .ok()?;
        total_written += finish_written;
        compressed.truncate(total_written);
        Some(compressed)
    }

    /// Helper function to create a `FileInfoDecoder` with extracted index.
    ///
    /// This compresses the provided `data`, then decodes the resulting file info and index.
    ///
    /// # Parameters
    ///
    /// * `data` - The input data to compress and decode.
    ///
    /// # Returns
    ///
    /// Returns `Some(FileInfoDecoder)` with a finished and valid decoder if successful,
    /// or `None` on error.
    fn create_test_decoder(data: &[u8]) -> Option<crate::FileInfoDecoder> {
        let compressed = compress_to_xz_stream(data)?;
        create_test_decoder_from_compressed(&compressed)
    }

    /// Helper function to build an [`Index`] with one Stream per element of
    /// `blocks_per_stream`, each holding that many Blocks.
    fn build_index(blocks_per_stream: &[u64]) -> Index {
        let mut result: Option<Index> = None;
        for &block_count in blocks_per_stream {
            // SAFETY: A NULL allocator selects malloc/free; ownership of the
            // returned pointer is transferred to `Index`.
            let raw = unsafe { liblzma_sys::lzma_index_init(std::ptr::null()) };
            // SAFETY: `raw` comes from `lzma_index_init` with the NULL allocator.
            let mut index = unsafe { Index::from_raw(raw, None) }.unwrap();
            for _ in 0..block_count {
                // SAFETY: `index` is a valid index created with the NULL allocator.
                let ret = unsafe {
                    liblzma_sys::lzma_index_append(index.as_mut_ptr(), std::ptr::null(), 100, 1000)
                };
                assert_eq!(ret, liblzma_sys::lzma_ret_LZMA_OK);
            }
            match result.as_mut() {
                Some(dest) => dest.append(index).unwrap(),
                None => result = Some(index),
            }
        }
        result.unwrap()
    }

    /// Helper function to advance `iter` and describe the entry compactly.
    ///
    /// Streams are written as `S<number>(<block count>)` and Blocks as
    /// `B<stream>.<number in stream>#<number in file>`, where `<stream>` is the
    /// Stream the iterator reports alongside the Block.
    fn next_described(iter: &mut IndexIterator<'_>) -> Option<String> {
        Some(match iter.next()? {
            IndexEntry::Stream(stream) => format!("S{}({})", stream.number, stream.block_count),
            IndexEntry::Block(block) => format!(
                "B{}.{}#{}",
                iter.stream().number,
                block.number_in_stream,
                block.number_in_file
            ),
        })
    }

    /// Helper function to describe all remaining entries of `iter`.
    fn drain_described(mut iter: IndexIterator<'_>) -> Vec<String> {
        std::iter::from_fn(|| next_described(&mut iter)).collect()
    }

    /// Helper function to describe the full Any mode sequence of `index`.
    fn any_sequence(index: &Index) -> Vec<String> {
        drain_described(index.iter())
    }

    /// Test that `Index::append()` rejects indexes from incompatible allocators.
    #[test]
    fn append_rejects_indexes_from_incompatible_allocators() {
        let left_allocator = Arc::new(DummyAllocator);
        let right_allocator = Arc::new(DummyAllocator);
        let left_context = LzmaAllocator::from_allocator(left_allocator);
        let right_context = LzmaAllocator::from_allocator(right_allocator);

        let left_raw = unsafe { liblzma_sys::lzma_index_init(left_context.as_ptr()) };
        let right_raw = unsafe { liblzma_sys::lzma_index_init(right_context.as_ptr()) };

        let mut left = unsafe { Index::from_raw(left_raw, Some(left_context)) }.unwrap();
        let right = unsafe { Index::from_raw(right_raw, Some(right_context)) }.unwrap();

        let result = left.append(right);
        assert_eq!(result, Err(Error::ProgError));
    }

    /// Test that `Index::append()` releases the allocator handle of the
    /// consumed index.
    #[test]
    fn append_releases_source_allocator() {
        let allocator: Arc<dyn Allocator> = Arc::new(DummyAllocator);
        let left_context = LzmaAllocator::from_allocator(Arc::clone(&allocator));
        let right_context = LzmaAllocator::from_allocator(Arc::clone(&allocator));

        // SAFETY: Both contexts wrap a valid allocator that outlives the call.
        let left_raw = unsafe { liblzma_sys::lzma_index_init(left_context.as_ptr()) };
        // SAFETY: As above.
        let right_raw = unsafe { liblzma_sys::lzma_index_init(right_context.as_ptr()) };

        // SAFETY: Each pointer comes from `lzma_index_init` with the context
        // that is handed over alongside it.
        let mut left = unsafe { Index::from_raw(left_raw, Some(left_context)) }.unwrap();
        // SAFETY: As above.
        let right = unsafe { Index::from_raw(right_raw, Some(right_context)) }.unwrap();
        // Each `LzmaAllocator` holds two references: the shared handle and the
        // anchor exposed to liblzma through `opaque`.
        assert_eq!(Arc::strong_count(&allocator), 5);

        left.append(right).unwrap();
        assert_eq!(left.stream_count(), 2);
        assert_eq!(Arc::strong_count(&allocator), 3);

        drop(left);
        assert_eq!(Arc::strong_count(&allocator), 1);
    }

    /// Test that an explicit default allocator is compatible with `None`.
    #[test]
    fn append_accepts_explicit_default_allocator() {
        let mut left = build_index(&[1]);
        // SAFETY: A NULL allocator selects malloc/free, which is what an
        // explicit default `LzmaAllocator` selects as well.
        let raw = unsafe { liblzma_sys::lzma_index_init(std::ptr::null()) };
        // SAFETY: `raw` comes from `lzma_index_init` with the default allocator.
        let right = unsafe { Index::from_raw(raw, Some(LzmaAllocator::default())) }.unwrap();

        left.append(right).unwrap();
        assert_eq!(left.stream_count(), 2);

        // SAFETY: As above.
        let raw = unsafe { liblzma_sys::lzma_index_init(std::ptr::null()) };
        // SAFETY: As above.
        let mut left = unsafe { Index::from_raw(raw, Some(LzmaAllocator::default())) }.unwrap();
        left.append(build_index(&[1])).unwrap();
        assert_eq!(left.stream_count(), 2);
    }

    /// Test that `Index::memused()` accounts for every Stream and every group of Blocks.
    #[test]
    fn memused_matches_memusage_of_counts() {
        let index = build_index(&[1, 0, 600]);
        // SAFETY: `lzma_index_memusage` only does arithmetic on its arguments.
        let expected = unsafe { liblzma_sys::lzma_index_memusage(3, 601) };
        assert_eq!(index.memused(), expected);
    }

    /// Test that an Index decoded with a custom allocator is freed through it.
    #[test]
    fn decode_xz_index_field_keeps_custom_allocator() {
        let encoded = build_index(&[2]).encode_xz_index_field().unwrap();

        let counter = Arc::new(CountingAllocator::default());
        let allocator: Arc<dyn Allocator> = counter.clone();
        let context = LzmaAllocator::from_allocator(allocator);

        let mut memlimit = u64::MAX;
        let (index, consumed) =
            ffi::decode_xz_index_field(&mut memlimit, &encoded, Some(&context)).unwrap();
        assert_eq!(consumed, encoded.len());
        assert_eq!(index.block_count(), 2);
        assert!(index.allocator.is_some());

        drop(index);
        let allocs = counter.allocs.load(Ordering::Relaxed);
        assert!(allocs > 0);
        assert_eq!(counter.frees.load(Ordering::Relaxed), allocs);
    }

    /// Test that an Index with a custom allocator can be used and freed on another thread.
    #[test]
    fn index_is_send() {
        let encoded = build_index(&[3]).encode_xz_index_field().unwrap();

        let counter = Arc::new(CountingAllocator::default());
        let allocator: Arc<dyn Allocator> = counter.clone();
        let context = LzmaAllocator::from_allocator(allocator);

        let mut memlimit = u64::MAX;
        let (index, _) =
            ffi::decode_xz_index_field(&mut memlimit, &encoded, Some(&context)).unwrap();
        let block_count = std::thread::spawn(move || index.block_count())
            .join()
            .unwrap();
        assert_eq!(block_count, 3);

        let allocs = counter.allocs.load(Ordering::Relaxed);
        assert!(allocs > 0);
        assert_eq!(counter.frees.load(Ordering::Relaxed), allocs);
    }

    /// Test basic Index creation and accessors.
    #[test]
    fn index_basic_accessors() {
        let test_data = b"Lazzy dog jumps over the lazy fox".repeat(100);
        let decoder = create_test_decoder(&test_data).unwrap();
        let index = decoder.index().unwrap();

        // Basic checks
        assert!(index.stream_count() > 0);
        assert!(index.block_count() > 0);
        assert!(index.file_size() > 0);
        assert!(index.uncompressed_size() > 0);
        assert_eq!(index.uncompressed_size(), test_data.len() as u64);

        // File size should be smaller than uncompressed for compressible data
        assert!(index.file_size() < index.uncompressed_size());
    }

    /// Test `Index::checks()` returns non-zero value.
    #[test]
    fn index_checks_non_zero() {
        let test_data = b"Lazzy dog jumps over the lazy fox";
        let decoder = create_test_decoder(test_data).unwrap();
        let index = decoder.index().unwrap();

        let checks = index.checks();
        assert_ne!(checks, 0, "Checks should not be zero");
    }

    /// Test `Index` can round-trip through raw XZ Index field bytes.
    #[test]
    fn index_xz_index_field_roundtrip() {
        let test_data = b"Lazzy dog jumps over the lazy fox".repeat(100);
        let compressed = compress_to_xz_stream(&test_data).unwrap();
        let decoder = create_test_decoder_from_compressed(&compressed).unwrap();
        let index = decoder.index().unwrap();

        let encoded = index.encode_xz_index_field().unwrap();
        let mut memlimit = u64::MAX;
        let mut decoded_index = Index::decode_xz_index_field(&encoded, &mut memlimit).unwrap();
        let footer = compressed[compressed.len() - crate::stream::HEADER_SIZE..]
            .try_into()
            .unwrap();
        decoded_index.set_stream_flags_from_footer(&footer).unwrap();

        assert_eq!(decoded_index.stream_count(), index.stream_count());
        assert_eq!(decoded_index.block_count(), index.block_count());
        assert_eq!(decoded_index.file_size(), index.file_size());
        assert_eq!(decoded_index.uncompressed_size(), index.uncompressed_size());
        assert_eq!(decoded_index.stream_size(), index.stream_size());
        assert_eq!(decoded_index.checks(), index.checks());
    }

    /// Test that decoding an Index field over the memory usage limit reports the memory
    /// needed, and that the limit is left unchanged on success.
    #[test]
    fn index_xz_index_field_reports_memory_needed() {
        let compressed = compress_to_xz_stream(b"Lazzy dog jumps over the lazy fox").unwrap();
        let decoder = create_test_decoder_from_compressed(&compressed).unwrap();
        let encoded = decoder.index().unwrap().encode_xz_index_field().unwrap();

        let mut memlimit = 1;
        let result = Index::decode_xz_index_field(&encoded, &mut memlimit);
        assert!(matches!(result, Err(Error::MemLimitError)));
        assert!(memlimit > 1, "{memlimit}");

        let needed = memlimit;
        Index::decode_xz_index_field(&encoded, &mut memlimit).unwrap();
        assert_eq!(memlimit, needed);
    }

    /// Test `IndexIterator` with Stream mode using Iterator trait.
    #[test]
    fn index_iterator_streams_trait() {
        let test_data = b"Lazzy dog jumps over the lazy fox".repeat(50);
        let decoder = create_test_decoder(&test_data).unwrap();
        let index = decoder.index().unwrap();

        let streams: Vec<_> = index.iter_streams().collect();
        assert_eq!(streams.len() as u64, index.stream_count());

        for entry in streams {
            if let IndexEntry::Stream(stream_info) = entry {
                assert!(stream_info.block_count > 0);
                assert!(stream_info.compressed_size > 0);
                assert!(stream_info.uncompressed_size > 0);
            } else {
                panic!("Expected Stream entry");
            }
        }
    }

    /// Test `IndexIterator` with Block mode using Iterator trait.
    #[test]
    fn index_iterator_blocks_trait() {
        let test_data = b"Lazzy dog jumps over the lazy fox".repeat(50);
        let decoder = create_test_decoder(&test_data).unwrap();
        let index = decoder.index().unwrap();

        let blocks: Vec<_> = index.iter_blocks().collect();
        assert_eq!(blocks.len() as u64, index.block_count());

        for (i, entry) in blocks.iter().enumerate() {
            if let IndexEntry::Block(block_info) = entry {
                assert_eq!(block_info.number_in_file, (i + 1) as u64);
                assert!(block_info.total_size > 0);
                assert!(block_info.uncompressed_size > 0);
            } else {
                panic!("Expected Block entry");
            }
        }
    }

    /// Test `IndexIterator` with `NonEmptyBlock` mode using Iterator trait.
    #[test]
    fn index_iterator_non_empty_blocks_trait() {
        let test_data = b"Lazzy dog jumps over the lazy fox".repeat(50);
        let decoder = create_test_decoder(&test_data).unwrap();
        let index = decoder.index().unwrap();

        let blocks: Vec<_> = index.iter_non_empty_blocks().collect();
        assert!(!blocks.is_empty());

        for entry in blocks {
            if let IndexEntry::Block(block_info) = entry {
                assert!(block_info.uncompressed_size > 0);
            } else {
                panic!("Expected Block entry");
            }
        }
    }

    /// Test `IndexIterator` with Any mode on a single-stream file.
    #[test]
    fn index_iterator_any_trait() {
        let test_data = b"Lazzy dog jumps over the lazy fox".repeat(50);
        let decoder = create_test_decoder(&test_data).unwrap();
        let index = decoder.index().unwrap();

        assert_eq!(any_sequence(index), ["S1(1)", "B1.1#1"]);
    }

    /// Test `IndexIterator` with Any mode on concatenated streams.
    #[test]
    fn index_iterator_any_trait_with_concatenated_streams() {
        let first = compress_to_xz_stream(&b"first stream payload".repeat(32)).unwrap();
        let second = compress_to_xz_stream(&b"second stream payload".repeat(32)).unwrap();

        let mut concatenated = Vec::with_capacity(first.len() + second.len());
        concatenated.extend_from_slice(&first);
        concatenated.extend_from_slice(&second);

        let decoder = create_test_decoder_from_compressed(&concatenated).unwrap();
        let index = decoder.index().unwrap();
        assert_eq!(index.stream_count(), 2);

        assert_eq!(any_sequence(index), ["S1(1)", "B1.1#1", "S2(1)", "B2.1#2"]);
    }

    /// Test `IndexIterator` with Any mode on streams with several blocks.
    #[test]
    fn index_iterator_any_reports_every_block_after_its_stream() {
        let index = build_index(&[3, 2]);

        assert_eq!(
            any_sequence(&index),
            ["S1(3)", "B1.1#1", "B1.2#2", "B1.3#3", "S2(2)", "B2.1#4", "B2.2#5"]
        );
    }

    /// Test `IndexIterator` with Any mode on indexes containing empty streams.
    #[test]
    fn index_iterator_any_reports_streams_without_blocks() {
        assert_eq!(any_sequence(&build_index(&[0])), ["S1(0)"]);
        assert_eq!(
            any_sequence(&build_index(&[0, 2, 0, 1])),
            ["S1(0)", "S2(2)", "B2.1#1", "B2.2#2", "S3(0)", "S4(1)", "B4.1#3"]
        );
    }

    /// Test that block information reported in Any mode matches Block mode.
    #[test]
    fn index_iterator_any_blocks_match_block_mode() {
        let index = build_index(&[2, 0, 3]);

        let any_blocks: Vec<_> = index
            .iter()
            .filter_map(|entry| match entry {
                IndexEntry::Block(block) => Some(block),
                IndexEntry::Stream(_) => None,
            })
            .collect();
        let blocks: Vec<_> = index
            .iter_blocks()
            .map(|entry| match entry {
                IndexEntry::Block(block) => block,
                IndexEntry::Stream(_) => panic!("Expected Block entry"),
            })
            .collect();

        assert_eq!(any_blocks.len(), blocks.len());
        for (any, block) in any_blocks.iter().zip(&blocks) {
            assert_eq!(any.number_in_file, block.number_in_file);
            assert_eq!(any.compressed_file_offset, block.compressed_file_offset);
            assert_eq!(any.uncompressed_file_offset, block.uncompressed_file_offset);
            assert_eq!(any.unpadded_size, block.unpadded_size);
        }
    }

    /// Test that switching modes mid-iteration neither skips nor repeats entries.
    #[test]
    fn index_iterator_set_mode_continues_from_current_position() {
        let index = build_index(&[2, 1]);

        // A Stream reported in Stream mode leaves its first Block pending.
        let mut iter = index.iter_streams();
        assert_eq!(next_described(&mut iter).unwrap(), "S1(2)");
        iter.set_mode(IndexIterMode::Any);
        assert_eq!(
            drain_described(iter),
            ["B1.1#1", "B1.2#2", "S2(1)", "B2.1#3"]
        );

        // A pending Block is dropped when switching to Stream mode.
        let mut iter = index.iter();
        assert_eq!(next_described(&mut iter).unwrap(), "S1(2)");
        iter.set_mode(IndexIterMode::Stream);
        assert_eq!(drain_described(iter), ["S2(1)"]);

        // A pending Block is reported when switching to Block mode.
        let mut iter = index.iter();
        assert_eq!(next_described(&mut iter).unwrap(), "S1(2)");
        iter.set_mode(IndexIterMode::Block);
        assert_eq!(drain_described(iter), ["B1.1#1", "B1.2#2", "B2.1#3"]);

        // A pending empty Block is skipped when switching to NonEmptyBlock mode.
        // SAFETY: A NULL allocator selects malloc/free.
        let raw = unsafe { liblzma_sys::lzma_index_init(std::ptr::null()) };
        // SAFETY: `raw` comes from `lzma_index_init` with the NULL allocator.
        let mut empty_first = unsafe { Index::from_raw(raw, None) }.unwrap();
        for uncompressed_size in [0, 1000] {
            // SAFETY: `empty_first` is a valid index created with the NULL allocator.
            let ret = unsafe {
                liblzma_sys::lzma_index_append(
                    empty_first.as_mut_ptr(),
                    std::ptr::null(),
                    100,
                    uncompressed_size,
                )
            };
            assert_eq!(ret, liblzma_sys::lzma_ret_LZMA_OK);
        }
        empty_first.append(build_index(&[1])).unwrap();
        let mut iter = empty_first.iter();
        assert_eq!(next_described(&mut iter).unwrap(), "S1(2)");
        iter.set_mode(IndexIterMode::NonEmptyBlock);
        assert_eq!(drain_described(iter), ["B1.2#2", "B2.1#3"]);

        // Switching from Block mode to Any mode does not repeat the Stream.
        let mut iter = index.iter_blocks();
        assert_eq!(next_described(&mut iter).unwrap(), "B1.1#1");
        iter.set_mode(IndexIterMode::Any);
        assert_eq!(drain_described(iter), ["B1.2#2", "S2(1)", "B2.1#3"]);
    }

    /// Test that the Any mode iterator stays exhausted.
    #[test]
    fn index_iterator_any_returns_none_at_end() {
        let index = build_index(&[1, 0]);
        let mut iter = index.iter();

        assert_eq!(iter.by_ref().count(), 3);
        assert!(iter.next().is_none());
    }

    /// Test that iterator returns None when no more entries (Iterator trait).
    #[test]
    fn index_iterator_returns_none_at_end() {
        let test_data = b"Lazzy dog jumps over the lazy fox";
        let decoder = create_test_decoder(test_data).unwrap();
        let index = decoder.index().unwrap();

        let mut iter = index.iter_blocks();

        // Exhaust the iterator
        while iter.next().is_some() {}

        // Next call should return None
        assert!(iter.next().is_none());
    }

    /// Test `StreamInfo` fields are populated correctly using Iterator trait.
    #[test]
    fn index_iterator_stream_info_fields() {
        let test_data = b"Lazzy dog jumps over the lazy fox".repeat(100);
        let decoder = create_test_decoder(&test_data).unwrap();
        let index = decoder.index().unwrap();

        // Should have at least one stream
        let entry = index.iter_streams().next().unwrap();

        if let IndexEntry::Stream(stream_info) = entry {
            // Check all fields are reasonable
            assert_eq!(stream_info.number, 1);
            assert!(stream_info.block_count > 0);
            assert_eq!(stream_info.compressed_offset, 0);
            assert_eq!(stream_info.uncompressed_offset, 0);
            assert!(stream_info.compressed_size > 0);
            assert!(stream_info.uncompressed_size > 0);
        } else {
            panic!("Expected Stream entry");
        }
    }

    /// Test `BlockInfo` fields are populated correctly using Iterator trait.
    #[test]
    fn index_iterator_block_info_fields() {
        let test_data = b"Lazzy dog jumps over the lazy fox".repeat(100);
        let decoder = create_test_decoder(&test_data).unwrap();
        let index = decoder.index().unwrap();

        // Should have at least one block
        let entry = index.iter_blocks().next().unwrap();

        if let IndexEntry::Block(block_info) = entry {
            // Check all fields are reasonable
            assert_eq!(block_info.number_in_stream, 1);
            assert_eq!(block_info.number_in_file, 1);
            // Offsets should be >= 0
            assert!(block_info.compressed_file_offset > 0);
            assert_eq!(block_info.uncompressed_file_offset, 0);
            assert!(block_info.total_size > 0);
            assert!(block_info.uncompressed_size > 0);
            assert!(block_info.unpadded_size > 0);
            // Unpadded size should be <= total size
            assert!(block_info.unpadded_size <= block_info.total_size);
        } else {
            panic!("Expected Block entry");
        }
    }

    /// Test creating multiple iterators using Iterator trait.
    #[test]
    fn index_multiple_iterators_trait() {
        let test_data = b"Lazzy dog jumps over the lazy fox";
        let decoder = create_test_decoder(test_data).unwrap();
        let index = decoder.index().unwrap();

        // Create first iterator
        let count1 = index.iter_blocks().count();

        // Create second iterator - should iterate independently
        let count2 = index.iter_blocks().count();

        assert_eq!(count1, count2);
        assert_eq!(count1 as u64, index.block_count());
    }

    /// Test that Stream Flags with a Check ID that is not supported are decoded.
    #[test]
    fn stream_flags_with_unsupported_check() {
        let mut header = [0u8; crate::stream::HEADER_SIZE];
        header[..6].copy_from_slice(&crate::stream::HEADER_MAGIC);
        header[7] = 2;
        // SAFETY: The Stream Flags are valid for reads of two bytes.
        let crc = unsafe { liblzma_sys::lzma_crc32(header[6..8].as_ptr(), 2, 0) };
        header[8..].copy_from_slice(&crc.to_le_bytes());

        let flags = StreamFlags::decode_header(&header).unwrap();

        assert_eq!(flags.check_id, 2);
        assert_eq!(flags.check(), None);
    }

    /// Test that `StreamFlags` are properly extracted and parsed.
    #[test]
    fn index_stream_flags() {
        let test_data = b"Lazzy dog jumps over the lazy fox".repeat(10);
        let decoder = create_test_decoder(&test_data).unwrap();
        let index = decoder.index().unwrap();

        // Get first stream
        let entry = index.iter_streams().next().unwrap();
        if let IndexEntry::Stream(stream_info) = entry {
            // StreamFlags should be present
            let flags = stream_info.flags.expect("StreamFlags should be present");

            // Check version (should be 0 for current XZ format)
            assert_eq!(flags.version, 0);

            // Check that integrity check is valid
            assert!(matches!(
                flags.check(),
                Some(
                    IntegrityCheck::None
                        | IntegrityCheck::Crc32
                        | IntegrityCheck::Crc64
                        | IntegrityCheck::Sha256
                )
            ));

            // backward_size should be present (we're reading from Stream Footer)
            assert!(flags.backward_size.is_some());
        } else {
            panic!("Expected Stream entry");
        }
    }

    /// Test `IndexIterMode` conversion.
    #[test]
    fn index_iter_mode_conversion() {
        use liblzma_sys::*;

        let any: lzma_index_iter_mode = IndexIterMode::Any.into();
        assert_eq!(any, lzma_index_iter_mode_LZMA_INDEX_ITER_ANY);

        let stream: lzma_index_iter_mode = IndexIterMode::Stream.into();
        assert_eq!(stream, lzma_index_iter_mode_LZMA_INDEX_ITER_STREAM);

        let block: lzma_index_iter_mode = IndexIterMode::Block.into();
        assert_eq!(block, lzma_index_iter_mode_LZMA_INDEX_ITER_BLOCK);

        let non_empty: lzma_index_iter_mode = IndexIterMode::NonEmptyBlock.into();
        assert_eq!(
            non_empty,
            lzma_index_iter_mode_LZMA_INDEX_ITER_NONEMPTY_BLOCK
        );
    }
}
