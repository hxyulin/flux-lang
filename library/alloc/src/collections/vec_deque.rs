//! An owning ring buffer with constant-time endpoint insertion and removal.
use crate::collections::TryReserveError;
use crate::raw_vec::RawVec;
use core::cmp::Ordering;
use core::hash::{Hash, Hasher};
use core::iter::FusedIterator;
use core::ops::{Index, IndexMut, RangeBounds};
use core::{ptr, slice};

/// Elements occupy the `len` slots beginning at `head`, wrapping at capacity.
/// All other slots are uninitialized. RawVec owns only the allocation; this
/// deque alone owns and drops initialized elements.
pub struct VecDeque<T> {
    buf: RawVec<T>,
    head: usize,
    len: usize,
}
// SAFETY: transferring the deque transfers exclusive ownership of every element.
unsafe impl<T: Send> Send for VecDeque<T> {}
// SAFETY: shared access provides shared element references without mutation.
unsafe impl<T: Sync> Sync for VecDeque<T> {}

impl<T> VecDeque<T> {
    pub const fn new() -> Self {
        Self {
            buf: RawVec::new(),
            head: 0,
            len: 0,
        }
    }
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: RawVec::with_capacity(capacity),
            head: 0,
            len: 0,
        }
    }
    pub fn swap(&mut self,a:usize,b:usize){
        assert!(a<self.len && b<self.len,"index out of bounds");
        // SAFETY: both logical indices identify initialized elements of this
        // exclusively borrowed buffer. swap also permits identical pointers.
        unsafe{ptr::swap(self.buf.ptr().add(self.index(a)),self.buf.ptr().add(self.index(b)));}
    }
    pub fn retain<F:FnMut(&T)->bool>(&mut self,mut keep:F){self.retain_mut(|value|keep(value));}
    pub fn retain_mut<F:FnMut(&mut T)->bool>(&mut self,mut keep:F){
        let original=self.len;self.len=0;
        let mut guard=RetainGuard{deque:self,original,processed:0,deleted:0};
        while guard.processed<original{
            // SAFETY: processed identifies an initialized unvisited slot.
            let current=unsafe{guard.deque.buf.ptr().add(guard.deque.index(guard.processed))};
            // SAFETY: the deque is exclusively borrowed and this reference
            // ends before transferring or destroying its element.
            if !keep(unsafe{&mut *current}){
                guard.processed+=1;guard.deleted+=1;
                // SAFETY: remove ownership before user Drop can unwind.
                unsafe{ptr::drop_in_place(current);}
            }else{
                if guard.deleted!=0{
                    // SAFETY: the earlier logical destination is a hole. Both
                    // slots are aligned and distinct for non-zero-sized T.
                    unsafe{ptr::copy_nonoverlapping(current,guard.deque.buf.ptr().add(guard.deque.index(guard.processed-guard.deleted)),1);}
                }
                guard.processed+=1;
            }
        }
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    // Unlike (head + offset) % capacity, this cannot overflow for ZST capacity.
    fn index(&self, offset: usize) -> usize {
        let tail = self.capacity() - self.head;
        if offset < tail {
            self.head + offset
        } else {
            offset - tail
        }
    }
    /// Reserves space for at least `additional` more elements.
    pub fn reserve(&mut self, additional: usize) {
        if let Err(error) = self.try_reserve(additional) {
            error.handle();
        }
    }

    /// Reserves space without deliberately allocating extra capacity.
    pub fn reserve_exact(&mut self, additional: usize) {
        if let Err(error) = self.try_reserve_exact(additional) {
            error.handle();
        }
    }

    pub fn try_reserve(&mut self, additional: usize) -> Result<(), TryReserveError> {
        self.try_reserve_inner(additional, false)
    }

    pub fn try_reserve_exact(&mut self, additional: usize) -> Result<(), TryReserveError> {
        self.try_reserve_inner(additional, true)
    }

    fn try_reserve_inner(&mut self, additional: usize, exact: bool) -> Result<(), TryReserveError> {
        let old_cap = self.capacity();
        if additional <= old_cap - self.len {
            return Ok(());
        }
        if exact {
            self.buf.try_reserve_exact(self.len, additional)?;
        } else {
            self.buf.try_reserve(self.len, additional)?;
        }

        let first = self.len.min(old_cap - self.head);
        let second = self.len - first;
        if second == 0 {
            return Ok(());
        }
        let growth = self.capacity() - old_cap;
        let base = self.buf.ptr();
        // SAFETY: the old elements retain their physical slots after growth.
        // Moving one span restores the ring invariant in the larger buffer.
        unsafe {
            if second < first && second <= growth {
                ptr::copy_nonoverlapping(base, base.add(old_cap), second);
            } else {
                ptr::copy(base.add(self.head), base.add(self.head + growth), first);
                self.head += growth;
            }
        }
        Ok(())
    }

    /// Shrinks the allocation as far as the live elements permit.
    pub fn shrink_to_fit(&mut self) {
        self.shrink_to(self.len);
    }

    /// Shrinks the allocation while retaining space for `min_capacity` elements.
    pub fn shrink_to(&mut self, min_capacity: usize) {
        let capacity = self.len.max(min_capacity);
        if size_of::<T>() == 0 || capacity >= self.capacity() {
            return;
        }
        self.make_contiguous();
        let base = self.buf.ptr();
        if self.head != 0 {
            // SAFETY: all initialized elements now form one span. Moving it
            // to the start preserves the part retained by RawVec's shrink.
            unsafe { ptr::copy(base.add(self.head), base, self.len) };
            self.head = 0;
        }
        self.buf.shrink_to_fit(capacity);
    }
    pub fn push_back(&mut self, value: T) {
        self.reserve(1);
        let index = self.index(self.len);
        // SAFETY: reservation guarantees this uninitialized tail slot exists.
        unsafe {
            ptr::write(self.buf.ptr().add(index), value);
        }
        self.len += 1;
    }
    pub fn push_front(&mut self, value: T) {
        self.reserve(1);
        self.head = if self.head == 0 {
            self.capacity() - 1
        } else {
            self.head - 1
        };
        // SAFETY: after reservation, the slot before the head is uninitialized.
        unsafe {
            ptr::write(self.buf.ptr().add(self.head), value);
        }
        self.len += 1;
    }

    /// Appends a value and returns an exclusive reference to it.
    #[must_use]
    pub fn push_back_mut(&mut self, value: T) -> &mut T {
        self.push_back(value);
        self.back_mut().unwrap()
    }

    /// Prepends a value and returns an exclusive reference to it.
    #[must_use]
    pub fn push_front_mut(&mut self, value: T) -> &mut T {
        self.push_front(value);
        self.front_mut().unwrap()
    }
    pub fn pop_front(&mut self) -> Option<T> {
        if self.is_empty() {
            return None;
        }
        let index = self.head;
        self.head = if index == self.capacity() - 1 {
            0
        } else {
            index + 1
        };
        self.len -= 1;
        // SAFETY: the old head was initialized. Ownership is removed before
        // returning the value, so a later destructor cannot drop it again.
        Some(unsafe { ptr::read(self.buf.ptr().add(index)) })
    }
    pub fn pop_back(&mut self) -> Option<T> {
        if self.is_empty() {
            return None;
        }
        self.len -= 1;
        let index = self.index(self.len);
        // SAFETY: the former final element is initialized and now removed.
        Some(unsafe { ptr::read(self.buf.ptr().add(index)) })
    }

    /// Removes the first element if the predicate accepts it.
    pub fn pop_front_if(&mut self, predicate: impl FnOnce(&mut T) -> bool) -> Option<T> {
        if predicate(self.front_mut()?) { self.pop_front() } else { None }
    }

    /// Removes the last element if the predicate accepts it.
    pub fn pop_back_if(&mut self, predicate: impl FnOnce(&mut T) -> bool) -> Option<T> {
        if predicate(self.back_mut()?) { self.pop_back() } else { None }
    }

    /// Inserts `value` at `index`, shifting the nearer end of the deque.
    ///
    /// # Panics
    /// Panics when `index` exceeds the deque's length.
    pub fn insert(&mut self, index: usize, value: T) {
        let len = self.len;
        assert!(index <= len, "insertion index out of bounds");
        if index < len - index {
            self.push_front(value);
            for i in 0..index {
                self.swap(i, i + 1);
            }
        } else {
            self.push_back(value);
            for i in (index..len).rev() {
                self.swap(i, i + 1);
            }
        }
    }

    /// Inserts a value and returns an exclusive reference to it.
    #[must_use]
    pub fn insert_mut(&mut self, index: usize, value: T) -> &mut T {
        self.insert(index, value);
        self.get_mut(index).unwrap()
    }

    /// Removes and returns the element at `index`, preserving the other elements' order.
    pub fn remove(&mut self, index: usize) -> Option<T> {
        if index >= self.len {
            return None;
        }
        if index < self.len / 2 {
            for i in (1..=index).rev() {
                self.swap(i - 1, i);
            }
            self.pop_front()
        } else {
            for i in index + 1..self.len {
                self.swap(i - 1, i);
            }
            self.pop_back()
        }
    }

    /// Removes a value and puts the first element in its place.
    pub fn swap_remove_front(&mut self, index: usize) -> Option<T> {
        if index >= self.len {
            return None;
        }
        self.swap(0, index);
        self.pop_front()
    }

    /// Removes a value and puts the last element in its place.
    pub fn swap_remove_back(&mut self, index: usize) -> Option<T> {
        if index >= self.len {
            return None;
        }
        self.swap(index, self.len - 1);
        self.pop_back()
    }

    /// Moves all values from `other` to the end of this deque.
    pub fn append(&mut self, other: &mut Self) {
        self.reserve(other.len);
        while let Some(value) = other.pop_front() {
            self.push_back(value);
        }
    }

    /// Splits the deque at `index`, returning the tail.
    #[track_caller]
    #[must_use]
    pub fn split_off(&mut self, index: usize) -> Self {
        assert!(index <= self.len, "`at` out of bounds");
        let mut tail = Self::with_capacity(self.len - index);
        while self.len > index {
            tail.push_front(self.pop_back().unwrap());
        }
        tail
    }

    /// Keeps the first `len` elements, dropping the rest.
    pub fn truncate(&mut self, len: usize) {
        if len < self.len {
            let count = self.len - len;
            let start = self.index(len);
            self.len = len;
            self.drop_removed(start, count);
        }
    }

    /// Keeps the last `len` elements, dropping the rest.
    pub fn retain_back(&mut self, len: usize) {
        if len < self.len {
            let count = self.len - len;
            let start = self.head;
            self.head = self.index(count);
            self.len = len;
            self.drop_removed(start, count);
        }
    }

    fn drop_removed(&mut self, start: usize, count: usize) {
        if !core::mem::needs_drop::<T>() {
            return;
        }
        let first = count.min(self.capacity() - start);
        let second = count - first;
        let base = self.buf.ptr();
        // SAFETY: these two spans were initialized and have just been
        // removed from the deque. The guard destroys the second span if a
        // destructor in the first span unwinds.
        let _later = core::mem::DropGuard::new(base, |base| unsafe {
            crate::vec::drop_range(base, 0, second);
        });
        unsafe { crate::vec::drop_range(base, start, start + first) };
    }

    /// Resizes by cloning `value` to fill any newly appended elements.
    pub fn resize(&mut self, len: usize, value: T)
    where T: Clone,
    {
        if len <= self.len {
            self.truncate(len);
            return;
        }
        let additional = len - self.len;
        self.reserve(additional);
        for _ in 1..additional {
            self.push_back(value.clone());
        }
        self.push_back(value);
    }

    /// Resizes by calling `make` for each newly appended element.
    pub fn resize_with(&mut self, len: usize, mut make: impl FnMut() -> T) {
        self.reserve(len.saturating_sub(self.len));
        while self.len < len {
            self.push_back(make());
        }
        self.truncate(len);
    }

    /// Rotates the first `mid` elements to the back without allocating.
    ///
    /// # Panics
    /// Panics when `mid` exceeds the deque's length.
    pub fn rotate_left(&mut self, mid: usize) {
        assert!(mid <= self.len, "rotation count exceeds deque length");
        if mid <= self.len - mid {
            for _ in 0..mid {
                let value = self.pop_front().unwrap();
                self.push_back(value);
            }
        } else {
            for _ in 0..self.len - mid {
                let value = self.pop_back().unwrap();
                self.push_front(value);
            }
        }
    }
    /// Rotates the last `count` elements to the front without allocating.
    ///
    /// # Panics
    /// Panics when `count` exceeds the deque's length.
    pub fn rotate_right(&mut self, count: usize) {
        assert!(count <= self.len, "rotation count exceeds deque length");
        self.rotate_left(self.len - count);
    }
    pub fn get(&self, offset: usize) -> Option<&T> {
        if offset >= self.len {
            return None;
        }
        // SAFETY: this logical position is initialized and the shared borrow
        // prevents mutation or allocation changes for the returned lifetime.
        Some(unsafe { &*self.buf.ptr().add(self.index(offset)) })
    }
    pub fn get_mut(&mut self, offset: usize) -> Option<&mut T> {
        if offset >= self.len {
            return None;
        }
        // SAFETY: this initialized position is exclusively borrowed with self.
        Some(unsafe { &mut *self.buf.ptr().add(self.index(offset)) })
    }
    pub fn front(&self) -> Option<&T> {
        self.get(0)
    }
    pub fn front_mut(&mut self) -> Option<&mut T> {
        self.get_mut(0)
    }
    pub fn back(&self) -> Option<&T> {
        if self.len == 0 {
            None
        } else {
            self.get(self.len - 1)
        }
    }
    pub fn back_mut(&mut self) -> Option<&mut T> {
        if self.len == 0 {
            None
        } else {
            self.get_mut(self.len - 1)
        }
    }
    /// Returns the two initialized contiguous spans, in logical order.
    pub fn as_slices(&self) -> (&[T], &[T]) {
        let first = self.len.min(self.capacity() - self.head);
        // SAFETY: the ring invariant establishes initialized spans head..end
        // and 0..remaining. Empty spans retain RawVec's aligned non-null pointer.
        unsafe {
            (
                slice::from_raw_parts(self.buf.ptr().add(self.head), first),
                slice::from_raw_parts(self.buf.ptr(), self.len - first),
            )
        }
    }

    /// Searches a deque sorted in ascending order.
    pub fn binary_search(&self, target: &T) -> Result<usize, usize>
    where T: Ord,
    {
        self.binary_search_by(|value| value.cmp(target))
    }

    /// Searches a deque ordered by the supplied comparison.
    pub fn binary_search_by<'a, F: FnMut(&'a T) -> Ordering>(
        &'a self, mut compare: F,
    ) -> Result<usize, usize> {
        let (front, back) = self.as_slices();
        let split = front.len();
        match back.first().map(|element| compare(element)) {
            Some(Ordering::Equal) => Ok(split),
            Some(Ordering::Less) => back
                .binary_search_by(compare)
                .map(|index| split + index)
                .map_err(|index| split + index),
            _ => front.binary_search_by(compare),
        }
    }

    /// Searches a deque sorted by `key`. Returns the matching index or insertion point.
    pub fn binary_search_by_key<'a, B: Ord, F: FnMut(&'a T) -> B>(
        &'a self,
        target: &B,
        mut key: F,
    ) -> Result<usize, usize> {
        self.binary_search_by(|element| key(element).cmp(target))
    }

    /// Finds the first element outside the predicate's initial true partition.
    pub fn partition_point<P: FnMut(&T) -> bool>(&self, mut predicate: P) -> usize {
        let mut low = 0;
        let mut high = self.len;
        while low < high {
            let mid = low + (high - low) / 2;
            if predicate(self.get(mid).unwrap()) {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        low
    }

    /// Makes all elements contiguous without allocating, preserving their order.
    pub fn make_contiguous(&mut self) -> &mut [T] {
        if size_of::<T>() == 0 || self.len == 0 {
            self.head = 0;
        }
        let capacity = self.capacity();
        let available = capacity - self.head;
        if self.len > available {
            let front = available;
            let back = self.len - front;
            let free = capacity - self.len;
            let base = self.buf.ptr();
            // SAFETY: the two initialized spans end at capacity and back.
            // Each move keeps the other span intact until it has been placed.
            if front <= free {
                unsafe {
                    ptr::copy(base, base.add(front), back);
                    ptr::copy_nonoverlapping(base.add(self.head), base, front);
                }
                self.head = 0;
            } else if back <= free {
                unsafe {
                    ptr::copy(base.add(self.head), base.add(free), front);
                    ptr::copy_nonoverlapping(base, base.add(free + front), back);
                }
                self.head = free;
            } else {
                // The gap is smaller than either live span. Rotating the
                // entire ring is linear in the number of live elements.
                let ring = unsafe {
                    slice::from_raw_parts_mut(base.cast::<core::mem::MaybeUninit<T>>(), capacity)
                };
                ring.rotate_left(self.head);
                self.head = 0;
            }
        }
        self.as_mut_slices().0
    }

    pub fn as_mut_slices(&mut self) -> (&mut [T], &mut [T]) {
        let first = self.len.min(self.capacity() - self.head);
        // SAFETY: both initialized spans are disjoint, even when one is empty.
        // The exclusive self borrow prevents reallocation or other references.
        unsafe {
            (
                slice::from_raw_parts_mut(self.buf.ptr().add(self.head), first),
                slice::from_raw_parts_mut(self.buf.ptr(), self.len - first),
            )
        }
    }
    pub fn clear(&mut self) {
        let guard = DropGuard(self);
        while let Some(value) = guard.0.pop_front() {
            drop(value);
        }
    }
    /// Removes a range, yielding its elements from either end.
    /// Unconsumed elements are dropped when the iterator is dropped.
    ///
    /// # Panics
    /// Panics if the range is out of bounds or its start exceeds its end.
    #[track_caller]
    pub fn drain<R: RangeBounds<usize>>(&mut self, range: R) -> Drain<'_, T> {
        let len = self.len;
        let core::ops::Range { start, end } = core::slice::range(range, ..len);
        // Keep only the prefix visible. Forgetting Drain may leak the detached
        // range and tail, but cannot expose moved or uninitialized elements.
        self.len = start;
        Drain {
            deque: self,
            front: start,
            back: end,
            tail_start: end,
            tail_len: len - end,
        }
    }
    pub fn iter(&self) -> Iter<'_, T> {
        let (first, second) = self.as_slices();
        Iter {
            first: first.iter(),
            second: second.iter(),
        }
    }

    /// Iterates over the selected range in queue order.
    ///
    /// # Panics
    /// Panics if the range is reversed or extends past the queue.
    pub fn range<R: RangeBounds<usize>>(&self, range: R) -> Iter<'_, T> {
        let range = slice::range(range, ..self.len());
        let (first, second) = self.as_slices();
        let boundary = first.len();
        Iter {
            first: first[range.start.min(boundary)..range.end.min(boundary)].iter(),
            second: second[range.start.saturating_sub(boundary)..range.end.saturating_sub(boundary)]
                .iter(),
        }
    }

    /// Iterates mutably over the selected range in queue order.
    ///
    /// # Panics
    /// Panics if the range is reversed or extends past the queue.
    pub fn range_mut<R: RangeBounds<usize>>(&mut self, range: R) -> IterMut<'_, T> {
        let range = slice::range(range, ..self.len());
        let (first, second) = self.as_mut_slices();
        let boundary = first.len();
        IterMut {
            first: first[range.start.min(boundary)..range.end.min(boundary)].iter_mut(),
            second: second[range.start.saturating_sub(boundary)..range.end.saturating_sub(boundary)]
                .iter_mut(),
        }
    }

    /// Tests whether any element equals `value`, including across the wrap.
    pub fn contains(&self, value: &T) -> bool
    where
        T: PartialEq,
    {
        let (first, second) = self.as_slices();
        first.contains(value) || second.contains(value)
    }
    pub fn iter_mut(&mut self) -> IterMut<'_, T> {
        let (first, second) = self.as_mut_slices();
        IterMut {
            first: first.iter_mut(),
            second: second.iter_mut(),
        }
    }
}
struct DropGuard<'a, T>(&'a mut VecDeque<T>);
impl<T> Drop for DropGuard<'_, T> {
    fn drop(&mut self) {
        while let Some(value) = self.0.pop_front() {
            drop(value);
        }
    }
}
// SAFETY: T is accessed only to drop owned initialized elements. RawVec's
// PhantomData<T> retains destructor obligations when T itself needs dropping.
unsafe impl<#[may_dangle] T> Drop for VecDeque<T> {
    fn drop(&mut self) {
        self.clear();
    }
}
impl<T> Default for VecDeque<T> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T: Clone> Clone for VecDeque<T> {
    fn clone(&self) -> Self {
        let mut result = Self::with_capacity(self.len);
        for value in self {
            result.push_back(value.clone());
        }
        result
    }
}
impl<T: PartialEq> PartialEq for VecDeque<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.iter().eq(other.iter())
    }
}

