//! The system allocator and the allocation APIs shared with `alloc`.

pub use crate::alloc_crate::alloc::*;
use core::ptr::NonNull;

/// The allocator provided by the operating system.
#[derive(Clone, Copy, Debug, Default)]
pub struct System;

// SAFETY: the system allocation routines honor the supplied layouts. The
// aligned pointer returned for an empty block has no allocation to free.
unsafe impl Allocator for System {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let size = layout.size();
        let pointer = if size == 0 {
            layout.dangling_ptr()
        } else {
            // SAFETY: this branch supplies a nonzero layout.
            NonNull::new(unsafe { GlobalAlloc::alloc(self, layout) }).ok_or(AllocError)?
        };
        Ok(NonNull::slice_from_raw_parts(pointer, size))
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        if layout.size() != 0 {
            // SAFETY: the caller transfers a live allocation from System.
            unsafe { GlobalAlloc::dealloc(self, ptr.as_ptr(), layout) };
        }
    }
}

// SAFETY: The allocation functions use the system allocator and honor the
// size, alignment and ownership requirements of GlobalAlloc.
unsafe impl GlobalAlloc for System {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller provides a nonzero allocation layout.
        unsafe { __system_alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller provides a nonzero allocation layout.
        unsafe { __system_alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: The caller provides a live block allocated by System.
        unsafe { __system_dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: The caller provides a live block and a valid new size.
        unsafe { __system_realloc(pointer, layout, new_size) }
    }
}
