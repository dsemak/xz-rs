//! Raw buffer implementation with custom memory management.

use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::Arc;

use crate::error::Error;
use crate::error::Result;

use super::allocator::{Allocator, GlobalAllocator};
use super::deallocator::{noop_deallocator, vec_deallocator, Deallocator};

/// Fixed-size byte buffer whose memory is released by a [`Deallocator`] on drop.
pub struct Buffer {
    /// Start of the memory.
    ptr: NonNull<u8>,
    /// Size of the memory in bytes.
    capacity: usize,
    /// Releases the memory on drop.
    deallocator: Arc<dyn Deallocator>,
}

impl Buffer {
    /// Creates a buffer that takes ownership of `capacity` bytes at `ptr`.
    ///
    /// # Safety
    ///
    /// - `ptr` points to an allocation of at least `capacity` bytes, all initialized, since
    ///   the buffer exposes them through safe slices.
    /// - `deallocator` can release that allocation.
    /// - No other code accesses or releases the memory while the buffer lives.
    pub unsafe fn from_raw_parts(
        ptr: NonNull<u8>,
        capacity: usize,
        deallocator: Arc<dyn Deallocator>,
    ) -> Self {
        Self {
            ptr,
            capacity,
            deallocator,
        }
    }

    /// Allocates a buffer of `capacity` bytes with `allocator`.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if allocation fails.
    pub fn with_allocator<A: Allocator>(allocator: &A, capacity: usize) -> Result<Self> {
        allocator.allocate(capacity)
    }

    /// Allocates a zero-filled buffer of `capacity` bytes with the global allocator.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if allocation fails.
    pub fn new(capacity: usize) -> Result<Self> {
        Self::with_allocator(&GlobalAllocator, capacity)
    }

    /// Returns the size of the buffer in bytes.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns the whole buffer as a slice.
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `from_raw_parts` guarantees `capacity` initialized bytes owned by `self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.capacity) }
    }

    /// Returns the whole buffer as a mutable slice.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: As in `as_slice`; `&mut self` makes the access exclusive.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.capacity) }
    }

    /// Takes over the memory of `vec` without copying.
    ///
    /// The buffer spans the whole capacity of the vector; the spare capacity is zero-filled
    /// first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::AllocationFailed`] if the vector has a null pointer, which a vector
    /// with a non-zero capacity never has.
    pub fn from_vec(mut vec: Vec<u8>) -> Result<Self> {
        if vec.capacity() == 0 {
            return Ok(Self::default());
        }

        // Initialize the spare capacity, which the buffer exposes through safe slices.
        // This never reallocates since the new length equals the capacity.
        vec.resize(vec.capacity(), 0);

        let mut vec = ManuallyDrop::new(vec);
        let ptr = NonNull::new(vec.as_mut_ptr()).ok_or_else(|| Error::AllocationFailed {
            capacity: vec.capacity(),
        })?;

        let deallocator = Arc::new(vec_deallocator);

        // SAFETY: The pointer and capacity come from a fully initialized vector that won't be
        // dropped, and `vec_deallocator` releases it as a vector.
        Ok(unsafe { Self::from_raw_parts(ptr, vec.capacity(), deallocator) })
    }
}

impl Deref for Buffer {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl DerefMut for Buffer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut_slice()
    }
}

impl Default for Buffer {
    /// Creates an empty buffer that owns no memory.
    fn default() -> Self {
        let deallocator = Arc::new(noop_deallocator);
        // SAFETY: A dangling pointer is valid for zero bytes, and nothing is released.
        unsafe { Self::from_raw_parts(NonNull::dangling(), 0, deallocator) }
    }
}

// SAFETY: The buffer owns its memory exclusively and the deallocator is `Send + Sync`.
unsafe impl Send for Buffer {}

// SAFETY: Shared access only reads the bytes, and the deallocator is `Send + Sync`.
unsafe impl Sync for Buffer {}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.deallocator.deallocate(self.ptr, self.capacity);
    }
}
