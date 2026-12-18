//! `Vec<T>`: a growable array on the heap. It dereferences to a slice,
//! so every slice method works on it, and grows as rustc's does, so its
//! `capacity()` is rustc's. Dropping it drops its elements in order,
//! then frees its memory.

use core::cmp::Ordering;
use core::fmt;
use core::mem::ManuallyDrop;
use core::ops::{Deref, DerefMut, Index, IndexMut};
use core::ptr;
use core::slice::SliceIndex;

use crate::alloc::{Allocator, AllocatorNightly, Global};
use crate::raw_vec::RawVec;

/// Whether `T` is `Copy`, a constant once `T` is known: the copying
/// methods then copy the elements' bytes at once, as rustc's
/// specializations for `Copy` elements do.
#[rustc_intrinsic]
pub(crate) fn is_copy<T>() -> bool {
    loop {}
}

pub struct Vec<T, A: Allocator = Global> {
    buf: RawVec<T, A>,
    len: usize,
}

// SAFETY: the vector owns its allocation and transfers its elements with it.
unsafe impl<T: Send, A: Allocator + Send> Send for Vec<T, A> {}
// SAFETY: shared access exposes only shared references to the owned elements.
unsafe impl<T: Sync, A: Allocator + Sync> Sync for Vec<T, A> {}

impl<T> Vec<T> {
    /// An empty vector, which allocates nothing until it is pushed to.
    pub const fn new() -> Vec<T> {
        Self { buf: RawVec::new(), len: 0 }
    }

    /// An empty vector with room for exactly `capacity` elements.
    pub fn with_capacity(capacity: usize) -> Vec<T> {
        Self::with_capacity_in(capacity, Global)
    }

    /// The vector whose `length` elements are at `ptr`, in memory
    /// allocated for `capacity` of them.
    pub unsafe fn from_raw_parts(ptr: *mut T, length: usize, capacity: usize) -> Vec<T> {
        // SAFETY: the caller transfers a block belonging to Global.
        unsafe { Self::from_raw_parts_in(ptr, length, capacity, Global) }
    }

    /// Rebuilds an owning vector from its non-null pointer, length and capacity.
    /// # Safety
    /// The arguments must meet the requirements of `Vec::from_raw_parts`.
    pub unsafe fn from_parts(ptr: ptr::NonNull<T>, length: usize, capacity: usize) -> Self {
        // SAFETY: the caller guarantees the vector ownership and layout invariants.
        unsafe { Self::from_raw_parts(ptr.as_ptr(), length, capacity) }
    }

    /// Creates a vector by calling `make` for each index in increasing order.
    pub fn from_fn<F: FnMut(usize) -> T>(length: usize, mut make: F) -> Self {
        let mut values = Self::with_capacity(length);
        for index in 0..length {
            values.push(make(index));
        }
        values
    }

    /// `length` values whose bytes are zero, in memory that the allocator
    /// need not touch.
    ///
    /// # Safety
    ///
    /// Zero bytes must be a valid `T`.
    pub(crate) unsafe fn zeroed(length: usize) -> Vec<T> {
        Vec { buf: RawVec::with_capacity_zeroed_in(length, Global), len: length }
    }

    /// `vec![a, b, c]`: the array's elements, with room for them alone.
    #[doc(hidden)]
    pub fn __from_array<const N: usize>(array: [T; N]) -> Vec<T> {
        let mut v = Vec::with_capacity(N);
        let array = ManuallyDrop::new(array);
        unsafe {
            let src = &*array as *const [T; N] as *const T;
            ptr::copy_nonoverlapping(src, v.as_mut_ptr(), N);
            v.set_len(N);
        }
        v
    }

    /// Transfers the allocation, initialized length and capacity to the caller.
    pub fn into_raw_parts(self) -> (*mut T, usize, usize) {
        let (pointer, len, capacity, _) = self.into_raw_parts_with_allocator();
        (pointer, len, capacity)
    }

    /// Returns the allocation's non-null pointer, length, and capacity.
    pub fn into_parts(self) -> (ptr::NonNull<T>, usize, usize) {
        let (pointer, len, capacity, _) = self.into_parts_with_allocator();
        (pointer, len, capacity)
    }

}

impl<T, A: Allocator> Vec<T, A> {
    /// Creates an empty vector using the given allocator.
    pub fn new_in(allocator: A) -> Self {
        Self { buf: RawVec::new_in(allocator), len: 0 }
    }

    /// Creates an empty vector with room for at least `capacity` elements.
    pub fn with_capacity_in(capacity: usize, allocator: A) -> Self {
        Self { buf: RawVec::with_capacity_in(capacity, allocator), len: 0 }
    }

    /// Rebuilds a vector, taking ownership of its elements and allocation.
    ///
    /// # Safety
    ///
    /// The pointer, length and capacity must meet the requirements of
    /// `Vec::from_raw_parts`. The allocation must belong to `allocator`.
    pub unsafe fn from_raw_parts_in(ptr: *mut T, length: usize, capacity: usize, allocator: A) -> Self {
        Self {
            // SAFETY: the caller supplies the layout and transfers allocation ownership.
            buf: unsafe { RawVec::from_raw_parts_in(ptr, capacity, allocator) },
            len: length,
        }
    }

    /// Rebuilds a vector from a non-null pointer and its allocator.
    ///
    /// # Safety
    ///
    /// The arguments must satisfy `Vec::from_raw_parts_in`'s requirements.
    pub unsafe fn from_parts_in(ptr: ptr::NonNull<T>, length: usize, capacity: usize, allocator: A) -> Self {
        // SAFETY: the caller supplies the layout and transfers allocation ownership.
        unsafe { Self::from_raw_parts_in(ptr.as_ptr(), length, capacity, allocator) }
    }

    /// Returns the allocator used by this vector.
    pub fn allocator(&self) -> &A {
        self.buf.allocator()
    }

    /// Returns the allocation, length, capacity, and allocator to the caller.
    pub fn into_raw_parts_with_allocator(self) -> (*mut T, usize, usize, A) {
        let values = ManuallyDrop::new(self);
        // SAFETY: ManuallyDrop prevents the vector and allocator from dropping.
        // The caller takes ownership of both.
        let allocator = unsafe { ptr::read(values.allocator()) };
        (values.buf.ptr(), values.len, values.capacity(), allocator)
    }