impl<T: Eq> Eq for VecDeque<T> {}

impl<T: PartialOrd> PartialOrd for VecDeque<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.iter().partial_cmp(other.iter())
    }
}

impl<T: Ord> Ord for VecDeque<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.iter().cmp(other.iter())
    }
}

impl<T: Hash> Hash for VecDeque<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_length_prefix(self.len);
        for value in self {
            value.hash(state);
        }
    }
}

macro_rules! deque_array_eq {
    ($($rhs:ty),+ $(,)?) => {$(
        impl<T: PartialEq<U>, U, const N: usize> PartialEq<$rhs> for VecDeque<T> {
            fn eq(&self, other: &$rhs) -> bool {
                self.len == N && self.iter().eq(other.iter())
            }
        }
    )+};
}
deque_array_eq!([U; N], &[U; N], &mut [U; N]);

macro_rules! deque_slice_eq {
    ($($rhs:ty),+ $(,)?) => {$(
        impl<T: PartialEq<U>, U> PartialEq<$rhs> for VecDeque<T> {
            fn eq(&self, other: &$rhs) -> bool {
                self.len == other.len() && self.iter().eq(other.iter())
            }
        }
    )+};
}
deque_slice_eq!(crate::vec::Vec<U>, &[U], &mut [U]);

impl<T: core::fmt::Debug> core::fmt::Debug for VecDeque<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}
impl<T> Extend<T> for VecDeque<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, values: I) {
        for value in values {
            self.push_back(value);
        }
    }
}
impl<T> FromIterator<T> for VecDeque<T> {
    fn from_iter<I: IntoIterator<Item = T>>(values: I) -> Self {
        let mut result = Self::new();
        result.extend(values);
        result
    }
}
impl<T, const N: usize> From<[T; N]> for VecDeque<T> {
    fn from(values: [T; N]) -> Self {
        values.into_iter().collect()
    }
}
impl<T> Index<usize> for VecDeque<T> {
    type Output = T;
    #[track_caller]
    fn index(&self, index: usize) -> &T {
        self.get(index).expect("out of bounds access")
    }
}
impl<T> IndexMut<usize> for VecDeque<T> {
    #[track_caller]
    fn index_mut(&mut self, index: usize) -> &mut T {
        self.get_mut(index).expect("out of bounds access")
    }
}

