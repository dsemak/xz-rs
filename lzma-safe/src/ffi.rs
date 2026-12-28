//! Thin wrappers around the `liblzma` FFI calls used by the safe API.

use std::os::raw::c_void;
use std::ptr;

use crate::error::{result_from_lzma_ret, Result};
use crate::stream::{Allocator, BlockHeader, StdAllocator, StreamFlags};
use crate::{decoder, encoder, Action, Error, Index, IndexIterMode, IndexIterator, Stream};

/// Call `lzma_code` with a safe return type.
pub(crate) fn lzma_code(stream: &mut Stream, action: Action) -> Result<()> {
    // SAFETY: The stream is assumed to be valid and initialized by liblzma.
    let ret = unsafe { liblzma_sys::lzma_code(stream.lzma_stream(), action.into()) };
    result_from_lzma_ret(ret, ())
}

/// Call `lzma_code` on a decoder stream, reporting the informational return codes of the
/// `LZMA_TELL_*` flags as a [`decoder::Status`] rather than as errors.
pub(crate) fn lzma_code_decoder(stream: &mut Stream, action: Action) -> Result<decoder::Status> {
    // SAFETY: The stream is assumed to be valid and initialized by liblzma.
    let ret = unsafe { liblzma_sys::lzma_code(stream.lzma_stream(), action.into()) };
    match ret {
        liblzma_sys::lzma_ret_LZMA_OK => Ok(decoder::Status::Ok),
        liblzma_sys::lzma_ret_LZMA_STREAM_END => Ok(decoder::Status::StreamEnd),
        liblzma_sys::lzma_ret_LZMA_NO_CHECK => Ok(decoder::Status::NoCheck),
        liblzma_sys::lzma_ret_LZMA_UNSUPPORTED_CHECK => Ok(decoder::Status::UnsupportedCheck {
            check_id: lzma_get_check(stream),
        }),
        liblzma_sys::lzma_ret_LZMA_GET_CHECK => Ok(decoder::Status::GetCheck {
            check_id: lzma_get_check(stream),
        }),
        err => Err(err.into()),
    }
}

/// Converts a check ID to the C enum type, which is signed with MSVC and unsigned elsewhere.
///
/// An ID too large for the signed type becomes negative, and liblzma, which compares IDs as
/// unsigned, still rejects it.
pub(crate) fn check_id_to_raw(check_id: u32) -> liblzma_sys::lzma_check {
    check_id as liblzma_sys::lzma_check
}

/// Converts a value of the C enum type to a check ID; the reverse of [`check_id_to_raw`].
#[allow(clippy::unnecessary_cast)] // The cast is needed only with MSVC.
pub(crate) fn check_id_from_raw(check: liblzma_sys::lzma_check) -> u32 {
    check as u32
}

/// Query the integrity check type of the Stream being decoded via `lzma_get_check`.
///
/// Must be called only right after `lzma_code` has returned `LZMA_UNSUPPORTED_CHECK` or
/// `LZMA_GET_CHECK` for `stream`; the result isn't meaningful otherwise.
fn lzma_get_check(stream: &Stream) -> u32 {
    // SAFETY: This is called only by `lzma_code_decoder` right after `lzma_code` has
    // returned a check-reporting code for this stream, so the stream is initialized and its
    // `internal` pointer, which `lzma_get_check` dereferences, is non-NULL. liblzma only
    // reads the stream and returns `LZMA_CHECK_NONE` if its coder doesn't know about
    // integrity checks.
    let check = unsafe { liblzma_sys::lzma_get_check(stream.as_lzma_stream()) };
    check_id_from_raw(check)
}

/// Finalise a stream by calling `lzma_end`.
pub(crate) fn lzma_end(mut stream: Stream) {
    // SAFETY: The stream is valid and initialized by liblzma. Taking it by value ensures
    // `lzma_end` runs only once.
    unsafe { liblzma_sys::lzma_end(stream.lzma_stream()) };
}

/// Initialise a single-threaded encoder via `lzma_easy_encoder`.
pub(crate) fn lzma_easy_encoder(
    level: encoder::options::Compression,
    check: encoder::options::IntegrityCheck,
    stream: &mut Stream,
) -> Result<()> {
    // SAFETY: The stream must be valid and not already initialized.
    // The level and check must be valid for liblzma.
    let ret = unsafe {
        liblzma_sys::lzma_easy_encoder(stream.lzma_stream(), level.to_preset(), check.into())
    };
    result_from_lzma_ret(ret, ())
}

/// Initialise a multithreaded encoder via `lzma_stream_encoder_mt`.
pub(crate) fn lzma_stream_encoder_mt(
    config: &encoder::Options,
    stream: &mut Stream,
) -> Result<Option<encoder::options::RawFilters>> {
    // Build mt options and prepare filter chain in this scope so pointers stay valid.
    let (mt, raw_filters) = config.to_lzma_options();

    // SAFETY: `mt` and its filter chain memory are valid for the duration of this call.
    let ret = unsafe { liblzma_sys::lzma_stream_encoder_mt(stream.lzma_stream(), &raw const mt) };
    result_from_lzma_ret(ret, raw_filters)
}

/// Initialise a single-threaded `.xz` encoder with a custom filter chain via
/// `lzma_stream_encoder`.
pub(crate) fn lzma_stream_encoder(
    filters: &encoder::options::RawFilters,
    check: encoder::options::IntegrityCheck,
    stream: &mut Stream,
) -> Result<()> {
    // SAFETY: The stream is valid and not already initialized. `filters` is a terminated
    // filter chain whose option buffers stay valid for the duration of this call.
    let ret = unsafe {
        liblzma_sys::lzma_stream_encoder(stream.lzma_stream(), filters.as_ptr(), check.into())
    };
    result_from_lzma_ret(ret, ())
}

/// Calculate the memory usage of the multithreaded encoder via
/// `lzma_stream_encoder_mt_memusage`, or `None` if the options are invalid.
pub(crate) fn lzma_stream_encoder_mt_memusage(config: &encoder::Options) -> Option<u64> {
    // Build mt options and prepare filter chain in this scope so pointers stay valid.
    let (mt, _raw_filters) = config.to_lzma_options();

    // SAFETY: `mt` and its filter chain memory are valid for the duration of this call.
    let memusage = unsafe { liblzma_sys::lzma_stream_encoder_mt_memusage(&raw const mt) };
    (memusage != u64::MAX).then_some(memusage)
}