    /// Returns the non-null pointer, length, capacity, and allocator.
    pub fn into_parts_with_allocator(self) -> (ptr::NonNull<T>, usize, usize, A) {
        let (pointer, len, capacity, allocator) = self.into_raw_parts_with_allocator();
        // SAFETY: a Vec always stores a non-null pointer, including when empty.
        (unsafe { ptr::NonNull::new_unchecked(pointer) }, len, capacity, allocator)
    }

    /// The elements as a boxed slice, the room past them given back.
    pub fn into_boxed_slice(mut self) -> crate::boxed::Box<[T], A> {
        self.shrink_to_fit();
        let (pointer, len, _, allocator) = self.into_raw_parts_with_allocator();
        let slice = core::ptr::slice_from_raw_parts_mut(pointer, len);
        // SAFETY: the allocation now has the slice's layout and belongs to allocator.
        unsafe { crate::boxed::Box::from_raw_in(slice, allocator) }
    }

    /// How many elements it has room for without allocating.
    pub const fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    /// Makes room for at least `additional` more elements.
    pub fn reserve(&mut self, additional: usize) {
        self.buf.reserve(self.len, additional);
    }

    /// Makes room for exactly `additional` more elements.
    pub fn reserve_exact(&mut self, additional: usize) {
        self.buf.reserve_exact(self.len, additional);
    }

