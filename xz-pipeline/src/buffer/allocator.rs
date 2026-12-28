//! Buffer allocation strategies backed by Rust's global allocator.

use std::alloc::{self, Layout};
use std::ptr::NonNull;
use std::sync::Arc;

use crate::error::{Error, Result};

use super::{deallocator::Deallocator, raw::Buffer};

/// Allocates the scratch buffers of the pipelines.
pub trait Allocator: Send + Sync {
    /// Allocates a zero-filled buffer of `capacity` bytes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::AllocationFailed`] if the memory cannot be allocated.
    fn allocate(&self, capacity: usize) -> Result<Buffer>;
}

/// Allocator backed by Rust's global allocator.
#[derive(Clone, Copy, Default)]
pub struct GlobalAllocator;

/// Deallocator that remembers the original layout used for allocation.
struct LayoutDeallocator {
    layout: Layout,
}

impl Deallocator for LayoutDeallocator {
    fn deallocate(&self, ptr: NonNull<u8>, _capacity: usize) {
        // SAFETY: `ptr` was allocated by `GlobalAllocator` with this layout.
        unsafe {
            alloc::dealloc(ptr.as_ptr(), self.layout);
        }
    }
}

impl Allocator for GlobalAllocator {
    fn allocate(&self, capacity: usize) -> Result<Buffer> {
        // A zero-sized layout must not be passed to the global allocator.
        if capacity == 0 {
            return Ok(Buffer::default());
        }

        let layout =
            Layout::array::<u8>(capacity).map_err(|_| Error::AllocationFailed { capacity })?;

        // SAFETY: `layout` has a non-zero size.
        let ptr = unsafe { alloc::alloc(layout) };
        let Some(ptr) = NonNull::new(ptr) else {
            return Err(Error::AllocationFailed { capacity });
        };

        // The buffer exposes its whole capacity through safe slices, so it must be initialized.
        // SAFETY: `ptr` points to a fresh allocation of `capacity` bytes.
        unsafe {
            ptr.as_ptr().write_bytes(0, capacity);
        }

        let deallocator = Arc::new(LayoutDeallocator { layout }) as Arc<dyn Deallocator>;

        // SAFETY: `ptr` is a fresh, initialized allocation of `capacity` bytes that
        // `LayoutDeallocator` releases with the same layout.
        let buffer = unsafe { Buffer::from_raw_parts(ptr, capacity, deallocator) };
        Ok(buffer)
    }
}