/// Get the default Block size of the multithreaded encoder via `lzma_mt_block_size`, or
/// `None` if the filter chain is invalid.
pub(crate) fn lzma_mt_block_size(filters: &encoder::options::RawFilters) -> Option<u64> {
    // SAFETY: `filters` is a terminated filter chain whose option buffers stay valid for the
    // duration of this call.
    let block_size = unsafe { liblzma_sys::lzma_mt_block_size(filters.as_ptr()) };
    (block_size != u64::MAX).then_some(block_size)
}

/// Calculate the memory usage of a raw decoder filter chain via `lzma_raw_decoder_memusage`,
/// or `None` if the filter chain is invalid.
pub(crate) fn lzma_raw_decoder_memusage(filters: &encoder::options::RawFilters) -> Option<u64> {
    // SAFETY: `filters` is a terminated filter chain whose option buffers stay valid for the
    // duration of this call.
    let memusage = unsafe { liblzma_sys::lzma_raw_decoder_memusage(filters.as_ptr()) };
    (memusage != u64::MAX).then_some(memusage)
}

/// Calculate the memory usage of a raw encoder filter chain via `lzma_raw_encoder_memusage`,
/// or `None` if the filter chain is invalid.
pub(crate) fn lzma_raw_encoder_memusage(filters: &encoder::options::RawFilters) -> Option<u64> {
    // SAFETY: `filters` is a terminated filter chain whose option buffers stay valid for the
    // duration of this call.
    let memusage = unsafe { liblzma_sys::lzma_raw_encoder_memusage(filters.as_ptr()) };
    (memusage != u64::MAX).then_some(memusage)
}

/// Initialise an XZ decoder with `lzma_stream_decoder`.
pub(crate) fn lzma_stream_decoder(
    memlimit: u64,
    flags: decoder::options::Flags,
    stream: &mut Stream,
) -> Result<()> {
    // SAFETY: The stream is valid and not already initialized.
    // The flags are validated by the type system.
    let ret = unsafe {
        liblzma_sys::lzma_stream_decoder(stream.lzma_stream(), memlimit, flags.to_liblzma_flags())
    };
    result_from_lzma_ret(ret, ())
}

/// Initialise a multithreaded decoder with `lzma_stream_decoder_mt`.
pub(crate) fn lzma_stream_decoder_mt(
    options: &decoder::Options,
    stream: &mut Stream,
) -> Result<()> {
    // SAFETY: All fields of the options struct are set as required by liblzma documentation.
    // The stream is valid and not already initialized.
    let ret = unsafe {
        liblzma_sys::lzma_stream_decoder_mt(stream.lzma_stream(), &options.to_lzma_options())
    };
    result_from_lzma_ret(ret, ())
}

/// Initialise an auto-detecting decoder via `lzma_auto_decoder`.
pub(crate) fn lzma_auto_decoder(
    memlimit: u64,
    flags: decoder::options::Flags,
    stream: &mut Stream,
) -> Result<()> {
    // SAFETY: The stream is valid and not already initialized.
    // The flags are validated by the type system.
    let ret = unsafe {
        liblzma_sys::lzma_auto_decoder(stream.lzma_stream(), memlimit, flags.to_liblzma_flags())
    };
    result_from_lzma_ret(ret, ())
}

/// Initialise an lzip decoder via `lzma_lzip_decoder`.
pub(crate) fn lzma_lzip_decoder(
    memlimit: u64,
    flags: decoder::options::Flags,
    stream: &mut Stream,
) -> Result<()> {
    // SAFETY: The stream is valid and not already initialized.
    // The flags are validated by the type system.
    let ret = unsafe {
        liblzma_sys::lzma_lzip_decoder(stream.lzma_stream(), memlimit, flags.to_liblzma_flags())
    };
    result_from_lzma_ret(ret, ())
}

/// Initialise a legacy LZMA decoder via `lzma_alone_decoder`.
pub(crate) fn lzma_alone_decoder(memlimit: u64, stream: &mut Stream) -> Result<()> {
    // SAFETY: The stream is valid and not already initialized.
    let ret = unsafe { liblzma_sys::lzma_alone_decoder(stream.lzma_stream(), memlimit) };
    result_from_lzma_ret(ret, ())
}

/// Decode the properties of the LZMA1 filter via `lzma_properties_decode`.
pub(crate) fn lzma_lzma1_properties_decode(
    props: &[u8; decoder::LZMA1_PROPERTIES_SIZE],
) -> Result<decoder::Lzma1Properties> {
    let mut filter = liblzma_sys::lzma_filter {
        id: encoder::options::FilterType::Lzma1 as u64,
        options: ptr::null_mut(),
    };
    // SAFETY: `filter` names the LZMA1 filter and `props` is valid for reads of its length.
    // The options are allocated with `OWNED_ALLOCATOR`.
    let ret = unsafe {
        liblzma_sys::lzma_properties_decode(
            ptr::from_mut(&mut filter),
            ptr::from_ref(&OWNED_ALLOCATOR),
            props.as_ptr(),
            props.len(),
        )
    };
    result_from_lzma_ret(ret, ())?;
    // SAFETY: On success, liblzma has set the options to an `lzma_options_lzma` allocated with
    // `OWNED_ALLOCATOR` that nothing else frees.
    let properties = unsafe {
        let options = filter.options.cast::<liblzma_sys::lzma_options_lzma>();
        let properties = decoder::Lzma1Properties {
            dict_size: (*options).dict_size,
            lc: (*options).lc,
            lp: (*options).lp,
            pb: (*options).pb,
        };
        owned_free(ptr::null_mut(), filter.options);
        properties
    };
    Ok(properties)
}

/// Populate `lzma_options_lzma` from an `xz(1)`-compatible preset via `lzma_lzma_preset`.
pub(crate) fn lzma_lzma_preset(
    options: &mut liblzma_sys::lzma_options_lzma,
    preset: u32,
) -> Result<()> {
    // SAFETY: `options` is a valid pointer; liblzma writes the output in place.
    let failed = unsafe { liblzma_sys::lzma_lzma_preset(options, preset) };
    if failed != 0 {
        return Err(Error::OptionsError);
    }
    Ok(())
}