    /// Makes room for at least `additional` more elements without aborting on allocation failure.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), crate::collections::TryReserveError> {
        self.buf.try_reserve(self.len, additional)
    }

    /// Makes room for exactly `additional` more elements without aborting on allocation failure.
    pub fn try_reserve_exact(&mut self, additional: usize) -> Result<(), crate::collections::TryReserveError> {
        self.buf.try_reserve_exact(self.len, additional)
    }

    /// Gives back the room past its elements.
    pub fn shrink_to_fit(&mut self) {
        if self.capacity() > self.len {
            self.buf.shrink_to_fit(self.len);
        }
    }

    /// Gives back the room past its elements and `min_capacity`.
    pub fn shrink_to(&mut self, min_capacity: usize) {
        if self.capacity() > min_capacity {
            let cap = if self.len > min_capacity {
                self.len
            } else {
                min_capacity
            };
            self.buf.shrink_to_fit(cap);
        }
    }

    /// Drops the elements from `len` on, in order.
    pub fn truncate(&mut self, len: usize) {
        if len >= self.len {
            return;
        }
        let old = self.len;
        self.len = len;
        unsafe { drop_range(self.as_mut_ptr(), len, old) };
    }

    #[inline(always)]
    pub const fn as_slice(&self) -> &[T] {
        // SAFETY: the vector owns its initialized prefix of length self.len.
        unsafe { core::slice::from_raw_parts(self.as_ptr(), self.len) }
    }

    #[inline(always)]
    pub const fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: the exclusive vector borrow covers its initialized prefix.
        unsafe { core::slice::from_raw_parts_mut(self.as_mut_ptr(), self.len) }
    }

    #[inline(always)]
    pub const fn as_ptr(&self) -> *const T {
        self.buf.ptr() as *const T
    }

    #[inline(always)]
    pub const fn as_mut_ptr(&mut self) -> *mut T {
        self.buf.ptr()
    }

    /// Sets the length, without dropping or initializing anything.
    pub unsafe fn set_len(&mut self, new_len: usize) {
        self.len = new_len;
    }

    /// Removes the element at `index`, putting the last in its place.
    pub fn swap_remove(&mut self, index: usize) -> T {
        let len = self.len;
        if index >= len {
            panic!("swap_remove index (is {index}) should be < len (is {len})");
        }
        unsafe {
            let base = self.as_mut_ptr();
            let value = ptr::read(base.add(index));
            ptr::copy(base.add(len - 1), base.add(index), 1);
            self.set_len(len - 1);
            value
        }
    }

    /// Puts `element` at `index`, moving those after it along.
    #[track_caller]
    pub fn insert(&mut self, index: usize, element: T) {
        let len = self.len;
        if index > len {
            panic!("insertion index (is {index}) should be <= len (is {len})");
        }
        if len == self.buf.capacity() {
            self.buf.grow_one();
        }
        unsafe {
            let p = self.as_mut_ptr().add(index);
            if index < len {
                ptr::copy(p, p.add(1), len - index);
            }
            ptr::write(p, element);
            self.set_len(len + 1);
        }
    }

    /// Inserts a value and returns an exclusive reference to it.
    #[track_caller]
    #[must_use]
    pub fn insert_mut(&mut self, index: usize, element: T) -> &mut T {
        self.insert(index, element);
        &mut self[index]
    }

    /// Removes the element at `index`, moving those after it back.
    #[track_caller]
    pub fn remove(&mut self, index: usize) -> T {
        let len = self.len;
        if index >= len {
            panic!("removal index (is {index}) should be < len (is {len})");
        }
        unsafe {
            let p = self.as_mut_ptr().add(index);
            let value = ptr::read(p);
            ptr::copy(p.add(1), p, len - index - 1);
            self.set_len(len - 1);
            value
        }
    }

    /// Keeps the elements `f` accepts, in order, dropping the others as
    /// it meets them.
    pub fn retain<F: FnMut(&T) -> bool>(&mut self, mut f: F) {
        self.retain_mut(|value: &mut T| f(value));
    }

    /// Mutates elements and keeps those accepted by `f`, in order.
    /// Unvisited elements stay in the vector if the predicate unwinds.
    pub fn retain_mut<F: FnMut(&mut T) -> bool>(&mut self, mut f: F) {
        for value in self.extract_if_range(0, self.len, |value| !f(value)) {
            drop(value);
        }
    }

    /// Lazily removes and yields elements in `range` for which `filter`
    /// returns true. Unvisited elements remain in the vector on drop.
    ///
    /// # Panics
    /// Panics if the range is reversed or outside the vector.
    #[track_caller]
    pub fn extract_if<R, F>(&mut self, range: R, filter: F) -> ExtractIf<'_, T, F, A>
    where A: AllocatorNightly, R: core::ops::RangeBounds<usize>, F: FnMut(&mut T) -> bool {
        let core::ops::Range { start, end } = core::slice::range(range, ..self.len);
        self.extract_if_range(start, end, filter)
    }

    fn extract_if_range<F>(&mut self, start: usize, end: usize, filter: F) -> ExtractIf<'_, T, F, A>
    where F: FnMut(&mut T) -> bool {
        let original = self.len;
        self.len = 0;
        ExtractIf {
            state: RetainGuard { vec: self, original, processed: start, deleted: 0 },
            end,
            filter,
        }
    }

    /// Adds `value` at the end, growing if it is full.
    // Optimized calls can initialize an existing slot with the same layout.
    #[lang = "vec_push"]
    pub fn push(&mut self, value: T) {
        let len = self.len;
        if len == self.buf.capacity() {
            self.buf.grow_one();
        }
        unsafe {
            ptr::write(self.as_mut_ptr().add(len), value);
        }
        self.len = len + 1;
    }

    /// Adds `value` at the end and returns a mutable reference to it.
    pub fn push_mut(&mut self, value: T) -> &mut T {
        let index = self.len;
        self.push(value);
        &mut self[index]
    }

    /// Removes the last element.
    // Code generation can borrow the slot for immediate field reads of this
    // result. Keep the optimized path aligned with this implementation.
    #[lang = "vec_pop"]
    pub fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            None
        } else {
            self.len -= 1;
            unsafe { Some(ptr::read(self.as_ptr().add(self.len))) }
        }
    }

    /// Moves `other`'s elements to the end of this one.
    pub fn append(&mut self, other: &mut Self) {
        self.append_from(other);
    }

    fn append_from<B: Allocator>(&mut self, other: &mut Vec<T, B>) {
        let len = self.len;
        let count = other.len;
        self.buf.reserve(len, count);
        unsafe {
            ptr::copy_nonoverlapping(other.as_ptr(), self.as_mut_ptr().add(len), count);
            other.set_len(0);
        }
        self.len = len + count;
    }

    /// Removes the elements in `range`, given by the iterator in turn;
    /// those it does not give are dropped with it, and the elements
    /// after the range moved back.
    #[track_caller]
    pub fn drain<R: core::ops::RangeBounds<usize>>(&mut self, range: R) -> Drain<'_, T, A>
    where A: AllocatorNightly {
        let len = self.len;
        let core::ops::Range { start, end } = core::slice::range(range, ..len);
        self.len = start;
        Drain {
            vec: self,
            start,
            end,
            tail_start: end,
            tail_len: len - end,
        }
    }

    /// Removes a range lazily through the returned iterator, inserting the
    /// replacement during its destruction. Detached storage keeps this
    /// bounded implementation safe across iterator and element panics.
    #[track_caller]
    pub fn splice<R, I>(&mut self, range: R, replace_with: I) -> Splice<'_, I::IntoIter, A>
    where A: AllocatorNightly, R: core::ops::RangeBounds<usize>, I: IntoIterator<Item = T> {
        let core::ops::Range { start, end } = core::slice::range(range, ..self.len);
        let mut removed = self.split_off_in(start, Global);
        let mut tail = removed.split_off(end - start);
        let mut guard = RestoreSpliceTail { vec: self, tail: &mut tail, armed: true };
        let replace_with = replace_with.into_iter();
        guard.armed = false;
        drop(guard);
        Splice { vec: self, removed: removed.into_iter(), tail, replace_with }
    }

    /// Drops every element, in order, keeping the memory.
    pub fn clear(&mut self) {
        self.truncate(0);
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Splits off the elements from `at` on into a new vector.
    #[track_caller]
    pub fn split_off(&mut self, at: usize) -> Self
    where
        A: Clone,
    {
        let len = self.len;
        if at > len {
            panic!("`at` split index (is {at}) should be <= len (is {len})");
        }
        self.split_off_in(at, self.allocator().clone())
    }

    #[track_caller]
    fn split_off_in<B: Allocator>(&mut self, at: usize, allocator: B) -> Vec<T, B> {
        let other_len = self.len - at;
        let mut other = Vec::with_capacity_in(other_len, allocator);
        unsafe {
            self.set_len(at);
            ptr::copy_nonoverlapping(self.as_ptr().add(at), other.as_mut_ptr(), other_len);
            other.set_len(other_len);
        }
        other
    }

    /// Removes the last element, if `f` accepts it.
    pub fn pop_if(&mut self, f: impl FnOnce(&mut T) -> bool) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        let last = unsafe { &mut *self.as_mut_ptr().add(self.len - 1) };
        if f(last) { self.pop() } else { None }
    }

    /// Removes each element that `same_bucket(element, previous kept)` accepts.
    pub fn dedup_by<F: FnMut(&mut T, &mut T) -> bool>(&mut self, mut same_bucket: F) {
        let len = self.len;
        if len <= 1 {
            return;
        }
        self.len = 0;
        let mut guard = RetainGuard { vec: self, original: len, processed: 1, deleted: 0 };
        // SAFETY: read is unvisited and write - 1 is the last kept element.
        // The guard closes gaps and restores len if comparison or Drop unwinds.
        unsafe {
            let base = guard.vec.as_mut_ptr();
            while guard.processed < len {
                let read = guard.processed;
                let write = read - guard.deleted;
                if same_bucket(&mut *base.add(read), &mut *base.add(write - 1)) {
                    guard.processed += 1;
                    guard.deleted += 1;
                    ptr::drop_in_place(base.add(read));
                } else {
                    if read != write {
                        ptr::copy_nonoverlapping(base.add(read), base.add(write), 1);
                    }
                    guard.processed += 1;
                }
            }
        }
    }

    /// Removes consecutive elements with equal keys, keeping the first of each run.
    pub fn dedup_by_key<K: PartialEq, F: FnMut(&mut T) -> K>(&mut self, mut key: F) {
        self.dedup_by(|a, b| key(a) == key(b))
    }

    /// The unused capacity, as uninitialized slots.
    pub fn spare_capacity_mut(&mut self) -> &mut [core::mem::MaybeUninit<T>] {
        let len = self.len;
        let spare = self.capacity() - len;
        // SAFETY: the allocation holds capacity slots; those from len on are
        // unused and may hold anything a MaybeUninit permits.
        unsafe { core::slice::from_raw_parts_mut(self.as_mut_ptr().add(len) as *mut core::mem::MaybeUninit<T>, spare) }
    }

    /// Gives up the vector's allocation, returning its elements for 'a.
    pub fn leak<'a>(self) -> &'a mut [T] {
        let mut this = core::mem::ManuallyDrop::new(self);
        let len = this.len;
        // SAFETY: the allocation is never freed, so the elements live for 'a.
        unsafe { core::slice::from_raw_parts_mut(this.as_mut_ptr(), len) }
    }

    /// Removes consecutive equal elements, keeping the first of each run.
    pub fn dedup(&mut self)
    where
        T: PartialEq,
    {
        self.dedup_by(|a, b| *a == *b);
    }

    /// Grows to `new_len` with clones of `value`, or truncates.
    pub fn resize(&mut self, new_len: usize, value: T)
    where
        T: Clone,
    {
        let len = self.len;
        if new_len > len {
            self.extend_with(new_len - len, value);
        } else {
            self.truncate(new_len);
        }
    }

    /// Grows to `new_len` by calling `f` once for each new element, or
    /// truncates without calling it. Existing elements keep their values.
    pub fn resize_with<F: FnMut() -> T>(&mut self, new_len: usize, mut f: F) {
        let len = self.len;
        if new_len > len {
            self.reserve(new_len - len);
            while self.len < new_len {
                self.push(f());
            }
        } else {
            self.truncate(new_len);
        }
    }

    /// Appends clones of a range already stored in this vector.
    #[track_caller]
    pub fn extend_from_within<R: core::ops::RangeBounds<usize>>(&mut self, range: R)
    where T: Clone,
    {
        let core::ops::Range { start, end } = core::slice::range(range, ..self.len);
        self.reserve(end - start);
        if is_copy::<T>() {
            let count = end - start;
            // SAFETY: `reserve` made room for `count` more elements past
            // `len`, which the range below `len` cannot overlap, and a
            // `Copy` element's clone is its bytes.
            unsafe {
                let base = self.as_mut_ptr();
                ptr::copy_nonoverlapping(base.add(start), base.add(self.len), count);
            }
            self.len += count;
            return;
        }
        for index in start..end {
            let value = self[index].clone();
            self.push(value);
        }
    }

    /// Adds clones of `other`'s elements.
    pub fn extend_from_slice(&mut self, other: &[T])
    where
        T: Clone,
    {
        // The length is read once: the copied bytes could be it, as far as
        // the backend can tell.
        let len = self.len;
        let count = other.len();
        self.buf.reserve(len, count);
        if is_copy::<T>() {
            // SAFETY: `reserve` made room for `count` more elements, a
            // shared slice cannot overlap this vector's spare capacity,
            // and a `Copy` element's clone is its bytes.
            unsafe {
                let src = other.as_ptr();
                let dst = self.as_mut_ptr().add(len);
                // Formatting and serialization append many short byte slices.
                // Copy both ends inside the slice. Where the two writes meet,
                // they copy the same bytes from the same source offsets.
                if core::mem::size_of::<T>() == 1 && count <= 8 {
                    if count >= 4 {
                        ptr::copy_nonoverlapping(src, dst, 4);
                        ptr::copy_nonoverlapping(src.add(count - 4), dst.add(count - 4), 4);
                    } else if count >= 2 {
                        ptr::copy_nonoverlapping(src, dst, 2);
                        ptr::copy_nonoverlapping(src.add(count - 2), dst.add(count - 2), 2);
                    } else if count == 1 {
                        ptr::copy_nonoverlapping(src, dst, 1);
                    }
                } else {
                    ptr::copy_nonoverlapping(src, dst, count);
                }
            }
            self.len = len + count;
            return;
        }
        // SAFETY: `reserve` made room for a clone of every element.
        unsafe { self.extend_reserved(other.iter().cloned()) };
    }

    /// Adds `n` values: clones of `value`, then `value` itself, as
    /// rustc's `extend_with` does.
    fn extend_with(&mut self, n: usize, value: T)
    where
        T: Clone,
    {
        self.reserve(n);
        // SAFETY: `reserve` made room for `n` more elements.
        if unsafe { core::slice::__fill_scalar(self.as_mut_ptr().add(self.len), &value, n) } {
            self.len += n;
            return;
        }
        let base = self.as_mut_ptr();
        // The length stays in a register while the elements are written, and
        // a clone that panics still leaves the ones before it in the vector.
        let mut len = SetLenOnDrop { local: self.len, len: &mut self.len };
        unsafe {
            for _ in 1..n {
                ptr::write(base.add(len.local), value.clone());
                len.local += 1;
            }
            if n > 0 {
                ptr::write(base.add(len.local), value);
                len.local += 1;
            }
        }
    }
}

