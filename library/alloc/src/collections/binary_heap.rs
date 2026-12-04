//! A max-heap with contiguous storage and logarithmic insertion/removal.
use crate::vec::{self, Vec};
use core::iter::FusedIterator;
use core::slice;

pub struct BinaryHeap<T> {
    data: Vec<T>,
}
impl<T> BinaryHeap<T> {
    pub const fn new() -> Self {
        Self { data: Vec::new() }
    }
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            data: Vec::with_capacity(capacity),
        }
    }
    pub fn len(&self) -> usize {
        self.data.len()
    }
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
    pub fn capacity(&self) -> usize {
        self.data.capacity()
    }
    pub fn reserve(&mut self, additional: usize) {
        self.data.reserve(additional);
    }
    pub fn reserve_exact(&mut self, additional: usize) {
        self.data.reserve_exact(additional);
    }
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), crate::collections::TryReserveError> {
        self.data.try_reserve(additional)
    }
    pub fn try_reserve_exact(&mut self, additional: usize) -> Result<(), crate::collections::TryReserveError> {
        self.data.try_reserve_exact(additional)
    }
    pub fn shrink_to_fit(&mut self) {
        self.data.shrink_to_fit();
    }
    pub fn shrink_to(&mut self, min_capacity: usize) {
        self.data.shrink_to(min_capacity);
    }
    pub fn peek(&self) -> Option<&T> {
        self.data.first()
    }
    pub fn as_slice(&self) -> &[T] {
        &self.data
    }
    pub fn clear(&mut self) {
        self.data.clear();
    }
    pub fn into_vec(self) -> Vec<T> {
        self.data
    }
    pub fn drain(&mut self) -> Drain<'_, T> { Drain { iter: self.data.drain(..) } }
    pub fn iter(&self) -> Iter<'_, T> {
        Iter {
            inner: self.data.iter(),
        }
    }
}
impl<T: Ord> BinaryHeap<T> {
    pub fn peek_mut(&mut self) -> Option<PeekMut<'_, T>> {
        if self.is_empty() {
            None
        } else {
            Some(PeekMut { heap: self, original_len: None })
        }
    }
    fn sift_down(&mut self, mut root: usize, end: usize) {
        while root < end / 2 {
            let left = root * 2 + 1;
            let right = left + 1;
            let child = if right < end && self.data[left] <= self.data[right] {
                right
            } else {
                left
            };
            if self.data[root] >= self.data[child] {
                break;
            }
            self.data.swap(root, child);
            root = child;
        }
    }
    fn rebuild(&mut self) {
        let mut root = self.len() / 2;
        while root != 0 {
            root -= 1;
            self.sift_down(root, self.len());
        }
    }
    pub fn push(&mut self, value: T) {
        self.data.push(value);
        self.sift_up(self.len() - 1);
    }
    fn sift_up(&mut self, mut child: usize) {
        while child != 0 {
            let parent = (child - 1) / 2;
            if self.data[parent] >= self.data[child] {
                break;
            }
            self.data.swap(parent, child);
            child = parent;
        }
    }
    pub fn pop(&mut self) -> Option<T> {
        if self.is_empty() {
            return None;
        }
        let result = self.data.swap_remove(0);
        self.sift_down(0, self.len());
        Some(result)
    }
    pub fn append(&mut self, other: &mut Self) {
        if self.len() < other.len() {
            core::mem::swap(self, other);
        }
        let start = self.len();
        self.data.append(&mut other.data);
        self.rebuild_tail(start);
    }
    /// Restores heap order when only the elements from `start` on may break
    /// it, by whichever way rustc expects to take fewer comparisons.
    fn rebuild_tail(&mut self, start: usize) {
        let len = self.len();
        let tail = len - start;
        if tail == 0 {
            return;
        }
        let rebuild = if start < tail {
            true
        } else if len <= 2048 {
            2 * len < tail * start.ilog2() as usize
        } else {
            2 * len < tail * 11
        };
        if rebuild {
            self.rebuild();
        } else {
            for index in start..len {
                self.sift_up(index);
            }
        }
    }
    /// Keeps only elements accepted by the predicate and restores heap order.
    pub fn retain<F: FnMut(&T) -> bool>(&mut self, mut keep: F) {
        let mut guard = RebuildOnDrop { heap: self, removed: false };
        let removed = &mut guard.removed;
        guard.heap.data.retain(|element| {
            let keep = keep(element);
            *removed |= !keep;
            keep
        });
    }
    pub fn into_sorted_vec(mut self) -> Vec<T> {
        let mut end = self.len();
        while end > 1 {
            end -= 1;
            self.data.swap(0, end);
            self.sift_down(0, end);
        }
        self.data
    }
}

struct RebuildOnDrop<'a, T: Ord> {
    heap: &'a mut BinaryHeap<T>,
    removed: bool,
}

impl<T: Ord> Drop for RebuildOnDrop<'_, T> {
    fn drop(&mut self) {
        if self.removed {
            self.heap.rebuild();
        }
    }
}