/// Initialise a legacy `.lzma` encoder via `lzma_alone_encoder`.
pub(crate) fn lzma_alone_encoder(
    options: &liblzma_sys::lzma_options_lzma,
    stream: &mut Stream,
) -> Result<()> {
    // SAFETY:
    // - The stream is valid and not already initialized.
    // - `options` is a valid pointer to an initialized options struct.
    let ret = unsafe { liblzma_sys::lzma_alone_encoder(stream.lzma_stream(), options) };
    result_from_lzma_ret(ret, ())
}

/// Initialise a raw encoder via `lzma_raw_encoder`.
pub(crate) fn lzma_raw_encoder(
    filters: &encoder::options::RawFilters,
    stream: &mut Stream,
) -> Result<()> {
    // SAFETY: The stream is valid and not already initialized. `filters` is a terminated
    // filter chain whose option buffers stay valid for the duration of this call.
    let ret = unsafe { liblzma_sys::lzma_raw_encoder(stream.lzma_stream(), filters.as_ptr()) };
    result_from_lzma_ret(ret, ())
}

/// Initialise a raw decoder via `lzma_raw_decoder`.
pub(crate) fn lzma_raw_decoder(
    filters: &encoder::options::RawFilters,
    stream: &mut Stream,
) -> Result<()> {
    // SAFETY: The stream is valid and not already initialized. `filters` is a terminated
    // filter chain whose option buffers stay valid for the duration of this call.
    let ret = unsafe { liblzma_sys::lzma_raw_decoder(stream.lzma_stream(), filters.as_ptr()) };
    result_from_lzma_ret(ret, ())
}

/// Initialise an index decoder with `lzma_index_decoder`.
///
/// The index will be made available through the `index_ptr` after decoding completes.
pub(crate) fn lzma_index_decoder(
    stream: &mut Stream,
    index_ptr: *mut *mut liblzma_sys::lzma_index,
    memlimit: u64,
) -> Result<()> {
    // SAFETY: The stream is valid and not already initialized.
    // The index_ptr will be populated when decoding completes successfully.
    let ret = unsafe { liblzma_sys::lzma_index_decoder(stream.lzma_stream(), index_ptr, memlimit) };
    result_from_lzma_ret(ret, ())
}

/// Initialise a file info decoder with `lzma_file_info_decoder`.
///
/// The combined index will be made available through the `index_ptr` after decoding completes.
pub(crate) fn lzma_file_info_decoder(
    stream: &mut Stream,
    index_ptr: *mut *mut liblzma_sys::lzma_index,
    memlimit: u64,
    file_size: u64,
) -> Result<()> {
    // SAFETY: The stream is valid and not already initialized.
    // The index_ptr will be populated when decoding completes successfully.
    let ret = unsafe {
        liblzma_sys::lzma_file_info_decoder(stream.lzma_stream(), index_ptr, memlimit, file_size)
    };
    result_from_lzma_ret(ret, ())
}

/// Initializes an `lzma_index_iter` for traversing an index.
pub(crate) fn lzma_index_iter_init(iter: &mut liblzma_sys::lzma_index_iter, index: &Index) {
    // SAFETY: Both `iter` and `index` are valid and properly initialized.
    // The `iter` memory must be zeroed as required by liblzma.
    unsafe {
        liblzma_sys::lzma_index_iter_init(iter, index.as_ptr());
    }
}

/// Free an `lzma_index` previously allocated by liblzma.
pub(crate) fn lzma_index_end(
    index: *mut liblzma_sys::lzma_index,
    allocator: Option<&crate::stream::LzmaAllocator>,
) {
    let allocator_ptr = allocator.map_or(std::ptr::null(), crate::stream::LzmaAllocator::as_ptr);
    // SAFETY: Callers pass NULL or an index allocated by liblzma with `allocator` that they
    // own and don't use afterwards.
    unsafe { liblzma_sys::lzma_index_end(index, allocator_ptr) };
}

/// Advance the given `lzma_index_iter` to the next entry using the provided mode.
///
/// # Returns
///
/// `true` if the iterator points to an entry, `false` at the end.
pub(crate) fn lzma_index_iter_next(iter: &mut IndexIterator, mode: IndexIterMode) -> bool {
    // SAFETY: `iter` points to a valid iterator and `mode` is a trusted enum.
    unsafe {
        // liblzma returns zero (0) for "success" (i.e., valid entry found) and nonzero for "end".
        liblzma_sys::lzma_index_iter_next(iter.as_mut_raw(), mode.into()) == 0
    }
}

/// Returns the number of streams present in the given `Index`.
pub(crate) fn lzma_index_stream_count(index: &Index) -> u64 {
    // SAFETY: The index pointer is valid and owned by the caller.
    unsafe { liblzma_sys::lzma_index_stream_count(index.as_ptr()) }
}

/// Returns the number of blocks present in the given `Index`.
pub(crate) fn lzma_index_block_count(index: &Index) -> u64 {
    // SAFETY: The index pointer is valid and owned by the caller.
    unsafe { liblzma_sys::lzma_index_block_count(index.as_ptr()) }
}

/// Returns the total compressed file size tracked by the given `Index`.
pub(crate) fn lzma_index_file_size(index: &Index) -> u64 {
    // SAFETY: The index pointer is valid and owned by the caller.
    unsafe { liblzma_sys::lzma_index_file_size(index.as_ptr()) }
}

/// Returns the total uncompressed size tracked by the given `Index`.
pub(crate) fn lzma_index_uncompressed_size(index: &Index) -> u64 {
    // SAFETY: The index pointer is valid and owned by the caller.
    unsafe { liblzma_sys::lzma_index_uncompressed_size(index.as_ptr()) }
}

/// Returns the approximate memory usage of the given `Index` in bytes.
pub(crate) fn lzma_index_memused(index: &Index) -> u64 {
    // SAFETY: The index pointer is valid and owned by the caller.
    unsafe { liblzma_sys::lzma_index_memused(index.as_ptr()) }
}

/// Returns a bitmask of integrity checks found in the given `Index`.
pub(crate) fn lzma_index_checks(index: &Index) -> u32 {
    // SAFETY: The index pointer is valid and owned by the caller.
    unsafe { liblzma_sys::lzma_index_checks(index.as_ptr()) }
}