impl<T, A: Allocator> Vec<T, A> {
    /// Adds the items of an iterator whose `size_hint` is exact, with
    /// room made for all of them first, as rustc's `extend_trusted`.
    fn extend_trusted<I: Iterator<Item = T>>(&mut self, iterator: I) {
        let (_, upper) = iterator.size_hint();
        match upper {
            Some(additional) => self.reserve(additional),
            None => crate::raw_vec::capacity_overflow(),
        }
        // SAFETY: `reserve` made room for every item.
        unsafe { self.extend_reserved(iterator) };
    }

    /// Adds the items of an iterator.
    ///
    /// # Safety
    ///
    /// There must be room for all of them.
    unsafe fn extend_reserved<I: Iterator<Item = T>>(&mut self, iterator: I) {
        let start = self.as_mut_ptr();
        let mut len = SetLenOnDrop { local: self.len, len: &mut self.len };
        for element in iterator {
            // SAFETY: the caller made room for every item.
            unsafe { ptr::write(start.add(len.local), element) };
            len.local += 1;
        }
    }

    /// Adds the items of any iterator, making room as rustc's
    /// `extend_desugared` does: for the rest of its lower bound and one
    /// more, each time it is full.
    fn extend_desugared<I: Iterator<Item = T>>(&mut self, mut iterator: I) {
        while let Some(element) = iterator.next() {
            let len = self.len;
            if len == self.capacity() {
                let (lower, _) = iterator.size_hint();
                self.reserve(lower.saturating_add(1));
            }
            unsafe { ptr::write(self.as_mut_ptr().add(len), element) };
            self.len = len + 1;
        }
    }
}

