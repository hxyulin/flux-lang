//! Memory layouts, for allocators: `Layout`, a size and an alignment.

use crate::clone::Clone;
use crate::cmp::{Eq, PartialEq};
use crate::marker::Copy;
use crate::mem::{align_of, size_of};
use crate::ptr::{self, NonNull};
use crate::result::Result::{self, Err, Ok};

/// An allocator for nonzero memory blocks described by a `Layout`.
///
/// # Safety
/// Implementations must return null or a fresh block matching the requested
/// layout, honor the allocation ownership contracts, and never unwind.
pub unsafe trait GlobalAlloc {
    /// Allocates a block, or returns null on failure.
    ///
    /// # Safety
    /// `layout.size()` must be nonzero.
    unsafe fn alloc(&self, layout: Layout) -> *mut u8;

    /// Releases a block previously returned by this allocator.
    ///
    /// # Safety
    /// `pointer` must denote a currently allocated block with this layout.
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout);

    /// Allocates a block whose bytes are all zero, or returns null.
    ///
    /// # Safety
    /// `layout.size()` must be nonzero.
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller supplies a nonzero valid allocation layout.
        let pointer = unsafe { self.alloc(layout) };
        if !pointer.is_null() {
            // SAFETY: successful allocation provides layout.size() writable bytes.
            unsafe { crate::ptr::write_bytes(pointer, 0, layout.size()); }
        }
        pointer
    }

    /// Resizes a block, preserving its prefix. Failure keeps the old block live.
    ///
    /// # Safety
    /// `pointer` must denote this allocator's live block with `layout`.
    /// `new_size` must be nonzero and form a valid layout with the same alignment.
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller guarantees the new size and alignment form a layout.
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        // SAFETY: new_layout has the caller's nonzero requested size.
        let replacement = unsafe { self.alloc(new_layout) };
        if !replacement.is_null() {
            let count = if layout.size() < new_size { layout.size() } else { new_size };
            // SAFETY: both blocks are live, disjoint and at least count bytes long.
            // Ownership of the old block ends only after successful copying.
            unsafe {
                crate::ptr::copy_nonoverlapping(pointer, replacement, count);
                self.dealloc(pointer, layout);
            }
        }
        replacement
    }
}

/// The requested memory could not be allocated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AllocError;

impl crate::fmt::Display for AllocError {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.write_str("memory allocation failed")
    }
}

impl crate::error::Error for AllocError {}

/// Allocates blocks described by a `Layout`.
///
/// # Safety
/// Successful allocations must satisfy the requested alignment and report at
/// least the requested number of bytes. They must remain valid until freed
/// or successfully resized, even if the allocator value is moved. Equivalent
/// allocators must be able to free and resize each other's blocks. Successful
/// resizing invalidates the old pointer and failure leaves it live.
pub unsafe trait Allocator {
    /// Allocates a block. Its existing contents are unspecified.
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError>;

    /// Allocates a block and initializes every byte to zero.
    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let block = self.allocate(layout)?;
        // SAFETY: the returned length is the writable extent of this new block.
        unsafe { ptr::write_bytes(block.cast::<u8>().as_ptr(), 0, block.len()) };
        Ok(block)
    }

    /// Releases a block.
    ///
    /// # Safety
    /// The pointer must be live and owned by this allocator or an equivalent
    /// one. The layout must fit the block, and no references may outlive it.
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout);

    /// Grows a block, preserving the initialized bytes described by the old layout.
    ///
    /// # Safety
    /// The old pointer and layout must satisfy `deallocate`'s contract. The
    /// new size must be at least the old size.
    unsafe fn grow(&self, ptr: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
        debug_assert!(new.size() >= old.size());
        let block = self.allocate(new)?;
        // SAFETY: the caller supplies a live block and a sufficient new size.
        unsafe { move_block(self, ptr, old, block, old.size()) };
        Ok(block)
    }

    /// Grows a block and zeroes the additional bytes.
    ///
    /// # Safety
    /// The same requirements as `grow` apply.
    unsafe fn grow_zeroed(&self, ptr: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
        debug_assert!(new.size() >= old.size());
        let block = self.allocate_zeroed(new)?;
        // SAFETY: the caller supplies a live block and a sufficient new size.
        unsafe { move_block(self, ptr, old, block, old.size()) };
        Ok(block)
    }

    /// Shrinks a block, preserving its retained prefix.
    ///
    /// # Safety
    /// The old pointer and layout must satisfy `deallocate`'s contract. The
    /// new size must be no larger than the old size.
    unsafe fn shrink(&self, ptr: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
        debug_assert!(new.size() <= old.size());
        let block = self.allocate(new)?;
        // SAFETY: the caller supplies a live block at least as large as new.
        unsafe { move_block(self, ptr, old, block, new.size()) };
        Ok(block)
    }
}