/// Decode XZ Stream Header flags into a Rust structure.
pub(crate) fn decode_stream_header_flags(
    input: &[u8; crate::stream::HEADER_SIZE],
) -> Result<StreamFlags> {
    // SAFETY: `lzma_stream_flags` is a plain C struct; all-zero initialization is valid.
    let mut raw: liblzma_sys::lzma_stream_flags = unsafe { std::mem::zeroed() };
    // SAFETY: `raw` is a valid out-pointer and `input` points to
    // `LZMA_STREAM_HEADER_SIZE` bytes.
    let ret =
        unsafe { liblzma_sys::lzma_stream_header_decode(ptr::from_mut(&mut raw), input.as_ptr()) };
    result_from_lzma_ret(ret, ())?;

    // SAFETY: `raw` is initialized by liblzma.
    unsafe { StreamFlags::from_raw(ptr::from_ref(&raw)) }.ok_or(Error::OptionsError)
}

/// Decode XZ Stream Footer flags.
pub(crate) fn decode_stream_footer_flags(
    input: &[u8; crate::stream::HEADER_SIZE],
) -> Result<StreamFlags> {
    // SAFETY: `lzma_stream_flags` is a plain C struct; all-zero initialization is valid.
    let mut flags: liblzma_sys::lzma_stream_flags = unsafe { std::mem::zeroed() };
    // SAFETY:
    // - `flags` is a valid out-pointer for liblzma to write to.
    // - `input.as_ptr()` points to exactly `LZMA_STREAM_HEADER_SIZE` bytes.
    let ret = unsafe {
        liblzma_sys::lzma_stream_footer_decode(ptr::from_mut(&mut flags), input.as_ptr())
    };
    result_from_lzma_ret(ret, ())?;

    // SAFETY: `flags` is initialized by liblzma.
    unsafe { StreamFlags::from_raw(ptr::from_ref(&flags)) }.ok_or(Error::OptionsError)
}

/// Decode and compare Stream Header and Stream Footer flags.
pub(crate) fn compare_stream_header_footer(
    header: &[u8; crate::stream::HEADER_SIZE],
    footer: &[u8; crate::stream::HEADER_SIZE],
) -> Result<()> {
    // SAFETY: `lzma_stream_flags` is a plain C struct; all-zero initialization is valid.
    let mut hdr: liblzma_sys::lzma_stream_flags = unsafe { std::mem::zeroed() };
    // SAFETY: Same as above.
    let mut ftr: liblzma_sys::lzma_stream_flags = unsafe { std::mem::zeroed() };
    // SAFETY:
    // - `hdr` is a valid out-pointer for liblzma to write to.
    // - `header.as_ptr()` points to exactly `LZMA_STREAM_HEADER_SIZE` bytes.
    let ret =
        unsafe { liblzma_sys::lzma_stream_header_decode(ptr::from_mut(&mut hdr), header.as_ptr()) };
    result_from_lzma_ret(ret, ())?;

    // SAFETY:
    // - `ftr` is a valid out-pointer for liblzma to write to.
    // - `footer.as_ptr()` points to exactly `LZMA_STREAM_HEADER_SIZE` bytes.
    let ret =
        unsafe { liblzma_sys::lzma_stream_footer_decode(ptr::from_mut(&mut ftr), footer.as_ptr()) };
    result_from_lzma_ret(ret, ())?;

    // SAFETY: Both pointers are valid for the duration of the call.
    let ret =
        unsafe { liblzma_sys::lzma_stream_flags_compare(ptr::from_ref(&hdr), ptr::from_ref(&ftr)) };
    result_from_lzma_ret(ret, ())
}

/// Decode an XZ Index field from a buffer.
///
/// Returns the decoded [`Index`] and the number of bytes consumed. The
/// returned [`Index`] keeps `allocator` and releases its memory through it.
pub(crate) fn decode_xz_index_field(
    memlimit: &mut u64,
    input: &[u8],
    allocator: Option<&crate::stream::LzmaAllocator>,
) -> Result<(Index, usize)> {
    let allocator_ptr = allocator.map_or(std::ptr::null(), crate::stream::LzmaAllocator::as_ptr);
    let mut index_ptr: *mut liblzma_sys::lzma_index = ptr::null_mut();
    let mut in_pos: usize = 0;

    // SAFETY:
    // - `index_ptr` is a valid out-pointer for liblzma to write to.
    // - `memlimit` is a valid in/out pointer; liblzma may update it on
    //   `LZMA_MEMLIMIT_ERROR`.
    // - `allocator_ptr` is either NULL (use malloc/free) or points to a valid
    //   liblzma allocator vtable for the duration of the call.
    // - `input.as_ptr()` points to `input.len()` readable bytes.
    // - `in_pos` is a valid out-pointer; liblzma updates it on success.
    let ret = unsafe {
        liblzma_sys::lzma_index_buffer_decode(
            ptr::from_mut(&mut index_ptr),
            ptr::from_mut(memlimit),
            allocator_ptr,
            input.as_ptr(),
            ptr::from_mut(&mut in_pos),
            input.len(),
        )
    };
    result_from_lzma_ret(ret, ())?;

    // SAFETY: On success liblzma returns an index allocated with `allocator`; ownership moves
    // to `Index`.
    let index = unsafe { Index::from_raw(index_ptr, allocator.cloned()).ok_or(Error::MemError)? };
    Ok((index, in_pos))
}

/// Encode an [`Index`] into the raw XZ Index field bytes stored in a Stream.
pub(crate) fn encode_xz_index_field(index: &Index) -> Result<Vec<u8>> {
    // SAFETY: `index.as_ptr()` is a valid liblzma index pointer for shared access.
    let encoded_size = usize::try_from(unsafe { liblzma_sys::lzma_index_size(index.as_ptr()) })
        .map_err(|_| Error::MemError)?;
    let mut encoded = vec![0u8; encoded_size];
    let mut out_pos = 0usize;

    // SAFETY:
    // - `index.as_ptr()` remains valid for the duration of the call.
    // - `encoded.as_mut_ptr()` points to `encoded.len()` writable bytes.
    // - `out_pos` is a valid out-pointer updated by liblzma on success.
    let ret = unsafe {
        liblzma_sys::lzma_index_buffer_encode(
            index.as_ptr(),
            encoded.as_mut_ptr(),
            ptr::from_mut(&mut out_pos),
            encoded.len(),
        )
    };
    result_from_lzma_ret(ret, ())?;
    encoded.truncate(out_pos);
    Ok(encoded)
}