pub struct Iter<'a, T> {
    first: slice::Iter<'a, T>,
    second: slice::Iter<'a, T>,
}
impl<T> Default for Iter<'_, T> {
    fn default() -> Self { Self { first: Default::default(), second: Default::default() } }
}
impl<T: core::fmt::Debug> core::fmt::Debug for Iter<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Iter").field(&self.first.as_slice()).field(&self.second.as_slice()).finish()
    }
}
impl<T> Clone for Iter<'_, T> {
    fn clone(&self) -> Self {
        Self {
            first: self.first.clone(),
            second: self.second.clone(),
        }
    }
}
impl<'a, T> Iterator for Iter<'a, T> {
    type Item = &'a T;
    fn next(&mut self) -> Option<&'a T> {
        self.first.next().or_else(|| self.second.next())
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.first.len() + self.second.len();
        (len, Some(len))
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        let first = self.first.len();
        if n < first {
            return self.first.nth(n);
        }
        self.first = Default::default();
        self.second.nth(n - first)
    }

    fn count(self) -> usize {
        self.len()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }
}
impl<'a, T> DoubleEndedIterator for Iter<'a, T> {
    fn next_back(&mut self) -> Option<&'a T> {
        self.second.next_back().or_else(|| self.first.next_back())
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        let second = self.second.len();
        if n < second {
            return self.second.nth_back(n);
        }
        self.second = Default::default();
        self.first.nth_back(n - second)
    }
}
impl<T> ExactSizeIterator for Iter<'_, T> {
    fn len(&self) -> usize {
        self.first.len() + self.second.len()
    }
}
impl<T> FusedIterator for Iter<'_, T> {}
pub struct IterMut<'a, T> {
    first: slice::IterMut<'a, T>,
    second: slice::IterMut<'a, T>,
}
impl<T> Default for IterMut<'_, T> {
    fn default() -> Self { Self { first: Default::default(), second: Default::default() } }
}
impl<T: core::fmt::Debug> core::fmt::Debug for IterMut<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("IterMut").field(&self.first.as_slice()).field(&self.second.as_slice()).finish()
    }
}
impl<'a, T> Iterator for IterMut<'a, T> {
    type Item = &'a mut T;
    fn next(&mut self) -> Option<&'a mut T> {
        self.first.next().or_else(|| self.second.next())
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.first.len() + self.second.len();
        (len, Some(len))
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        let first = self.first.len();
        if n < first {
            return self.first.nth(n);
        }
        self.first = Default::default();
        self.second.nth(n - first)
    }

    fn count(self) -> usize {
        self.len()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }
}
impl<'a, T> DoubleEndedIterator for IterMut<'a, T> {
    fn next_back(&mut self) -> Option<&'a mut T> {
        self.second.next_back().or_else(|| self.first.next_back())
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        let second = self.second.len();
        if n < second {
            return self.second.nth_back(n);
        }
        self.second = Default::default();
        self.first.nth_back(n - second)
    }
}
impl<T> ExactSizeIterator for IterMut<'_, T> {
    fn len(&self) -> usize {
        self.first.len() + self.second.len()
    }
}
impl<T> FusedIterator for IterMut<'_, T> {}
impl<'a, T> IntoIterator for &'a VecDeque<T> {
    type Item = &'a T;
    type IntoIter = Iter<'a, T>;
    fn into_iter(self) -> Iter<'a, T> {
        self.iter()
    }
}
impl<'a, T> IntoIterator for &'a mut VecDeque<T> {
    type Item = &'a mut T;
    type IntoIter = IterMut<'a, T>;
    fn into_iter(self) -> IterMut<'a, T> {
        self.iter_mut()
    }
}
#[derive(Clone)]
pub struct IntoIter<T> {
    deque: VecDeque<T>,
}
impl<T: core::fmt::Debug> core::fmt::Debug for IntoIter<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("IntoIter").field(&self.deque).finish()
    }
}
impl<T> Iterator for IntoIter<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.deque.pop_front()
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.deque.len, Some(self.deque.len))
    }

    fn count(self) -> usize {
        self.len()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }

    fn nth(&mut self, n: usize) -> Option<T> {
        self.deque.drain(..core::cmp::min(n, self.deque.len));
        self.deque.pop_front()
    }
}
impl<T> DoubleEndedIterator for IntoIter<T> {
    fn next_back(&mut self) -> Option<T> {
        self.deque.pop_back()
    }

