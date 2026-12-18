//! Allocating memory through C's `malloc`, `realloc` and `free`, as
//! Rust's `System` allocator does on macOS: `posix_memalign` for an
//! alignment past `malloc`'s 16 bytes or past the size.

pub use core::alloc::{AllocError, Allocator, GlobalAlloc, Layout, LayoutErr, LayoutError};
use core::ptr::NonNull;

/// The default allocator used by the standard collections.
#[derive(Clone, Copy, Debug, Default)]
#[lang = "global_alloc_ty"]
pub struct Global;

/// Stable callers can use these methods with the default allocator.
pub(crate) trait AllocatorNightly: Allocator {}
impl AllocatorNightly for Global {}

impl Global {
    fn allocate_block(layout: Layout, zeroed: bool) -> Result<NonNull<[u8]>, AllocError> {
        let size = layout.size();
        let pointer = if size == 0 {
            layout.dangling_ptr()
        } else {
            // SAFETY: this branch supplies a valid layout with nonzero size.
            let raw = unsafe { if zeroed { alloc_zeroed(layout) } else { alloc(layout) } };
            NonNull::new(raw).ok_or(AllocError)?
        };
        Ok(NonNull::slice_from_raw_parts(pointer, size))
    }

    unsafe fn resize(ptr: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if old.align() == new.align() && old.size() != 0 && new.size() != 0 {
            // SAFETY: both layouts have the same alignment and ptr owns old.
            let raw = unsafe { realloc(ptr.as_ptr(), old, new.size()) };
            let pointer = NonNull::new(raw).ok_or(AllocError)?;
            return Ok(NonNull::slice_from_raw_parts(pointer, new.size()));
        }
        let block = Self::allocate_block(new, false)?;
        let count = old.size().min(new.size());
        // SAFETY: both blocks have count bytes, and the new one is disjoint.
        unsafe {
            core::ptr::copy_nonoverlapping(ptr.as_ptr(), block.cast::<u8>().as_ptr(), count);
            Global.deallocate(ptr, old);
        }
        Ok(block)
    }
}

// SAFETY: the backing allocator honors the layout and owns each nonempty
// allocation until released. Empty blocks carry an aligned dangling address.
unsafe impl Allocator for Global {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        Self::allocate_block(layout, false)
    }

    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        Self::allocate_block(layout, true)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        if layout.size() != 0 {
            // SAFETY: the caller transfers a live nonempty allocation.
            unsafe { dealloc(ptr.as_ptr(), layout) };
        }
    }

    unsafe fn grow(&self, ptr: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: the caller supplies the live block and a fitting old layout.
        unsafe { Self::resize(ptr, old, new) }
    }

    unsafe fn shrink(&self, ptr: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: the caller supplies the live block and a fitting old layout.
        unsafe { Self::resize(ptr, old, new) }
    }
}

mod libc {
    unsafe extern "C" {
        pub fn malloc(size: usize) -> *mut u8;
        pub fn calloc(count: usize, size: usize) -> *mut u8;
        pub fn realloc(ptr: *mut u8, size: usize) -> *mut u8;
        pub fn free(ptr: *mut u8);
        pub fn posix_memalign(memptr: *mut *mut u8, align: usize, size: usize) -> i32;
        pub fn abort() -> !;
    }
}

/// The alignment `malloc` gives every block on arm64 macOS.
const MIN_ALIGN: usize = 16;

// Keep the output slot for posix_memalign off the ordinary malloc path.
#[cold]
#[inline(never)]
unsafe fn aligned_malloc(size: usize, align: usize) -> *mut u8 {
    let mut out: *mut u8 = core::ptr::null_mut();
    let align = if align < 8 { 8 } else { align };
    let ret = unsafe { libc::posix_memalign(&mut out, align, size) };
    if ret != 0 { core::ptr::null_mut() } else { out }
}

/// Memory for `layout`, uninitialized; null if there is none.
pub unsafe fn alloc(layout: Layout) -> *mut u8 {
    // SAFETY: the caller supplies the layout of a nonempty allocation.
    unsafe { __default_alloc(layout.size(), layout.align()) }
}

/// Memory for `layout`, zero-filled; null if there is none.
pub unsafe fn alloc_zeroed(layout: Layout) -> *mut u8 {
    // SAFETY: the caller supplies the layout of a nonempty allocation.
    unsafe { __default_alloc_zeroed(layout.size(), layout.align()) }
}