/// Set Stream Flags for the last Stream in an index.
pub(crate) fn lzma_index_stream_flags(index: &mut Index, flags: &StreamFlags) -> Result<()> {
    let raw = flags.to_raw();
    // SAFETY:
    // - `index.as_mut_ptr()` is a valid pointer to an `lzma_index` owned by `Index`.
    // - `raw` is a properly initialized `lzma_stream_flags` value.
    let ret = unsafe { liblzma_sys::lzma_index_stream_flags(index.as_mut_ptr(), &raw const raw) };
    result_from_lzma_ret(ret, ())
}

/// Set Stream Padding for the last Stream in an index.
pub(crate) fn lzma_index_stream_padding(index: &mut Index, padding: u64) -> Result<()> {
    // SAFETY: `index` is valid. `padding` is validated by liblzma.
    let ret = unsafe { liblzma_sys::lzma_index_stream_padding(index.as_mut_ptr(), padding) };
    result_from_lzma_ret(ret, ())
}

/// Return the total size of a Stream represented by the index.
pub(crate) fn lzma_index_stream_size(index: &Index) -> u64 {
    // SAFETY: The index pointer is valid and owned by the caller.
    unsafe { liblzma_sys::lzma_index_stream_size(index.as_ptr()) }
}

/// Concatenate two indexes.
pub(crate) fn lzma_index_cat(
    dest: &mut Index,
    src: &mut Index,
    allocator: Option<&crate::stream::LzmaAllocator>,
) -> Result<()> {
    let allocator_ptr = allocator.map_or(std::ptr::null(), crate::stream::LzmaAllocator::as_ptr);
    // SAFETY:
    // - `dest.as_mut_ptr()` and `src.as_mut_ptr()` are valid pointers to `lzma_index`
    //   instances for the duration of the call.
    // - `allocator_ptr` is either NULL (use malloc/free) or points to a valid allocator
    //   vtable. It must be compatible with how `src` was allocated.
    //
    // Note: On success, liblzma frees/moves the contents of `src` into `dest`, and any
    // iterators to `src` become invalid.
    let ret =
        unsafe { liblzma_sys::lzma_index_cat(dest.as_mut_ptr(), src.as_mut_ptr(), allocator_ptr) };
    result_from_lzma_ret(ret, ())
}

/// Estimate decoder memory usage for a given compression preset.
#[allow(dead_code)]
pub(crate) fn lzma_easy_decoder_memusage(level: encoder::options::Compression) -> u64 {
    // SAFETY: The compression level is validated by the type system and converted safely.
    unsafe { liblzma_sys::lzma_easy_decoder_memusage(level.to_preset()) }
}

/// Update the runtime memory limit of a decoder stream.
pub(crate) fn lzma_memlimit_set(memlimit: u64, stream: &mut Stream) -> Result<()> {
    // SAFETY: The stream is assumed to be valid and initialized by liblzma.
    let ret = unsafe { liblzma_sys::lzma_memlimit_set(stream.lzma_stream(), memlimit) };
    result_from_lzma_ret(ret, ())
}

/// Query the current memory usage of a coder stream via `lzma_memusage`.
pub(crate) fn lzma_memusage(stream: &Stream) -> u64 {
    // SAFETY: The stream is valid; liblzma only reads it and returns 0 if the stream has no
    // coder that tracks its memory usage.
    unsafe { liblzma_sys::lzma_memusage(stream.as_lzma_stream()) }
}

/// Query how much input a coder stream has processed and how much output it has produced
/// via `lzma_get_progress`, returned as `(progress_in, progress_out)`.
pub(crate) fn lzma_get_progress(stream: &mut Stream) -> (u64, u64) {
    let mut progress_in = 0;
    let mut progress_out = 0;
    // SAFETY: The stream is valid and initialized by liblzma, and the pointers point to
    // live `u64` values. liblzma only reads the stream (the multi-threaded coders lock their
    // own mutexes to read the progress of their threads) and falls back to `total_in` and
    // `total_out` for coders that don't track their progress separately.
    unsafe {
        liblzma_sys::lzma_get_progress(stream.lzma_stream(), &mut progress_in, &mut progress_out);
    }
    (progress_in, progress_out)
}

/// Returns the size of the Check field for the given check ID, or `u32::MAX` if the ID is
/// greater than `LZMA_CHECK_ID_MAX`.
pub(crate) fn lzma_check_size(check_id: u32) -> u32 {
    // SAFETY: `lzma_check_size` is a pure function that only inspects the passed check ID.
    unsafe { liblzma_sys::lzma_check_size(check_id_to_raw(check_id)) }
}

/// `LZMA_VLI_UNKNOWN`, which marks an unknown size or the end of a filter chain.
const LZMA_VLI_UNKNOWN: u64 = u64::MAX;

/// `LZMA_STR_DECODER` flag of `lzma_str_from_filters`: include the options needed for
/// decoding.
const LZMA_STR_DECODER: u32 = 0x20;

/// `LZMA_STR_GETOPT_LONG` flag of `lzma_str_from_filters`: use the syntax of `xz` long
/// command line options.
const LZMA_STR_GETOPT_LONG: u32 = 0x40;

/// The allocator passed to liblzma for the memory that liblzma hands over to this crate to
/// free: decoded filter options and the strings of the `lzma_str_*` functions.
///
/// liblzma's default allocator is the `malloc` of the C runtime that liblzma is linked with,
/// which on Windows isn't necessarily the C runtime of this crate when liblzma is a system
/// DLL, so this crate couldn't safely free that memory itself. With this allocator, liblzma
/// allocates the memory with `StdAllocator`, and this crate frees it with `owned_free`.
///
/// It is a `const` rather than a `static` because `lzma_allocator` holds a raw pointer and
/// so isn't `Sync`; that is fine since liblzma uses the allocator only during the call it
/// is passed to and doesn't keep the pointer afterwards.
const OWNED_ALLOCATOR: liblzma_sys::lzma_allocator = liblzma_sys::lzma_allocator {
    alloc: Some(owned_alloc),
    free: Some(owned_free),
    opaque: ptr::null_mut(),
};

