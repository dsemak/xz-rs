//! Streaming XZ and LZMA compression and decompression on top of liblzma.
//!
//! The crate wraps [`lzma_safe`] in synchronous and asynchronous pipelines that move data
//! between a reader and a writer. It supports `.xz`, legacy `.lzma` and raw streams,
//! multi-threaded coding, memory usage limits and format auto-detection.
//!
//! ## Quick Start
//!
//! ### Synchronous Compression
//!
//! ```rust
//! use std::io::Cursor;
//!
//! use xz_pipeline::{
//!     options::CompressionOptions,
//!     pipeline::compress,
//! };
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let input = b"The quick brown fox jumps over the lazy dog";
//! let mut output = Vec::new();
//!
//! let options = CompressionOptions::default();
//! let summary = compress(
//!     &mut Cursor::new(input),
//!     &mut output,
//!     &options,
//! )?;
//!
//! println!("Compressed {} bytes to {} bytes",
//!          summary.bytes_read, summary.bytes_written);
//! # Ok(())
//! # }
//! ```
//!
//! ### Synchronous Decompression
//!
//! ```rust
//! use std::io::Cursor;
//!
//! use xz_pipeline::{
//!     options::CompressionOptions,
//!     options::DecompressionOptions,
//!     pipeline::compress,
//!     pipeline::decompress,
//! };
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let input = b"The quick brown fox jumps over the lazy dog";
//! let mut compressed_data = Vec::new();
//! let compress_options = CompressionOptions::default();
//! compress(&mut Cursor::new(input), &mut compressed_data, &compress_options)?;
//! let mut output = Vec::new();
//!
//! let options = DecompressionOptions::default();
//! let outcome = decompress(
//!     &mut Cursor::new(&compressed_data),
//!     &mut output,
//!     &options,
//! )?;
//! assert_eq!(output, input);
//!
//! println!("Decompressed {} bytes to {} bytes",
//!          outcome.bytes_read, outcome.bytes_written);
//! # Ok(())
//! # }
//! ```
//!
//! ### Asynchronous Processing
//!
//! ```rust
//! use std::io::Cursor;
//!
//! use xz_pipeline::{
//!     options::CompressionOptions,
//!     pipeline::compress_async,
//! };
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let input = b"The quick brown fox jumps over the lazy dog";
//! let mut output = Vec::new();
//!
//! let options = CompressionOptions::default();
//! let summary = compress_async(
//!     &mut Cursor::new(input),
//!     &mut output,
//!     &options,
//! ).await?;
//!
//! println!("Async compressed {} bytes", summary.bytes_read);
//! # Ok(())
//! # }
//! ```
//!
//! ## Configuration
//!
//! ### Compression Settings
//!
//! ```rust
//! use std::num::NonZeroU64;
//!
//! use lzma_safe::encoder::options::{Compression, IntegrityCheck};
//!
//! use xz_pipeline::{
//!     options::CompressionOptions,
//!     Threading,
//! };
//!
//! let options = CompressionOptions::default()
//!     .with_level(Compression::Level9)           // Maximum compression
//!     .with_threads(Threading::Exact(8))         // Use 8 threads
//!     .with_check(IntegrityCheck::Sha256)        // Strong integrity check
//!     .with_block_size(Some(NonZeroU64::new(16 * 1024 * 1024).unwrap())); // 16MB blocks
//! ```
//!
//! ### Secure Decompression
//!
//! ```rust
//! use xz_pipeline::{
//!     options::DecompressionOptions,
//!     config::DecodeMode,
//! };
//! use std::num::NonZeroU64;
//!
//! let options = DecompressionOptions::default()
//!     .with_memlimit(NonZeroU64::new(64 * 1024 * 1024).unwrap())     // 64MB soft limit
//!     .with_memlimit_stop(Some(NonZeroU64::new(128 * 1024 * 1024).unwrap())) // 128MB hard limit
//!     .with_mode(DecodeMode::Auto);                                   // Auto-detect format
//! ```
//!
//! ## Legacy `.lzma` (`LZMA_Alone`)
//!
//! The legacy `.lzma` container is supported for compatibility with older tooling:
//!
//! - Encoding uses LZMA1 only and is always single-threaded.
//! - The `.lzma` container doesn't store integrity checks (CRC/SHA).
//! - Custom filter chains are not supported for `.lzma`.

mod buffer;
mod error;
mod header;
mod io;
mod threading;

pub mod config;
pub mod file_info;
pub mod options;
pub mod pipeline;

pub use crate::error::{BackendError, Error, Result};
pub use crate::header::{
    is_known_decode_format, read_decode_format_probe_prefix, LZMA_ALONE_HEADER_SIZE,
    XZ_STREAM_HEADER_MAGIC, XZ_STREAM_HEADER_SIZE,
};
pub use crate::threading::{cpu_threads, Threading};
pub use buffer::{Allocator, Buffer, Deallocator, DeallocatorFn, GlobalAllocator};
pub use config::{DecompressionOutcome, DecompressionStatus, UnknownInputPolicy};
/// The LZMA1 options stored in the header of an `.lzma` file.
pub use lzma_safe::Lzma1Properties;
/// The version of the linked liblzma.
pub use lzma_safe::Version as LiblzmaVersion;

/// Returns `numerator / denominator` as a percentage rounded to one decimal place, or 0.0
/// if `denominator` is zero.
pub fn ratio(numerator: u64, denominator: u64) -> f64 {
    if denominator == 0 {
        return 0.0;
    }

    let denominator = u128::from(denominator);
    let numerator = u128::from(numerator);
    let scaled = numerator.saturating_mul(1000);
    let percent_tenths = (scaled + (denominator / 2)) / denominator;
    let percent_tenths_u32 = u32::try_from(percent_tenths).unwrap_or(u32::MAX);

    f64::from(percent_tenths_u32) / 10.0
}
