//! Buffer deallocation strategies for custom memory management.

use std::ptr::NonNull;

/// Releases the memory of a [`Buffer`](super::Buffer) when it is dropped.
pub trait Deallocator: Send + Sync {
    /// Releases `capacity` bytes at `ptr`.
    ///
    /// # Safety
    ///
    /// `ptr` and `capacity` must describe an allocation made by the matching allocator, and
    /// the memory must not be used afterwards.
    fn deallocate(&self, ptr: NonNull<u8>, capacity: usize);
}

/// Lets closures act as deallocators.
impl<T> Deallocator for T
where
    T: Fn(NonNull<u8>, usize) + Send + Sync,
{
    fn deallocate(&self, ptr: NonNull<u8>, capacity: usize) {
        self(ptr, capacity);
    }
}

/// Releases memory of a `Vec<u8>` by rebuilding and dropping the vector.
///
/// # Safety
///
/// `ptr` must come from a `Vec<u8>` with exactly this capacity.
pub fn vec_deallocator(ptr: NonNull<u8>, capacity: usize) {
    // SAFETY: The caller guarantees that `ptr` comes from a `Vec<u8>` of this capacity.
    // Length 0 means no elements are dropped.
    unsafe {
        let _ = Vec::from_raw_parts(ptr.as_ptr(), 0, capacity);
    }
}

/// Deallocator that does nothing, for buffers that own no memory.
pub fn noop_deallocator(_ptr: NonNull<u8>, _capacity: usize) {}

/// Trait object of a [`Deallocator`].
pub type DeallocatorFn = dyn Deallocator;