#[cfg(test)]
thread_local! {
    /// The numbers of the blocks that `owned_alloc` has allocated and that `owned_free` has
    /// freed on this thread.
    static OWNED_ALLOCATIONS: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((0, 0)) };
}

/// Count an allocation (`alloc` is true) or a free of the non-NULL `block` in
/// `OWNED_ALLOCATIONS`.
#[cfg(test)]
fn record_owned_block(block: *mut c_void, alloc: bool) {
    if !block.is_null() {
        OWNED_ALLOCATIONS.with(|counts| {
            let (allocs, frees) = counts.get();
            counts.set(if alloc {
                (allocs + 1, frees)
            } else {
                (allocs, frees + 1)
            });
        });
    }
}

/// The `alloc` function of `OWNED_ALLOCATOR`.
extern "C" fn owned_alloc(_opaque: *mut c_void, nmemb: usize, size: usize) -> *mut c_void {
    let block = StdAllocator.alloc(nmemb, size);
    #[cfg(test)]
    record_owned_block(block, true);
    block
}

/// The `free` function of `OWNED_ALLOCATOR`.
///
/// # Safety
///
/// `block` must be NULL or a pointer returned by `owned_alloc` that hasn't been freed yet.
unsafe extern "C" fn owned_free(_opaque: *mut c_void, block: *mut c_void) {
    #[cfg(test)]
    record_owned_block(block, false);
    // SAFETY: The caller guarantees that `block` is NULL or was allocated by `owned_alloc`,
    // which allocates with `StdAllocator`.
    unsafe { StdAllocator.free(block) };
}

/// A filter chain array for liblzma to fill in with filter options allocated with
/// `OWNED_ALLOCATOR`, which are freed on drop.
struct DecodedFilters([liblzma_sys::lzma_filter; liblzma_sys::LZMA_FILTERS_MAX as usize + 1]);

impl DecodedFilters {
    /// Create an empty filter chain.
    fn new() -> Self {
        Self(
            [liblzma_sys::lzma_filter {
                id: LZMA_VLI_UNKNOWN,
                options: ptr::null_mut(),
            }; liblzma_sys::LZMA_FILTERS_MAX as usize + 1],
        )
    }

    /// Return the Filter IDs of the chain, which is terminated by `LZMA_VLI_UNKNOWN`.
    fn ids(&self) -> Vec<u64> {
        self.0
            .iter()
            .map(|filter| filter.id)
            .take_while(|&id| id != LZMA_VLI_UNKNOWN)
            .collect()
    }
}

impl Drop for DecodedFilters {
    fn drop(&mut self) {
        // SAFETY: The array is terminated by `LZMA_VLI_UNKNOWN`, and the options of the
        // filters before it are either NULL or were allocated by liblzma with
        // `OWNED_ALLOCATOR`.
        unsafe {
            liblzma_sys::lzma_filters_free(self.0.as_mut_ptr(), ptr::from_ref(&OWNED_ALLOCATOR));
        };
    }
}

/// Decode a Block Header the way `xz --list` does: `lzma_block_header_decode`, then
/// `lzma_block_compressed_size` to validate the sizes, and `lzma_raw_decoder_memusage` and
/// `lzma_str_from_filters` to describe the filter chain.
pub(crate) fn lzma_block_header_decode(
    input: &[u8],
    check_id: u32,
    unpadded_size: u64,
) -> Result<BlockHeader> {
    // A zero size byte would be the Index Indicator instead.
    let size_byte = match input.first() {
        Some(&size_byte) if size_byte != 0 => size_byte,
        _ => return Err(Error::DataError),
    };
    // This is `lzma_block_header_size_decode`, which is a macro.
    let header_size = (u32::from(size_byte) + 1) * 4;
    if header_size as usize > input.len() {
        return Err(Error::DataError);
    }

    let mut filters = DecodedFilters::new();
    // SAFETY: `lzma_block` is a plain C struct; all-zero initialization is valid.
    let mut block: liblzma_sys::lzma_block = unsafe { std::mem::zeroed() };
    block.version = 0;
    block.header_size = header_size;
    block.check = check_id_to_raw(check_id);
    block.filters = filters.0.as_mut_ptr();

    // SAFETY: `block` is initialized and its filter array has room for
    // `LZMA_FILTERS_MAX + 1` filters. `input` holds at least `header_size` bytes, which is
    // how many liblzma reads. The filter options are allocated with `OWNED_ALLOCATOR`.
    let ret = unsafe {
        liblzma_sys::lzma_block_header_decode(
            ptr::from_mut(&mut block),
            ptr::from_ref(&OWNED_ALLOCATOR),
            input.as_ptr(),
        )
    };
    result_from_lzma_ret(ret, ())?;

    let has_compressed_size = block.compressed_size != LZMA_VLI_UNKNOWN;
    let uncompressed_size =
        (block.uncompressed_size != LZMA_VLI_UNKNOWN).then_some(block.uncompressed_size);

    // SAFETY: `block` has been initialized by `lzma_block_header_decode`.
    let ret = unsafe {
        liblzma_sys::lzma_block_compressed_size(ptr::from_mut(&mut block), unpadded_size)
    };
    result_from_lzma_ret(ret, ())?;

    // SAFETY: `filters` is a filter chain decoded by liblzma, terminated by
    // `LZMA_VLI_UNKNOWN`.
    let decoder_memusage = unsafe { liblzma_sys::lzma_raw_decoder_memusage(filters.0.as_ptr()) };

    let mut chain: *mut std::os::raw::c_char = ptr::null_mut();
    // SAFETY: `chain` is a valid out-pointer and `filters` is a filter chain decoded by
    // liblzma, terminated by `LZMA_VLI_UNKNOWN`.
    let ret = unsafe {
        liblzma_sys::lzma_str_from_filters(
            ptr::from_mut(&mut chain),
            filters.0.as_ptr(),
            LZMA_STR_DECODER | LZMA_STR_GETOPT_LONG,
            ptr::from_ref(&OWNED_ALLOCATOR),
        )
    };
    result_from_lzma_ret(ret, ())?;
    // SAFETY: On success, liblzma has set `chain` to a string allocated with
    // `OWNED_ALLOCATOR`.
    let filter_chain = unsafe { take_allocated_string(chain) };

    Ok(BlockHeader {
        header_size,
        has_compressed_size,
        uncompressed_size,
        compressed_size: block.compressed_size,
        filter_ids: filters.ids(),
        decoder_memusage,
        filter_chain,
    })
}

