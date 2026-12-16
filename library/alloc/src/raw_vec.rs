//! The memory of a `Vec`: room for `cap` values, grown as rustc's
//! `RawVec` grows it, so that `capacity()` agrees with rustc's: doubling,
//! to at least what is needed, and at least 8 elements of one byte, 4 of
//! up to 1024 bytes, or 1 otherwise. Zero-sized values need no memory,
//! and there is room for `usize::MAX` of them.

use core::ptr::NonNull;
use core::marker::PhantomData;

use crate::alloc::{Allocator, Global, Layout};
use crate::collections::TryReserveError;

pub(crate) struct RawVec<T, A: Allocator = Global> {
    ptr: NonNull<T>,
    cap: usize,
    owner: PhantomData<T>,
    allocator: A,
}

/// rustc's `RawVec::MIN_NON_ZERO_CAP`.
pub(crate) const fn min_non_zero_cap(size: usize) -> usize {
    if size == 1 {
        8
    } else if size <= 1024 {
        4
    } else {
        1
    }
}

/// More room than an `isize` can count, or a size that does not fit.
pub(crate) fn capacity_overflow() -> ! {
    panic!("capacity overflow")
}

impl<T> RawVec<T> {
    pub(crate) const fn new() -> RawVec<T> {
        Self::new_in(Global)
    }

    pub(crate) fn with_capacity(capacity: usize) -> RawVec<T> {
        Self::with_capacity_in(capacity, Global)
    }

    pub(crate) unsafe fn from_raw_parts(ptr: *mut T, capacity: usize) -> RawVec<T> {
        // SAFETY: the original block belongs to the global allocator.
        unsafe { Self::from_raw_parts_in(ptr, capacity, Global) }
    }
}

impl<T, A: Allocator> RawVec<T, A> {
    pub(crate) const fn new_in(allocator: A) -> Self {
        RawVec {
            ptr: NonNull::dangling(),
            cap: 0,
            owner: PhantomData,
            allocator,
        }
    }

    /// Room for exactly `capacity` values.
    #[inline]
    pub(crate) fn with_capacity_in(capacity: usize, allocator: A) -> Self {
        Self::allocate_in(capacity, allocator, false)
    }

    /// Room for exactly `capacity` values, all zero bytes.
    pub(crate) fn with_capacity_zeroed_in(capacity: usize, allocator: A) -> Self {
        Self::allocate_in(capacity, allocator, true)
    }

    #[inline]
    fn allocate_in(capacity: usize, allocator: A, zeroed: bool) -> Self {
        let mut buffer = Self::new_in(allocator);
        if size_of::<T>() != 0 && capacity != 0 {
            let Ok(layout) = Layout::array::<T>(capacity) else {
                capacity_overflow();
            };
            let block = if zeroed {
                buffer.allocator.allocate_zeroed(layout)
            } else {
                buffer.allocator.allocate(layout)
            };
            match block {
                Ok(block) => {
                    buffer.ptr = block.cast::<T>();
                    buffer.cap = capacity;
                }
                Err(_) => TryReserveError::alloc_error(layout).handle(),
            }
        }
        buffer
    }

    /// Takes over `ptr`'s memory, room for `capacity` values.
    pub(crate) unsafe fn from_raw_parts_in(ptr: *mut T, capacity: usize, allocator: A) -> Self {
        RawVec {
            ptr: unsafe { NonNull::new_unchecked(ptr) },
            cap: if size_of::<T>() == 0 { 0 } else { capacity },
            owner: PhantomData,
            allocator,
        }
    }

    pub(crate) const fn allocator(&self) -> &A {
        &self.allocator
    }

    #[inline(always)]
    pub(crate) const fn ptr(&self) -> *mut T {
        self.ptr.as_ptr()
    }

    pub(crate) const fn capacity(&self) -> usize {
        if size_of::<T>() == 0 {
            usize::MAX
        } else {
            self.cap
        }
    }

    /// Room for `additional` more values after `len`, growing amortized.
    pub(crate) fn reserve(&mut self, len: usize, additional: usize) {
        if additional > self.capacity().wrapping_sub(len) {
            self.reserve_and_handle(len, additional);
        }
    }

    /// The growing half of `reserve`. Out of line, as in rustc's library:
    /// callers keep only the capacity test.
    #[cold]
    #[inline(never)]
    fn reserve_and_handle(&mut self, len: usize, additional: usize) {
        if let Err(error) = self.grow_amortized(len, additional) {
            error.handle();
        }
    }