    fn nth_back(&mut self, n: usize) -> Option<T> {
        self.deque.truncate(self.deque.len.saturating_sub(n));
        self.deque.pop_back()
    }
}
impl<T> ExactSizeIterator for IntoIter<T> {
    fn len(&self) -> usize {
        self.deque.len
    }
}
impl<T> FusedIterator for IntoIter<T> {}
impl<T> IntoIterator for VecDeque<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;
    fn into_iter(self) -> IntoIter<T> {
        IntoIter { deque: self }
    }
}

impl<T: core::panic::UnwindSafe> core::panic::UnwindSafe for VecDeque<T> {}
impl<T: core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for VecDeque<T> {}

/// An iterator owning a removed range while exclusively borrowing its deque.
pub struct Drain<'a, T> {
    deque: &'a mut VecDeque<T>,
    front: usize,
    back: usize,
    tail_start: usize,
    tail_len: usize,
}

impl<T: core::fmt::Debug> core::fmt::Debug for Drain<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let start = self.deque.len;
        f.debug_tuple("Drain")
            .field(&(self.tail_start - start))
            .field(&self.front)
            .field(&self.tail_len)
            .field(&(self.back - self.front))
            .finish()
    }
}

impl<T> Iterator for Drain<'_, T> {
    type Item = T;
    const __TRUSTED_LEN: bool = true;

    fn next(&mut self) -> Option<T> {
        if self.front == self.back {
            return None;
        }
        let index = self.deque.index(self.front);
        self.front += 1;
        // SAFETY: this initialized slot belongs to the detached range. Advancing
        // front transfers ownership exactly once, including for zero-sized T.
        Some(unsafe { ptr::read(self.deque.buf.ptr().add(index)) })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.back - self.front;
        (len, Some(len))
    }
}

