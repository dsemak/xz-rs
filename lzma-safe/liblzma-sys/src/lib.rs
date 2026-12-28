//! Low-level FFI bindings for liblzma (XZ Utils).
//!
//! For a safe wrapper, use the `lzma-safe` crate.

#![allow(non_upper_case_globals)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(clippy::all)]

#[cfg(feature = "bindgen")]
include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

// Pre-generated bindings for builds without bindgen.
#[cfg(not(feature = "bindgen"))]
include!("lzma_bindings.rs");

/// Size of the legacy `LZMA_Alone` header in bytes.
pub const LZMA_ALONE_HEADER_SIZE: usize = 1 + 4 + 8;