// SAFETY: old must be live with a fitting layout. New must be fresh and
// disjoint from old, and count bytes must fit in both blocks.
unsafe fn move_block<A: Allocator + ?Sized>(
    allocator: &A, ptr: NonNull<u8>, old: Layout, block: NonNull<[u8]>, count: usize,
) {
    unsafe {
        ptr::copy_nonoverlapping(ptr.as_ptr(), block.cast::<u8>().as_ptr(), count);
        allocator.deallocate(ptr, old);
    }
}

macro_rules! allocator_for_reference {
    ($reference:ty) => {
        // SAFETY: every operation is forwarded to the same allocator.
        unsafe impl<A: Allocator + ?Sized> Allocator for $reference {
            fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
                (**self).allocate(layout)
            }
            fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
                (**self).allocate_zeroed(layout)
            }
            unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
                unsafe { (**self).deallocate(ptr, layout) }
            }
            unsafe fn grow(&self, ptr: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
                unsafe { (**self).grow(ptr, old, new) }
            }
            unsafe fn grow_zeroed(&self, ptr: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
                unsafe { (**self).grow_zeroed(ptr, old, new) }
            }
            unsafe fn shrink(&self, ptr: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
                unsafe { (**self).shrink(ptr, old, new) }
            }
        }
    };
}
allocator_for_reference!(&A);
allocator_for_reference!(&mut A);

/// A power of two, as rustc's `ptr::Alignment` is: every other value is
/// invalid, so enums around it may use them.
#[lang = "alignment"]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Alignment(usize);

/// The size and alignment of a block of memory: what allocating it asks
/// for. The size, rounded up to the alignment, is at most `isize::MAX`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Layout {
    size: usize,
    align: Alignment,
}

/// A size and alignment that make no layout.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayoutError;

/// The former name of `LayoutError`.
#[deprecated(since = "1.28.0", note = "use LayoutError")]
pub type LayoutErr = LayoutError;

impl crate::fmt::Debug for LayoutError {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.write_str("LayoutError")
    }
}

impl crate::fmt::Display for LayoutError {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.write_str("invalid parameters to Layout::from_size_align")
    }
}

impl crate::error::Error for LayoutError {}

impl crate::fmt::Debug for Layout {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_struct("Layout")
            .field("size", &self.size)
            .field("align", &self.align)
            .finish()
    }
}

impl crate::fmt::Debug for Alignment {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        let mut shift = 0;
        let mut align = self.0;
        while align > 1 {
            align >>= 1;
            shift += 1;
        }
        write!(f, "{} (1 << {})", self.0, shift)
    }
}

impl Layout {
    /// Repeats this layout with aligned element starts and no trailing padding.
    pub const fn repeat(&self, n: usize) -> Result<(Layout, usize), LayoutError> {
        let padded = self.pad_to_align();
        let layout = if n == 0 {
            self.repeat_packed(0)
        } else {
            match padded.repeat_packed(n - 1) {
                Ok(prefix) => prefix.extend_packed(*self),
                Err(error) => Err(error),
            }
        };
        match layout {
            Ok(layout) => Ok((layout, padded.size())),
            Err(error) => Err(error),
        }
    }

    /// A layout for `n` copies, with no padding between copies.
    pub const fn repeat_packed(&self, n: usize) -> Result<Layout, LayoutError> {
        match self.size.checked_mul(n) {
            Some(size) => Layout::from_size_align(size, self.align.0),
            None => Err(LayoutError),
        }
    }