impl<T> FromIterator<T> for Vec<T> {
    /// rustc's `SpecFromIter`: exactly the room an exact iterator says,
    /// else the first item, then room for the rest of the lower bound
    /// (4 elements at least, 8 of a byte, 1 past 1024 bytes).
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Vec<T> {
        let mut iterator = iter.into_iter();
        if core::iter::trusted_len(&iterator) {
            let mut v = match iterator.size_hint() {
                (_, Some(upper)) => Vec::with_capacity(upper),
                (_, None) => crate::raw_vec::capacity_overflow(),
            };
            // SAFETY: `upper` is how many items there are.
            unsafe { v.extend_reserved(iterator) };
            return v;
        }
        let first = match iterator.next() {
            None => return Vec::new(),
            Some(first) => first,
        };
        let (lower, _) = iterator.size_hint();
        let min = crate::raw_vec::min_non_zero_cap(size_of::<T>());
        let wanted = lower.saturating_add(1);
        let mut v = Vec::with_capacity(if min > wanted { min } else { wanted });
        unsafe { ptr::write(v.as_mut_ptr(), first) };
        v.len = 1;
        v.extend_desugared(iterator);
        v
    }
}

impl<T, A: Allocator> Extend<T> for Vec<T, A> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let iterator = iter.into_iter();
        if core::iter::trusted_len(&iterator) {
            self.extend_trusted(iterator);
        } else {
            self.extend_desugared(iterator);
        }
    }
}

impl<'a, T: Copy + 'a, A: Allocator> Extend<&'a T> for Vec<T, A> {
    fn extend<I: IntoIterator<Item = &'a T>>(&mut self, iter: I) {
        self.extend(iter.into_iter().copied());
    }
}

/// A vector's length kept apart from it while a loop adds elements, so that
/// writing an element cannot change it.
struct SetLenOnDrop<'a> {
    len: &'a mut usize,
    local: usize,
}
impl Drop for SetLenOnDrop<'_> {
    fn drop(&mut self) {
        *self.len = self.local;
    }
}

struct RetainGuard<'a, T, A: Allocator> {
    vec: &'a mut Vec<T, A>,
    original: usize,
    processed: usize,
    deleted: usize,
}
impl<T, A: Allocator> Drop for RetainGuard<'_, T, A> {
    fn drop(&mut self) {
        if self.deleted != 0 && self.processed != self.original {
            // SAFETY: the tail was never moved, and copy permits overlap.
            // After the move only the compacted prefix and tail stay live.
            unsafe {
                let base = self.vec.as_mut_ptr();
                ptr::copy(base.add(self.processed), base.add(self.processed - self.deleted), self.original - self.processed);
            }
        }
        self.vec.len = self.original - self.deleted;
    }
}

/// The values lazily removed by [`Vec::extract_if`].
pub struct ExtractIf<'a, T, F, A: Allocator = Global> {
    state: RetainGuard<'a, T, A>,
    end: usize,
    filter: F,
}

impl<T, F, A: Allocator> Drop for ExtractIf<'_, T, F, A> {
    fn drop(&mut self) {
        // The retain guard restores the unvisited elements on drop.
    }
}

impl<T, F: FnMut(&mut T) -> bool, A: Allocator> Iterator for ExtractIf<'_, T, F, A> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        while self.state.processed < self.end {
            let index = self.state.processed;
            let base = self.state.vec.as_mut_ptr();
            // SAFETY: index denotes the first unvisited initialized value.
            // The temporary exclusive reference ends before the slot moves.
            let current = unsafe { base.add(index) };
            let remove = (self.filter)(unsafe { &mut *current });
            self.state.processed += 1;
            if remove {
                self.state.deleted += 1;
                // SAFETY: the iterator no longer treats this slot as live.
                return Some(unsafe { ptr::read(current) });
            }
            if self.state.deleted != 0 {
                // SAFETY: the destination precedes the source in a hole
                // created by prior removals. Ownership moves exactly once.
                unsafe { ptr::copy_nonoverlapping(current, base.add(index - self.state.deleted), 1) };
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.end - self.state.processed))
    }
}

impl<T: core::fmt::Debug, F, A: Allocator> core::fmt::Debug for ExtractIf<'_, T, F, A> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let base = self.state.vec.as_ptr();
        // SAFETY: the compacted prefix and unvisited tail are initialized.
        let (retained, remainder, skipped_tail) = unsafe {
            (
                core::slice::from_raw_parts(base, self.state.processed - self.state.deleted),
                core::slice::from_raw_parts(base.add(self.state.processed), self.end - self.state.processed),
                core::slice::from_raw_parts(base.add(self.end), self.state.original - self.end),
            )
        };
        f.debug_struct("ExtractIf")
            .field("retained", &retained)
            .field("remainder", &remainder)
            .field("skipped_tail", &skipped_tail)
            .finish_non_exhaustive()
    }
}

/// Drops the values at `base` from `start` to `end`, in order.
pub(crate) unsafe fn drop_range<T>(base: *mut T, start: usize, end: usize) {
    if !core::mem::needs_drop::<T>() {
        return;
    }
    // SAFETY: the caller supplies this initialized interval. Slice drop glue
    // destroys its remaining elements even if an earlier destructor unwinds.
    unsafe { ptr::drop_in_place(core::ptr::slice_from_raw_parts_mut(base.add(start), end - start)); }
}