impl<T> DoubleEndedIterator for Drain<'_, T> {
    fn next_back(&mut self) -> Option<T> {
        if self.front == self.back {
            return None;
        }
        self.back -= 1;
        let index = self.deque.index(self.back);
        // SAFETY: back was decremented before moving the initialized slot out;
        // it is no longer part of the remaining range or the deque's prefix.
        Some(unsafe { ptr::read(self.deque.buf.ptr().add(index)) })
    }
}
impl<T> ExactSizeIterator for Drain<'_, T> {}
impl<T> FusedIterator for Drain<'_, T> {}

impl<T> Drain<'_, T> {
    /// Closes the gap the drained range leaves by moving the shorter of the
    /// parts before and after it.
    fn close_gap(&mut self) {
        let head_len = self.deque.len;
        let drained = self.tail_start - head_len;
        if head_len < self.tail_len {
            for offset in (0..head_len).rev() {
                self.move_element(offset, offset + drained);
            }
            self.deque.head = self.deque.index(drained);
        } else {
            for offset in 0..self.tail_len {
                self.move_element(self.tail_start + offset, head_len + offset);
            }
            if head_len == 0 {
                self.deque.head = 0;
            }
        }
        self.deque.len = head_len + self.tail_len;
    }

    fn move_element(&mut self, from: usize, to: usize) {
        let (from, to) = (self.deque.index(from), self.deque.index(to));
        // SAFETY: both logical indices are below the original length. The
        // callers move towards the gap, each element into a slot that was
        // drained or already moved from.
        unsafe { ptr::copy(self.deque.buf.ptr().add(from), self.deque.buf.ptr().add(to), 1) };
    }
}