/// Copies a NUL-terminated string that liblzma has allocated with `OWNED_ALLOCATOR` and frees
/// it.
///
/// # Safety
///
/// `string` must be a non-NULL pointer to a NUL-terminated string allocated by liblzma with
/// `OWNED_ALLOCATOR`, which must not be used afterwards.
unsafe fn take_allocated_string(string: *mut std::os::raw::c_char) -> String {
    // SAFETY: The caller guarantees that `string` is a valid NUL-terminated string allocated
    // with `OWNED_ALLOCATOR` that nothing else frees.
    unsafe {
        let copy = std::ffi::CStr::from_ptr(string)
            .to_string_lossy()
            .into_owned();
        owned_free(ptr::null_mut(), string.cast());
        copy
    }
}

/// `LZMA_STR_ALL_FILTERS` flag of `lzma_str_to_filters`: accept also the filters that can't
/// be used in the `.xz` format, which is LZMA1.
const LZMA_STR_ALL_FILTERS: u32 = 0x01;

/// `LZMA_STR_ENCODER` flag of `lzma_str_list_filters` and `lzma_str_from_filters`: list or
/// include the options of the encoders.
const LZMA_STR_ENCODER: u32 = 0x10;

/// Parse a filter chain or a preset in the syntax of `xz --filters` with
/// `lzma_str_to_filters`.
///
/// Only the filters that can be used in the `.xz` format are accepted unless `all_filters`.
///
/// # Errors
///
/// Returns liblzma's message about the error and its position in `input` in bytes.
pub(crate) fn lzma_str_to_filters(
    input: &std::ffi::CStr,
    all_filters: bool,
) -> std::result::Result<Vec<encoder::options::FilterConfig>, (String, usize)> {
    let flags = if all_filters { LZMA_STR_ALL_FILTERS } else { 0 };
    let mut filters = DecodedFilters::new();
    let mut error_pos: std::os::raw::c_int = 0;
    // SAFETY: `input` is NUL-terminated, `error_pos` is a valid out-pointer and `filters` has
    // room for `LZMA_FILTERS_MAX + 1` filters. On success, liblzma allocates the filter
    // options with `OWNED_ALLOCATOR`, which `DecodedFilters` frees on drop.
    let message = unsafe {
        liblzma_sys::lzma_str_to_filters(
            input.as_ptr(),
            ptr::from_mut(&mut error_pos),
            filters.0.as_mut_ptr(),
            flags,
            ptr::from_ref(&OWNED_ALLOCATOR),
        )
    };
    let position = usize::try_from(error_pos).unwrap_or(0);
    if !message.is_null() {
        // SAFETY: liblzma returns a statically allocated NUL-terminated message on error.
        let message = unsafe { std::ffi::CStr::from_ptr(message) };
        return Err((message.to_string_lossy().into_owned(), position));
    }

    // `FilterConfig` knows every filter liblzma 5.8 parses, so this can only fail with a newer
    // liblzma; the message uses liblzma's wording for an unknown filter.
    filters
        .0
        .iter()
        .take_while(|filter| filter.id != LZMA_VLI_UNKNOWN)
        // SAFETY: The filters were set by `lzma_str_to_filters`, so their options are NULL or
        // point to the options structure of the filter.
        .map(|filter| unsafe { encoder::options::FilterConfig::from_raw(filter) })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| ("Unknown filter name".to_string(), position))
}

/// Describe the filters that the encoder supports, and their options, with
/// `lzma_str_list_filters`, one filter per line, like `xz --filters-help`.
pub(crate) fn lzma_str_list_encoder_filters() -> Result<String> {
    let mut list: *mut std::os::raw::c_char = ptr::null_mut();
    // SAFETY: `list` is a valid out-pointer. `LZMA_VLI_UNKNOWN` asks for all filters.
    let ret = unsafe {
        liblzma_sys::lzma_str_list_filters(
            ptr::from_mut(&mut list),
            LZMA_VLI_UNKNOWN,
            LZMA_STR_ENCODER,
            ptr::from_ref(&OWNED_ALLOCATOR),
        )
    };
    result_from_lzma_ret(ret, ())?;
    // SAFETY: On success, liblzma has set `list` to a string allocated with
    // `OWNED_ALLOCATOR`.
    Ok(unsafe { take_allocated_string(list) })
}

/// Describe the filter chain `filters` with `lzma_str_from_filters`, with the options of the
/// encoder in the syntax of `xz` long command line options, like `xz -vv` shows it.
pub(crate) fn lzma_str_from_encoder_filters(
    filters: &encoder::options::RawFilters,
) -> Result<String> {
    let mut chain: *mut std::os::raw::c_char = ptr::null_mut();
    // SAFETY: `chain` is a valid out-pointer, and `filters` is a filter chain terminated by
    // `LZMA_VLI_UNKNOWN` whose option buffers are alive, or NULL, which liblzma rejects.
    let ret = unsafe {
        liblzma_sys::lzma_str_from_filters(
            ptr::from_mut(&mut chain),
            filters.as_ptr(),
            LZMA_STR_ENCODER | LZMA_STR_GETOPT_LONG,
            ptr::from_ref(&OWNED_ALLOCATOR),
        )
    };
    result_from_lzma_ret(ret, ())?;
    // SAFETY: On success, liblzma has set `chain` to a string allocated with
    // `OWNED_ALLOCATOR`.
    Ok(unsafe { take_allocated_string(chain) })
}