/// `vec![elem; n]`: `n - 1` clones of `elem`, then `elem`, with room
/// for exactly them.
#[doc(hidden)]
#[inline]
pub fn from_elem<T: Clone>(elem: T, n: usize) -> Vec<T> {
    if core::slice::__is_zero(&elem) {
        // SAFETY: zero bytes are `elem`, and its type has nothing to clone.
        return unsafe { Vec::zeroed(n) };
    }
    let mut v = Vec::with_capacity(n);
    v.extend_with(n, elem);
    // SAFETY: it has this length. Saying so here lets a caller drop bounds
    // checks although `extend_with` stays a call.
    unsafe { v.set_len(n) };
    v
}

// SAFETY: the destructor only accesses T by dropping owned initialized elements.
unsafe impl<#[may_dangle] T, A: Allocator> Drop for Vec<T, A> {
    fn drop(&mut self) {
        unsafe { drop_range(self.as_mut_ptr(), 0, self.len) };
    }
}

impl<T, A: Allocator> Deref for Vec<T, A> {
    type Target = [T];

    #[inline(always)]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, A: Allocator> DerefMut for Vec<T, A> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [T] {
        unsafe { core::slice::from_raw_parts_mut(self.as_mut_ptr(), self.len) }
    }
}

impl<T, I: SliceIndex<[T]>, A: Allocator> Index<I> for Vec<T, A> {
    type Output = I::Output;

    #[track_caller]
    fn index(&self, index: I) -> &I::Output {
        SliceIndex::index(index, self.as_slice())
    }
}

impl<T, I: SliceIndex<[T]>, A: Allocator> IndexMut<I> for Vec<T, A> {
    #[track_caller]
    fn index_mut(&mut self, index: I) -> &mut I::Output {
        SliceIndex::index_mut(index, self.as_mut_slice())
    }
}

impl<T, const N: usize, A: Allocator> Vec<[T; N], A> {
    /// Flattens the arrays into the same allocation in element order.
    #[track_caller]
    pub fn into_flattened(self) -> Vec<T, A> {
        let len = self.len().checked_mul(N).expect("the product of vec len and N shouldn't overflow");
        let capacity = if size_of::<T>() == 0 { usize::MAX } else { self.capacity() * N };
        let (ptr, _, _, allocator) = self.into_raw_parts_with_allocator();
        // SAFETY: arrays are consecutive T values with T's alignment. The
        // allocation is unchanged and every element remains owned exactly once.
        unsafe { Vec::from_raw_parts_in(ptr.cast(), len, capacity, allocator) }
    }
}

impl<T: Clone, A: Allocator + Clone> Clone for Vec<T, A> {
    fn clone(&self) -> Self {
        let mut copy = Self::with_capacity_in(self.len(), self.allocator().clone());
        copy.extend_from_slice(self);
        copy
    }

    fn clone_from(&mut self, source: &Self) {
        self.truncate(source.len());
        let common = self.len();
        self.as_mut_slice().clone_from_slice(&source[..common]);
        self.extend_from_slice(&source[common..]);
    }
}

impl<T> Default for Vec<T> {
    fn default() -> Vec<T> {
        Vec::new()
    }
}

impl<T: fmt::Debug, A: Allocator> fmt::Debug for Vec<T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_slice(), f)
    }
}

impl<T, A: Allocator> core::borrow::Borrow<[T]> for Vec<T, A> {
    fn borrow(&self) -> &[T] {
        self
    }
}

impl<T, A: Allocator> core::borrow::BorrowMut<[T]> for Vec<T, A> {
    fn borrow_mut(&mut self) -> &mut [T] {
        self
    }
}

impl<T: PartialEq<U>, U, A: Allocator, B: Allocator> PartialEq<Vec<U, B>> for Vec<T, A> {
    fn eq(&self, other: &Vec<U, B>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: PartialEq<U>, U, A: Allocator> PartialEq<[U]> for Vec<T, A> {
    fn eq(&self, other: &[U]) -> bool {
        self.as_slice() == other
    }
}

impl<T: PartialEq<U>, U: Clone, A: Allocator> PartialEq<crate::borrow::Cow<'_, [U]>> for Vec<T, A> {
    fn eq(&self, other: &crate::borrow::Cow<'_, [U]>) -> bool {
        self.as_slice() == &**other
    }
}

impl<'a, T: PartialEq<U>, U, A: Allocator> PartialEq<&'a [U]> for Vec<T, A> {
    fn eq(&self, other: &&'a [U]) -> bool {
        self.as_slice() == *other
    }
}

impl<'a, T: PartialEq<U>, U, A: Allocator> PartialEq<&'a mut [U]> for Vec<T, A> {
    fn eq(&self, other: &&'a mut [U]) -> bool {
        self.as_slice() == &**other
    }
}

impl<T: PartialEq<U>, U, const N: usize, A: Allocator> PartialEq<[U; N]> for Vec<T, A> {
    fn eq(&self, other: &[U; N]) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<'a, T: PartialEq<U>, U, const N: usize, A: Allocator> PartialEq<&'a [U; N]> for Vec<T, A> {
    fn eq(&self, other: &&'a [U; N]) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<'a, T: PartialEq<U>, U, A: Allocator> PartialEq<Vec<U, A>> for &'a [T] {
    fn eq(&self, other: &Vec<U, A>) -> bool {
        *self == other.as_slice()
    }
}

impl<'a, T: PartialEq<U>, U, A: Allocator> PartialEq<Vec<U, A>> for &'a mut [T] {
    fn eq(&self, other: &Vec<U, A>) -> bool {
        **self == *other.as_slice()
    }
}

impl<T: PartialEq<U>, U, A: Allocator> PartialEq<Vec<U, A>> for [T] {
    fn eq(&self, other: &Vec<U, A>) -> bool {
        self == other.as_slice()
    }
}

impl<T: Eq, A: Allocator> Eq for Vec<T, A> {}

impl<T: PartialOrd, A: Allocator> PartialOrd for Vec<T, A> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        // Element by element, as slices compare.
        let (a, b) = (self.as_slice(), other.as_slice());
        let n = if a.len() < b.len() { a.len() } else { b.len() };
        for i in 0..n {
            match a[i].partial_cmp(&b[i]) {
                Some(Ordering::Equal) => {}
                other => return other,
            }
        }
        a.len().partial_cmp(&b.len())
    }
}

impl<T: Ord, A: Allocator> Ord for Vec<T, A> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_slice().cmp(other.as_slice())
    }
}