    pub(crate) fn reserve_exact(&mut self, len: usize, additional: usize) {
        if additional > self.capacity().wrapping_sub(len) {
            self.reserve_exact_and_handle(len, additional);
        }
    }

    #[cold]
    #[inline(never)]
    fn reserve_exact_and_handle(&mut self, len: usize, additional: usize) {
        if let Err(error) = self.try_reserve_exact(len, additional) {
            error.handle();
        }
    }

    pub(crate) fn try_reserve(&mut self, len: usize, additional: usize) -> Result<(), TryReserveError> {
        if additional <= self.capacity().wrapping_sub(len) {
            return Ok(());
        }
        self.grow_amortized(len, additional)
    }

    pub(crate) fn try_reserve_exact(&mut self, len: usize, additional: usize) -> Result<(), TryReserveError> {
        if additional <= self.capacity().wrapping_sub(len) {
            return Ok(());
        }
        let cap = len.checked_add(additional).ok_or_else(TryReserveError::capacity_overflow)?;
        self.finish_grow(cap)
    }

    /// Room for one more value, full as it is. Out of line, as in rustc's
    /// library: a push keeps only the capacity test and this call.
    #[inline(never)]
    pub(crate) fn grow_one(&mut self) {
        if let Err(error) = self.grow_amortized(self.cap, 1) {
            error.handle();
        }
    }

    fn grow_amortized(&mut self, len: usize, additional: usize) -> Result<(), TryReserveError> {
        if size_of::<T>() == 0 {
            return Err(TryReserveError::capacity_overflow());
        }
        let required = len.checked_add(additional).ok_or_else(TryReserveError::capacity_overflow)?;
        let doubled = self.cap * 2;
        let cap = if doubled > required { doubled } else { required };
        let min = min_non_zero_cap(size_of::<T>());
        let cap = if min > cap { min } else { cap };
        self.finish_grow(cap)
    }

    fn finish_grow(&mut self, cap: usize) -> Result<(), TryReserveError> {
        if size_of::<T>() == 0 {
            return Err(TryReserveError::capacity_overflow());
        }
        let new_layout = Layout::array::<T>(cap).map_err(|_| TryReserveError::capacity_overflow())?;
        let block = if self.cap == 0 {
            self.allocator.allocate(new_layout)
        } else {
            let old_layout = unsafe {
                Layout::from_size_align_unchecked(self.cap * size_of::<T>(), align_of::<T>())
            };
            // SAFETY: ptr owns old_layout and the new layout is larger.
            unsafe { self.allocator.grow(self.ptr.cast::<u8>(), old_layout, new_layout) }
        };
        let block = block.map_err(|_| TryReserveError::alloc_error(new_layout))?;
        self.ptr = block.cast::<T>();
        self.cap = cap;
        Ok(())
    }

    /// Room for exactly `cap` values, no more than there is.
    pub(crate) fn shrink_to_fit(&mut self, cap: usize) {
        if size_of::<T>() == 0 || cap >= self.cap {
            return;
        }
        let old_layout =
            unsafe { Layout::from_size_align_unchecked(self.cap * size_of::<T>(), align_of::<T>()) };
        if cap == 0 {
            // SAFETY: the caller has no live elements and ptr owns old_layout.
            unsafe { self.allocator.deallocate(self.ptr.cast::<u8>(), old_layout) };
            self.ptr = NonNull::dangling();
            self.cap = 0;
            return;
        }
        // SAFETY: cap is smaller than the capacity and the alignment is unchanged.
        let new_layout = unsafe { Layout::from_size_align_unchecked(cap * size_of::<T>(), align_of::<T>()) };
        // SAFETY: ptr owns old_layout and the new layout is smaller.
        match unsafe { self.allocator.shrink(self.ptr.cast::<u8>(), old_layout, new_layout) } {
            Ok(block) => {
                self.ptr = block.cast::<T>();
                self.cap = cap;
            }
            Err(_) => TryReserveError::alloc_error(new_layout).handle(),
        }
    }
}

// SAFETY: deallocation never reads T; owners separately destroy live elements.
unsafe impl<#[may_dangle] T, A: Allocator> Drop for RawVec<T, A> {
    fn drop(&mut self) {
        if self.cap != 0 && size_of::<T>() != 0 {
            unsafe {
                let layout =
                    Layout::from_size_align_unchecked(self.cap * size_of::<T>(), align_of::<T>());
                self.allocator.deallocate(self.ptr.cast::<u8>(), layout);
            }
        }
    }
}