/// A mutable reference to the maximum element, restoring heap order on drop.
pub struct PeekMut<'a, T: Ord> {
    heap: &'a mut BinaryHeap<T>,
    original_len: Option<usize>,
}
impl<T: Ord> core::ops::Deref for PeekMut<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.heap.data[0]
    }
}
impl<T: Ord> core::ops::DerefMut for PeekMut<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        if self.original_len.is_none() && self.heap.len() > 1 {
            self.original_len = Some(self.heap.len());
            // SAFETY: all elements remain initialized. Hiding the tail keeps
            // the heap valid if a mutated guard is forgotten instead of dropped.
            unsafe { self.heap.data.set_len(1); }
        }
        &mut self.heap.data[0]
    }
}
impl<T: Ord> PeekMut<'_, T> {
    pub fn pop(mut this: Self) -> T {
        if let Some(len) = this.original_len.take() {
            // SAFETY: the guard only hid these initialized elements.
            unsafe { this.heap.data.set_len(len); }
        }
        this.heap.pop().unwrap()
    }
}
impl<T: Ord> Drop for PeekMut<'_, T> {
    fn drop(&mut self) {
        if let Some(len) = self.original_len {
            // SAFETY: no operation could access or drop the hidden tail.
            unsafe { self.heap.data.set_len(len); }
            self.heap.sift_down(0, len);
        }
    }
}
impl<T: Ord + core::fmt::Debug> core::fmt::Debug for PeekMut<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("PeekMut").field(&**self).finish()
    }
}
impl<T> Default for BinaryHeap<T> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T: Clone> Clone for BinaryHeap<T> {
    fn clone(&self) -> Self {
        Self {
            data: self.data.clone(),
        }
    }
}
impl<T: core::fmt::Debug> core::fmt::Debug for BinaryHeap<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}
impl<T: Ord> From<Vec<T>> for BinaryHeap<T> {
    fn from(data: Vec<T>) -> Self {
        let mut result = Self { data };
        result.rebuild();
        result
    }
}
impl<T: Ord, const N: usize> From<[T; N]> for BinaryHeap<T> {
    fn from(data: [T; N]) -> Self {
        Self::from(Vec::from(data))
    }
}
impl<T: Ord> FromIterator<T> for BinaryHeap<T> {
    fn from_iter<I: IntoIterator<Item = T>>(values: I) -> Self {
        Self::from(values.into_iter().collect::<Vec<T>>())
    }
}
impl<T: Ord> Extend<T> for BinaryHeap<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, values: I) {
        for value in values {
            self.push(value);
        }
    }
}
pub struct Iter<'a, T> {
    inner: slice::Iter<'a, T>,
}
impl<T> Default for Iter<'_, T> {
    fn default() -> Self { Self { inner: Default::default() } }
}
impl<T: core::fmt::Debug> core::fmt::Debug for Iter<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Iter").field(&self.inner.as_slice()).finish()
    }
}
impl<'a, T> Clone for Iter<'a, T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}
impl<'a, T> Iterator for Iter<'a, T> {
    type Item = &'a T;
    fn next(&mut self) -> Option<&'a T> {
        self.inner.next()
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<'a, T> DoubleEndedIterator for Iter<'a, T> {
    fn next_back(&mut self) -> Option<&'a T> {
        self.inner.next_back()
    }
}
impl<T> ExactSizeIterator for Iter<'_, T> {
    fn len(&self) -> usize {
        self.inner.len()
    }
}
impl<T> FusedIterator for Iter<'_, T> {}
#[derive(Clone)]
pub struct IntoIter<T> {
    inner: vec::IntoIter<T>,
}
impl<T: core::fmt::Debug> core::fmt::Debug for IntoIter<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("IntoIter").field(&self.inner.as_slice()).finish()
    }
}
impl<T> Default for IntoIter<T> {
    fn default() -> Self { Self { inner: Default::default() } }
}
impl<T> Iterator for IntoIter<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.inner.next()
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<T> DoubleEndedIterator for IntoIter<T> {
    fn next_back(&mut self) -> Option<T> {
        self.inner.next_back()
    }
}
impl<T> ExactSizeIterator for IntoIter<T> {
    fn len(&self) -> usize {
        self.inner.len()
    }
}
impl<T> FusedIterator for IntoIter<T> {}
impl<T> IntoIterator for BinaryHeap<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;
    fn into_iter(self) -> IntoIter<T> {
        IntoIter {
            inner: self.data.into_iter(),
        }
    }
}
impl<'a, T> IntoIterator for &'a BinaryHeap<T> {
    type Item = &'a T;
    type IntoIter = Iter<'a, T>;
    fn into_iter(self) -> Iter<'a, T> {
        self.iter()
    }
}

/// An iterator draining all values from a binary heap.
#[derive(Debug)]
pub struct Drain<'a, T: 'a> {
    iter: vec::Drain<'a, T>,
}

impl<T> Iterator for Drain<'_, T> {
    type Item = T;
    fn next(&mut self) -> Option<T> { self.iter.next() }
    fn size_hint(&self) -> (usize, Option<usize>) { self.iter.size_hint() }
}

impl<T> DoubleEndedIterator for Drain<'_, T> {
    fn next_back(&mut self) -> Option<T> { self.iter.next_back() }
}

impl<T> ExactSizeIterator for Drain<'_, T> {}
impl<T> FusedIterator for Drain<'_, T> {}
impl<T> From<BinaryHeap<T>> for Vec<T> {
    fn from(heap: BinaryHeap<T>) -> Self { heap.into_vec() }
}

impl<'a, T: 'a + Copy + Ord> Extend<&'a T> for BinaryHeap<T> {
    fn extend<I: IntoIterator<Item = &'a T>>(&mut self, iter: I) {
        for &value in iter { self.push(value); }
    }
}