impl<T: Clone> From<&[T]> for Vec<T> {
    fn from(s: &[T]) -> Vec<T> {
        s.to_vec()
    }
}

impl<T: Clone> From<&mut [T]> for Vec<T> {
    fn from(slice: &mut [T]) -> Self {
        slice.to_vec()
    }
}

impl<T: Clone, const N: usize> From<&[T; N]> for Vec<T> {
    fn from(array: &[T; N]) -> Self {
        array[..].to_vec()
    }
}

impl<T: Clone, const N: usize> From<&mut [T; N]> for Vec<T> {
    fn from(array: &mut [T; N]) -> Self {
        array[..].to_vec()
    }
}

impl<T, const N: usize> From<[T; N]> for Vec<T> {
    fn from(array: [T; N]) -> Vec<T> {
        Vec::__from_array(array)
    }
}

impl<T, A: Allocator> IntoIterator for Vec<T, A> {
    type Item = T;
    type IntoIter = IntoIter<T, A>;

    fn into_iter(self) -> Self::IntoIter {
        let me = ManuallyDrop::new(self);
        let buf = unsafe { ptr::read(&me.buf) };
        IntoIter {
            buf,
            start: 0,
            end: me.len,
        }
    }
}

impl<'a, T, A: Allocator> IntoIterator for &'a Vec<T, A> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;

    fn into_iter(self) -> core::slice::Iter<'a, T> {
        self.as_slice().iter()
    }
}

impl<'a, T, A: Allocator> IntoIterator for &'a mut Vec<T, A> {
    type Item = &'a mut T;
    type IntoIter = core::slice::IterMut<'a, T>;

    fn into_iter(self) -> core::slice::IterMut<'a, T> {
        self.as_mut_slice().iter_mut()
    }
}

/// [`Vec::drain`]'s iterator.
pub struct Splice<'a, I: Iterator + 'a, A: Allocator = Global> {
    vec: &'a mut Vec<I::Item, A>,
    removed: IntoIter<I::Item>,
    tail: Vec<I::Item>,
    replace_with: I,
}
impl<I: Iterator, A: Allocator> Iterator for Splice<'_, I, A> {
    type Item = I::Item;
    fn next(&mut self) -> Option<I::Item> { self.removed.next() }
    fn size_hint(&self) -> (usize, Option<usize>) { self.removed.size_hint() }
}
impl<I: Iterator, A: Allocator> DoubleEndedIterator for Splice<'_, I, A> {
    fn next_back(&mut self) -> Option<I::Item> { self.removed.next_back() }
}
impl<I: Iterator, A: Allocator> ExactSizeIterator for Splice<'_, I, A> {}
struct RestoreSpliceTail<'a, T, A: Allocator> {
    vec: &'a mut Vec<T, A>,
    tail: &'a mut Vec<T>,
    armed: bool,
}
impl<T, A: Allocator> Drop for RestoreSpliceTail<'_, T, A> {
    fn drop(&mut self) {
        if self.armed {
            self.vec.append_from(self.tail);
        }
    }
}
impl<I: Iterator, A: Allocator> Drop for Splice<'_, I, A> {
    fn drop(&mut self) {
        let guard = RestoreSpliceTail { vec: self.vec, tail: &mut self.tail, armed: true };
        for value in self.removed.by_ref() { drop(value); }
        for value in self.replace_with.by_ref() {
            // Retain enough capacity to restore the tail during unwinding.
            let additional = guard.tail.len().checked_add(1).expect("capacity overflow");
            guard.vec.reserve(additional);
            guard.vec.push(value);
        }
    }
}

pub struct Drain<'a, T, A: Allocator = Global> {
    vec: &'a mut Vec<T, A>,
    /// The next element it gives, and one past the last.
    start: usize,
    end: usize,
    /// Where the elements after the range are, and how many.
    tail_start: usize,
    tail_len: usize,
}

impl<T, A: Allocator> Drain<'_, T, A> {
    /// The elements not given yet.
    pub fn as_slice(&self) -> &[T] {
        unsafe {
            core::slice::from_raw_parts(self.vec.as_ptr().add(self.start), self.end - self.start)
        }
    }
}

impl<T, A: Allocator> AsRef<[T]> for Drain<'_, T, A> {
    fn as_ref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, A: Allocator> Iterator for Drain<'_, T, A> {
    type Item = T;
    const __TRUSTED_LEN: bool = true;

    fn next(&mut self) -> Option<T> {
        if self.start == self.end {
            return None;
        }
        let value = unsafe { ptr::read(self.vec.as_ptr().add(self.start)) };
        self.start += 1;
        Some(value)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.end - self.start;
        (n, Some(n))
    }
}

impl<T, A: Allocator> DoubleEndedIterator for Drain<'_, T, A> {
    fn next_back(&mut self) -> Option<T> {
        if self.start == self.end {
            return None;
        }
        self.end -= 1;
        Some(unsafe { ptr::read(self.vec.as_ptr().add(self.end)) })
    }
}

impl<T, A: Allocator> ExactSizeIterator for Drain<'_, T, A> {}
impl<T, A: Allocator> core::iter::FusedIterator for Drain<'_, T, A> {}

impl<T, A: Allocator> Drop for Drain<'_, T, A> {
    /// The elements not given, in order, then the tail moved back.
    fn drop(&mut self) {
        let guard = DrainTail { vec: self.vec, start: self.tail_start, len: self.tail_len };
        // SAFETY: the drain owns precisely its remaining initialized interval.
        unsafe { drop_range(guard.vec.as_mut_ptr(), self.start, self.end); }
    }
}

struct DrainTail<'a, T, A: Allocator> { vec: &'a mut Vec<T, A>, start: usize, len: usize }
impl<T, A: Allocator> Drop for DrainTail<'_, T, A> {
    fn drop(&mut self) {
        if self.len != 0 {
            let destination = self.vec.len;
            if self.start != destination {
                // SAFETY: the initialized tail remains owned by this drain.
                // Moving it into the removed interval may overlap.
                unsafe {
                    let base = self.vec.as_mut_ptr();
                    ptr::copy(base.add(self.start), base.add(destination), self.len);
                }
            }
            self.vec.len = destination + self.len;
        }
    }
}