    /// `size` bytes aligned to `align`, a power of two, if their size
    /// rounded up to it fits an `isize`.
    pub const fn from_size_align(size: usize, align: usize) -> Result<Layout, LayoutError> {
        if align == 0 || align & (align - 1) != 0 {
            return Err(LayoutError);
        }
        if size > isize::MAX as usize - (align - 1) {
            return Err(LayoutError);
        }
        Ok(Layout {
            size,
            align: Alignment(align),
        })
    }

    /// `size` bytes aligned to `align`, unchecked.
    pub const unsafe fn from_size_align_unchecked(size: usize, align: usize) -> Layout {
        Layout {
            size,
            align: Alignment(align),
        }
    }

    /// The layout of a `T`.
    pub const fn new<T>() -> Layout {
        Layout {
            size: size_of::<T>(),
            align: Alignment(align_of::<T>()),
        }
    }

    /// The layout of the value `t` refers to.
    pub const fn for_value<T: ?Sized>(t: &T) -> Layout {
        Layout {
            size: crate::mem::size_of_val(t),
            align: Alignment(crate::mem::align_of_val(t)),
        }
    }

    /// The layout described by a raw pointer's type and metadata.
    ///
    /// # Safety
    /// Slice lengths and trait-object vtables must describe a valid layout.
    /// The payload need not be initialized or borrowed as a T.
    pub const unsafe fn for_value_raw<T: ?Sized>(ptr: *const T) -> Layout {
        Layout {
            // SAFETY: the caller supplies valid layout metadata. These
            // intrinsics inspect that metadata without accessing T.
            size: unsafe { crate::intrinsics::size_of_val(ptr) },
            // SAFETY: the same valid metadata gives alignment without a T.
            align: Alignment(unsafe { crate::intrinsics::align_of_val(ptr) }),
        }
    }

    /// The layout of `n` `T`s in a row.
    pub const fn array<T>(n: usize) -> Result<Layout, LayoutError> {
        let size = size_of::<T>();
        let align = align_of::<T>();
        if size != 0 && n > (isize::MAX as usize - (align - 1)) / size {
            return Err(LayoutError);
        }
        Ok(Layout {
            size: size * n,
            align: Alignment(align),
        })
    }

    /// The size in bytes.
    pub const fn size(&self) -> usize {
        self.size
    }

    /// The alignment in bytes.
    pub const fn align(&self) -> usize {
        self.align.0
    }

    /// The size rounded up to the alignment.
    pub const fn pad_to_align(&self) -> Layout {
        let align = self.align.0;
        Layout {
            size: (self.size + align - 1) & !(align - 1),
            align: self.align,
        }
    }

    /// A pointer aligned for the layout that points to nothing.
    pub const fn dangling(&self) -> crate::ptr::NonNull<u8> {
        self.dangling_ptr()
    }

    /// A pointer without provenance aligned for this layout.
    pub const fn dangling_ptr(&self) -> crate::ptr::NonNull<u8> {
        // SAFETY: a valid layout's alignment is nonzero.
        unsafe { crate::ptr::NonNull::new_unchecked(self.align.0 as *mut u8) }
    }
}

impl Layout {
    /// A layout for this value followed by `next`, and the offset of `next`.
    pub const fn extend(&self, next: Layout) -> Result<(Layout, usize), LayoutError> {
        let new_align = if self.align.0 > next.align.0 { self.align.0 } else { next.align.0 };
        let offset = (self.size + (next.align.0 - 1)) & !(next.align.0 - 1);
        let new_size = match offset.checked_add(next.size) { Some(size) => size, None => return Err(LayoutError) };
        match Layout::from_size_align(new_size, new_align) {
            Ok(layout) => Ok((layout, offset)),
            Err(error) => Err(error),
        }
    }

    /// Appends the next layout without padding and preserves this alignment.
    pub const fn extend_packed(&self, next: Layout) -> Result<Layout, LayoutError> {
        // Each size is bounded by isize::MAX, so the sum fits usize.
        Layout::from_size_align(self.size + next.size, self.align.0)
    }

    /// The same size with at least `align` alignment.
    pub const fn align_to(&self, align: usize) -> Result<Layout, LayoutError> {
        if align == 0 || align & (align - 1) != 0 {
            return Err(LayoutError);
        }
        let align = if self.align.0 > align { self.align.0 } else { align };
        Layout::from_size_align(self.size, align)
    }
}