/// Change the filter chain of an encoder with `lzma_filters_update`.
///
/// liblzma copies the filter chain, but the copy is shallow: it still points to the option
/// buffers of `filters`, such as a preset dictionary, so on success the caller has to keep
/// `filters` alive until the encoder is ended.
pub(crate) fn lzma_filters_update(
    stream: &mut Stream,
    filters: &encoder::options::RawFilters,
) -> Result<()> {
    // SAFETY: The stream is valid and initialized by liblzma, which returns
    // `LZMA_PROG_ERROR` if its coder doesn't support changing the filter chain. `filters` is
    // a terminated filter chain whose option buffers the caller keeps valid for as long as
    // the encoder may use them.
    let ret = unsafe { liblzma_sys::lzma_filters_update(stream.lzma_stream(), filters.as_ptr()) };
    result_from_lzma_ret(ret, ())
}

/// Returns `true` if the linked liblzma supports the given check ID.
pub(crate) fn lzma_check_is_supported(check_id: u32) -> bool {
    // SAFETY: `lzma_check_is_supported` is a pure function that doesn't keep the
    // pointer; it only inspects the passed check ID.
    unsafe { liblzma_sys::lzma_check_is_supported(check_id_to_raw(check_id)) != 0 }
}

/// Returns the amount of physical memory (RAM) in bytes, or 0 if it cannot be determined.
///
/// The liblzma built by the `liblzma-sys` crate doesn't enable the detection of liblzma on
/// Unix, so the amount is then queried here.
pub(crate) fn lzma_physmem() -> u64 {
    // SAFETY: `lzma_physmem` takes no arguments and has no preconditions.
    match unsafe { liblzma_sys::lzma_physmem() } {
        0 => sysconf_physmem().unwrap_or(0),
        bytes => bytes,
    }
}

/// Queries the amount of physical memory with `sysconf`, as liblzma does.
#[cfg(unix)]
fn sysconf_physmem() -> Option<u64> {
    // SAFETY: `sysconf` has no preconditions; it returns -1 for unsupported names.
    let (page_size, pages) = unsafe {
        (
            libc::sysconf(libc::_SC_PAGESIZE),
            libc::sysconf(libc::_SC_PHYS_PAGES),
        )
    };
    u64::try_from(page_size)
        .ok()?
        .checked_mul(u64::try_from(pages).ok()?)
}

/// liblzma detects the memory of other systems itself.
#[cfg(not(unix))]
fn sysconf_physmem() -> Option<u64> {
    None
}

/// Returns the number of processor threads, or 0 if it cannot be determined.
///
/// As with [`lzma_physmem`], falls back to a query of our own.
pub(crate) fn lzma_cputhreads() -> u32 {
    // SAFETY: `lzma_cputhreads` takes no arguments and has no preconditions.
    match unsafe { liblzma_sys::lzma_cputhreads() } {
        0 => std::thread::available_parallelism().map_or(0, |threads| {
            u32::try_from(threads.get()).unwrap_or(u32::MAX)
        }),
        threads => threads,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `f` and asserts that liblzma has allocated memory with `OWNED_ALLOCATOR` while it
    /// ran, all of which has been freed by the time it returned.
    fn assert_owned_allocations_freed<T>(f: impl FnOnce() -> T) -> T {
        let (allocs_before, frees_before) = OWNED_ALLOCATIONS.with(std::cell::Cell::get);
        let value = f();
        let (allocs_after, frees_after) = OWNED_ALLOCATIONS.with(std::cell::Cell::get);
        let allocs = allocs_after - allocs_before;
        assert!(allocs > 0, "liblzma didn't allocate with OWNED_ALLOCATOR");
        assert_eq!(frees_after - frees_before, allocs);
        value
    }

    /// Test that the LZMA1 options decoded from properties are allocated and freed with
    /// `OWNED_ALLOCATOR`.
    #[test]
    fn lzma1_properties_decode_uses_owned_allocator() {
        let props = [0x5D, 0x00, 0x00, 0x80, 0x00];
        let properties = assert_owned_allocations_freed(|| lzma_lzma1_properties_decode(&props));
        let properties = properties.unwrap();
        assert_eq!(properties.dict_size, 8 << 20);
        assert_eq!((properties.lc, properties.lp, properties.pb), (3, 0, 2));
    }

    /// Test that the filter options and the filter chain string of a decoded Block Header are
    /// allocated and freed with `OWNED_ALLOCATOR`.
    #[test]
    fn block_header_decode_uses_owned_allocator() {
        // One LZMA2 filter with an 8 MiB dictionary and no size fields.
        let mut header = vec![0x02, 0x00, 0x21, 0x01, 0x16, 0x00, 0x00, 0x00];
        // SAFETY: `header` is valid for reads of `header.len()` bytes.
        let crc = unsafe { liblzma_sys::lzma_crc32(header.as_ptr(), header.len(), 0) };
        header.extend_from_slice(&crc.to_le_bytes());

        let block = assert_owned_allocations_freed(|| lzma_block_header_decode(&header, 0, 112));
        let block = block.unwrap();
        assert_eq!(block.header_size, 12);
        assert_eq!(block.compressed_size, 100);
        assert_eq!(block.filter_chain, "--lzma2=dict=8MiB");
    }

    /// Test that the filter options parsed from a string are allocated and freed with
    /// `OWNED_ALLOCATOR`, also when liblzma rejects a later part of the string.
    #[test]
    fn str_to_filters_uses_owned_allocator() {
        let chain = c"x86 lzma2:preset=1";
        let filters = assert_owned_allocations_freed(|| lzma_str_to_filters(chain, false));
        assert_eq!(filters.unwrap().len(), 2);

        let chain = c"delta:dist=2 lzma2:foo=1";
        let error = assert_owned_allocations_freed(|| lzma_str_to_filters(chain, false));
        assert!(error.is_err());
    }

    /// Test that the strings of `lzma_str_list_filters` and `lzma_str_from_filters` are
    /// allocated and freed with `OWNED_ALLOCATOR`.
    #[test]
    fn str_functions_use_owned_allocator() {
        let help = assert_owned_allocations_freed(lzma_str_list_encoder_filters).unwrap();
        assert!(help.lines().any(|line| line.starts_with("lzma2:")));

        let filters = encoder::options::prepare_filters(&[encoder::options::FilterConfig {
            filter_type: encoder::options::FilterType::Lzma2,
            options: None,
        }]);
        let chain =
            assert_owned_allocations_freed(|| lzma_str_from_encoder_filters(&filters)).unwrap();
        assert!(chain.starts_with("--lzma2="));
    }
}