/// A vector's elements, moved out one by one from either end; those
/// not taken are dropped with it, and its memory freed.
pub struct IntoIter<T, A: Allocator = Global> {
    buf: RawVec<T, A>,
    start: usize,
    end: usize,
}

// SAFETY: the iterator exclusively owns its allocation and remaining elements.
unsafe impl<T: Send, A: Allocator + Send> Send for IntoIter<T, A> {}
// SAFETY: shared access exposes only shared references to remaining elements.
unsafe impl<T: Sync, A: Allocator + Sync> Sync for IntoIter<T, A> {}

impl<T, A: Allocator> IntoIter<T, A> {
    /// The elements not taken yet.
    pub fn as_slice(&self) -> &[T] {
        unsafe { core::slice::from_raw_parts(self.buf.ptr().add(self.start), self.end - self.start) }
    }
}

impl<T, A: Allocator> AsRef<[T]> for IntoIter<T, A> {
    fn as_ref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, A: Allocator> IntoIter<T, A> {
    /// A unique view of the elements that have not been yielded.
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: only this iterator owns the remaining initialized interval.
        unsafe { core::slice::from_raw_parts_mut(self.buf.ptr().add(self.start), self.end - self.start) }
    }
}
impl<T> Default for IntoIter<T> {
    fn default() -> Self {
        Vec::new().into_iter()
    }
}
impl<T: Clone, A: Allocator + Clone> Clone for IntoIter<T, A> {
    fn clone(&self) -> Self {
        let mut values = Vec::with_capacity_in(self.len(), self.buf.allocator().clone());
        values.extend_from_slice(self.as_slice());
        values.into_iter()
    }
}
impl<T: fmt::Debug, A: Allocator> fmt::Debug for IntoIter<T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("IntoIter").field(&self.as_slice()).finish()
    }
}

impl<T, A: Allocator> Iterator for IntoIter<T, A> {
    type Item = T;
    const __TRUSTED_LEN: bool = true;

    fn next(&mut self) -> Option<T> {
        if self.start == self.end {
            return None;
        }
        let value = unsafe { ptr::read(self.buf.ptr().add(self.start)) };
        self.start += 1;
        Some(value)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.end - self.start;
        (n, Some(n))
    }

    fn nth(&mut self, n: usize) -> Option<T> {
        let skipped = self.start;
        self.start += core::cmp::min(n, self.end - self.start);
        // SAFETY: the iterator no longer owns the elements before `start`.
        unsafe { drop_range(self.buf.ptr(), skipped, self.start) };
        self.next()
    }

    fn count(self) -> usize {
        self.len()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }
}

impl<T, A: Allocator> DoubleEndedIterator for IntoIter<T, A> {
    fn next_back(&mut self) -> Option<T> {
        if self.start == self.end {
            return None;
        }
        self.end -= 1;
        Some(unsafe { ptr::read(self.buf.ptr().add(self.end)) })
    }

    /// Drops the elements it skips front to back, as rustc's does.
    fn nth_back(&mut self, n: usize) -> Option<T> {
        let end = self.end;
        self.end -= core::cmp::min(n, end - self.start);
        // SAFETY: the iterator no longer owns the elements from `end` on.
        unsafe { drop_range(self.buf.ptr(), self.end, end) };
        self.next_back()
    }
}

impl<T, A: Allocator> ExactSizeIterator for IntoIter<T, A> {}
impl<T, A: Allocator> core::iter::FusedIterator for IntoIter<T, A> {}

// SAFETY: only the owned initialized interval is dropped; no other T is read.
unsafe impl<#[may_dangle] T, A: Allocator> Drop for IntoIter<T, A> {
    fn drop(&mut self) {
        unsafe { drop_range(self.buf.ptr(), self.start, self.end) };
    }
}

impl<T: core::hash::Hash, A: Allocator> core::hash::Hash for Vec<T, A> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        core::hash::Hash::hash(self.as_slice(), state);
    }
}

impl<T, A: Allocator> AsRef<Vec<T, A>> for Vec<T, A> {
    fn as_ref(&self) -> &Self { self }
}

impl<T, A: Allocator> AsMut<Vec<T, A>> for Vec<T, A> {
    fn as_mut(&mut self) -> &mut Self { self }
}

impl<T, A: Allocator> AsRef<[T]> for Vec<T, A> {
    fn as_ref(&self) -> &[T] { self.as_slice() }
}

impl<T, const N: usize, A: Allocator> TryFrom<Vec<T, A>> for [T; N] {
    type Error = Vec<T, A>;
    fn try_from(mut values: Vec<T, A>) -> Result<Self, Self::Error> {
        if values.len() != N { return Err(values); }
        // SAFETY: the allocation contains N initialized elements and has the
        // array's element alignment. The vector relinquishes their ownership
        // before it drops and deallocates its now-empty allocation.
        let array = unsafe {
            let array = ptr::read(values.as_ptr() as *const [T; N]);
            values.set_len(0);
            array
        };
        Ok(array)
    }
}

impl From<&str> for Vec<u8> {
    fn from(value: &str) -> Self { value.as_bytes().to_vec() }
}

impl<T: core::panic::UnwindSafe, A: Allocator + core::panic::UnwindSafe> core::panic::UnwindSafe for Vec<T, A> {}
impl<T: core::panic::RefUnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for Vec<T, A> {}
impl<T: core::panic::UnwindSafe, A: Allocator + core::panic::UnwindSafe> core::panic::UnwindSafe for IntoIter<T, A> {}
impl<T: core::panic::RefUnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for IntoIter<T, A> {}

impl<T, A: Allocator> AsMut<[T]> for Vec<T, A> {fn as_mut(&mut self)->&mut [T]{self.as_mut_slice()}}
impl<T:core::fmt::Debug, A: Allocator> core::fmt::Debug for Drain<'_,T, A>{
 fn fmt(&self,f:&mut core::fmt::Formatter<'_>)->core::fmt::Result{f.debug_tuple("Drain").field(&self.as_slice()).finish()}
}