// Finish dropping the detached range and close the gap even if an element's
// destructor unwinds. A second destructor panic during unwinding aborts as usual.
struct DrainGuard<'a, 'b, T>(&'a mut Drain<'b, T>);
impl<T> Drop for DrainGuard<'_, '_, T> {
    fn drop(&mut self) {
        while let Some(value) = self.0.next() {
            drop(value);
        }
        self.0.close_gap();
    }
}
impl<T> Drop for Drain<'_, T> {
    fn drop(&mut self) {
        let guard = DrainGuard(self);
        while let Some(value) = guard.0.next() {
            drop(value);
        }
    }
}

impl<T> From<crate::vec::Vec<T>> for VecDeque<T> {
    fn from(values: crate::vec::Vec<T>) -> Self {
        let (pointer,len,capacity)=values.into_raw_parts();
        // SAFETY: the vector transferred its allocation and initialized range.
        Self { buf:unsafe{RawVec::from_raw_parts(pointer,capacity)},head:0,len }
    }
}
impl<T> From<VecDeque<T>> for crate::vec::Vec<T> {
    fn from(deque: VecDeque<T>) -> Self {
        let len=deque.len;
        let capacity=deque.capacity();
        let first=len.min(capacity-deque.head);
        // Allocate before suppressing the deque's destructor, so allocation
        // failure leaves its initialized elements owned by the deque.
        let mut temporary=crate::vec::Vec::with_capacity(if first<len { first.min(len-first) } else { 0 });
        let values=core::mem::ManuallyDrop::new(deque);
        let pointer=values.buf.ptr();
        // SAFETY: only initialized spans are moved. ManuallyDrop transfers the
        // allocation to the vector, whose single initialized range is rebuilt.
        unsafe {
            if core::mem::size_of::<T>()==0 {
                return crate::vec::Vec::from_raw_parts(pointer,len,capacity);
            }
            if first==len {
                ptr::copy(pointer.add(values.head),pointer,len);
            } else {
                let second=len-first;
                if first<=second {
                    for index in 0..first { temporary.push(ptr::read(pointer.add(values.head+index))); }
                    ptr::copy(pointer,pointer.add(first),second);
                    for (index,value) in temporary.into_iter().enumerate(){ptr::write(pointer.add(index),value);}
                } else {
                    for index in 0..second { temporary.push(ptr::read(pointer.add(index))); }
                    ptr::copy(pointer.add(values.head),pointer,first);
                    for (index,value) in temporary.into_iter().enumerate(){ptr::write(pointer.add(first+index),value);}
                }
            }
            crate::vec::Vec::from_raw_parts(pointer,len,capacity)
        }
    }
}

impl<'a, T: 'a + Copy> Extend<&'a T> for VecDeque<T> {
    fn extend<I: IntoIterator<Item = &'a T>>(&mut self, iter: I) {
        for &value in iter { self.push_back(value); }
    }
}

struct RetainGuard<'a,T>{deque:&'a mut VecDeque<T>,original:usize,processed:usize,deleted:usize}
impl<T> Drop for RetainGuard<'_,T>{
    fn drop(&mut self){
        if self.deleted!=0{
            for read in self.processed..self.original{
                // SAFETY: unvisited elements still own their slots; each moves
                // once into an earlier hole, including across the ring boundary.
                unsafe{ptr::copy_nonoverlapping(self.deque.buf.ptr().add(self.deque.index(read)),self.deque.buf.ptr().add(self.deque.index(read-self.deleted)),1);}
            }
        }
        self.deque.len=self.original-self.deleted;
    }
}