/// Frees `ptr`, which the global allocator gave for `layout`.
pub unsafe fn dealloc(ptr: *mut u8, layout: Layout) {
    // SAFETY: the caller supplies the live allocation and its layout.
    unsafe { __default_dealloc(ptr, layout.size(), layout.align()) };
}

/// Resizes a global allocation, or returns null leaving the original live.
pub unsafe fn realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    // SAFETY: the caller supplies the live allocation and a valid new size.
    unsafe { __default_realloc(ptr, layout.size(), layout.align(), new_size) }
}

#[doc(hidden)]
#[unsafe(export_name = "__flux_global_alloc")]
pub unsafe extern "C" fn __default_alloc(size: usize, align: usize) -> *mut u8 {
    // SAFETY: the caller supplies the components of a valid layout.
    unsafe { __system_alloc(Layout::from_size_align_unchecked(size, align)) }
}

#[doc(hidden)]
#[unsafe(export_name = "__flux_global_alloc_zeroed")]
pub unsafe extern "C" fn __default_alloc_zeroed(size: usize, align: usize) -> *mut u8 {
    // SAFETY: the caller supplies the components of a valid layout.
    unsafe { __system_alloc_zeroed(Layout::from_size_align_unchecked(size, align)) }
}

#[doc(hidden)]
#[unsafe(export_name = "__flux_global_dealloc")]
pub unsafe extern "C" fn __default_dealloc(ptr: *mut u8, size: usize, align: usize) {
    // SAFETY: the caller supplies a live System allocation and its layout.
    unsafe { __system_dealloc(ptr, Layout::from_size_align_unchecked(size, align)) };
}

#[doc(hidden)]
#[unsafe(export_name = "__flux_global_realloc")]
pub unsafe extern "C" fn __default_realloc(
    ptr: *mut u8,
    size: usize,
    align: usize,
    new_size: usize,
) -> *mut u8 {
    // SAFETY: the caller supplies a live System allocation and a valid new size.
    unsafe { __system_realloc(ptr, Layout::from_size_align_unchecked(size, align), new_size) }
}

/// Memory for `layout`, uninitialized; null if there is none.
#[doc(hidden)]
pub unsafe fn __system_alloc(layout: Layout) -> *mut u8 {
    if layout.align() <= MIN_ALIGN && layout.align() <= layout.size() {
        unsafe { libc::malloc(layout.size()) }
    } else {
        unsafe { aligned_malloc(layout.size(), layout.align()) }
    }
}

/// Memory for `layout`, its bytes zero; null if there is none.
#[doc(hidden)]
pub unsafe fn __system_alloc_zeroed(layout: Layout) -> *mut u8 {
    if layout.align() <= MIN_ALIGN && layout.align() <= layout.size() {
        unsafe { libc::calloc(layout.size(), 1) }
    } else {
        let ptr = unsafe { __system_alloc(layout) };
        if !ptr.is_null() {
            unsafe { core::ptr::write_bytes(ptr, 0, layout.size()) };
        }
        ptr
    }
}

/// Frees `ptr`, which `alloc` gave for `layout`.
#[doc(hidden)]
pub unsafe fn __system_dealloc(ptr: *mut u8, layout: Layout) {
    let _ = layout;
    unsafe { libc::free(ptr) }
}

/// `ptr`'s memory, which `alloc` gave for `layout`, grown or shrunk to
/// `new_size` bytes, its contents kept; null if there is none.
#[doc(hidden)]
pub unsafe fn __system_realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    if layout.align() <= MIN_ALIGN && layout.align() <= new_size {
        unsafe { libc::realloc(ptr, new_size) }
    } else {
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        let new_ptr = unsafe { __system_alloc(new_layout) };
        if !new_ptr.is_null() {
            let size = if layout.size() < new_size { layout.size() } else { new_size };
            unsafe {
                core::ptr::copy_nonoverlapping(ptr, new_ptr, size);
                __system_dealloc(ptr, layout);
            }
        }
        new_ptr
    }
}

/// What failing to allocate does: abort, as rustc's default handler
/// does after printing its message.
pub fn handle_alloc_error(layout: Layout) -> ! {
    let _ = layout;
    unsafe { libc::abort() }
}
