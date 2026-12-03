//! An owning doubly linked list with constant-time endpoint operations.
use crate::boxed::Box;
use core::cmp::Ordering;
use core::hash::{Hash, Hasher};
use core::iter::FusedIterator;
use core::marker::PhantomData;
use core::ptr;

struct Node<T> {
    element: T,
    next: *mut Node<T>,
    prev: *mut Node<T>,
}
pub struct LinkedList<T> {
    head: *mut Node<T>,
    tail: *mut Node<T>,
    len: usize,
    marker: PhantomData<Box<Node<T>>>,
}
// SAFETY: nodes are uniquely owned and shared access exposes only shared elements.
unsafe impl<T: Send> Send for LinkedList<T> {}
// SAFETY: linked storage does not mutate through shared references.
unsafe impl<T: Sync> Sync for LinkedList<T> {}
impl<T> LinkedList<T> {
    pub const fn new() -> Self {
        Self {
            head: ptr::null_mut(),
            tail: ptr::null_mut(),
            len: 0,
            marker: PhantomData,
        }
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn push_front(&mut self, element: T) {
        self.push_front_mut(element);
    }
    /// Prepends an element and returns a mutable reference to it.
    pub fn push_front_mut(&mut self, element: T) -> &mut T {
        let len = self.len.checked_add(1).expect("capacity overflow");
        let node = Box::into_raw(Box::new(Node {
            element,
            next: self.head,
            prev: ptr::null_mut(),
        }));
        // SAFETY: nonnull endpoint pointers refer to live, uniquely owned nodes.
        unsafe {
            if self.head.is_null() {
                self.tail = node;
            } else {
                (*self.head).prev = node;
            }
        }
        self.head = node;
        self.len = len;
        // SAFETY: this list owns the new node and is exclusively borrowed.
        unsafe { &mut (*node).element }
    }
    pub fn push_back(&mut self, element: T) {
        self.push_back_mut(element);
    }
    /// Appends an element and returns a mutable reference to it.
    pub fn push_back_mut(&mut self, element: T) -> &mut T {
        let len = self.len.checked_add(1).expect("capacity overflow");
        let node = Box::into_raw(Box::new(Node {
            element,
            next: ptr::null_mut(),
            prev: self.tail,
        }));
        // SAFETY: nonnull endpoint pointers refer to live, uniquely owned nodes.
        unsafe {
            if self.tail.is_null() {
                self.head = node;
            } else {
                (*self.tail).next = node;
            }
        }
        self.tail = node;
        self.len = len;
        // SAFETY: this list owns the new node and is exclusively borrowed.
        unsafe { &mut (*node).element }
    }
    pub fn pop_front(&mut self) -> Option<T> {
        if self.is_empty() {
            return None;
        }
        let node = self.head;
        // SAFETY: the nonempty list owns this node.
        Some(unsafe { self.remove_node(node) })
    }
    pub fn pop_back(&mut self) -> Option<T> {
        if self.is_empty() {
            return None;
        }
        let node = self.tail;
        // SAFETY: the nonempty list owns this node.
        Some(unsafe { self.remove_node(node) })
    }

    // node must be linked in this list and exclusively owned by this borrow.
    unsafe fn remove_node(&mut self, node: *mut Node<T>) -> T {
        // SAFETY: the caller identifies one live node. Its links refer to
        // live neighbors or to the null endpoint sentinels.
        unsafe {
            let prev = (*node).prev;
            let next = (*node).next;
            if prev.is_null() {
                self.head = next;
            } else {
                (*prev).next = next;
            }
            if next.is_null() {
                self.tail = prev;
            } else {
                (*next).prev = prev;
            }
            self.len -= 1;
            let boxed = Box::from_raw(node);
            boxed.element
        }
    }
    pub fn front(&self) -> Option<&T> {
        // SAFETY: a nonempty list owns a live head for this shared borrow.
        if self.is_empty() {
            None
        } else {
            unsafe { Some(&(*self.head).element) }
        }
    }
    pub fn back(&self) -> Option<&T> {
        // SAFETY: a nonempty list owns a live tail for this shared borrow.
        if self.is_empty() {
            None
        } else {
            unsafe { Some(&(*self.tail).element) }
        }
    }
    pub fn front_mut(&mut self) -> Option<&mut T> {
        // SAFETY: exclusive list access includes the nonempty head element.
        if self.is_empty() {
            None
        } else {
            unsafe { Some(&mut (*self.head).element) }
        }
    }
    pub fn back_mut(&mut self) -> Option<&mut T> {
        // SAFETY: exclusive list access includes the nonempty tail element.
        if self.is_empty() {
            None
        } else {
            unsafe { Some(&mut (*self.tail).element) }
        }
    }
    pub fn clear(&mut self) {
        while let Some(value) = self.pop_front() {
            drop(value);
        }
    }
    pub fn append(&mut self, other: &mut Self) {
        if other.is_empty() {
            return;
        }
        let len = self.len.checked_add(other.len).expect("capacity overflow");
        // SAFETY: the lists own disjoint node allocations and exclusive access
        // permits reconnecting endpoints. Other relinquishes all ownership.
        unsafe {
            if self.is_empty() {
                self.head = other.head;
            } else {
                (*self.tail).next = other.head;
                (*other.head).prev = self.tail;
            }
        }
        self.tail = other.tail;
        self.len = len;
        other.head = ptr::null_mut();
        other.tail = ptr::null_mut();
        other.len = 0;
    }
    /// Separates the elements starting at `at` into a new list.
    ///
    /// Panics if `at` exceeds the list's length.
    pub fn split_off(&mut self, at: usize) -> Self {
        assert!(at <= self.len, "split index out of bounds");
        if at == 0 {
            return core::mem::replace(self, Self::new());
        }
        let suffix_len = self.len - at;
        if suffix_len == 0 {
            return Self::new();
        }
        // SAFETY: at is interior, so walking from either endpoint reaches
        // a live node with a predecessor. The two resulting lists own
        // disjoint chains after those two links are cleared.
        unsafe {
            let mut head;
            if at <= suffix_len {
                head = self.head;
                for _ in 0..at {
                    head = (*head).next;
                }
            } else {
                head = self.tail;
                for _ in 1..suffix_len {
                    head = (*head).prev;
                }
            }
            let suffix = Self { head, tail: self.tail, len: suffix_len, marker: PhantomData };
            self.tail = (*head).prev;
            (*self.tail).next = ptr::null_mut();
            (*head).prev = ptr::null_mut();
            self.len = at;
            suffix
        }
    }
    pub fn iter(&self) -> Iter<'_, T> {
        Iter {
            head: self.head,
            tail: self.tail,
            len: self.len,
            marker: PhantomData,
        }
    }
    pub fn iter_mut(&mut self) -> IterMut<'_, T> {
        IterMut {
            head: self.head,
            tail: self.tail,
            len: self.len,
            marker: PhantomData,
        }
    }

    /// Checks whether the list contains an element equal to `value`.
    pub fn contains(&self, value: &T) -> bool where T: PartialEq {
        self.iter().any(|element| element == value)
    }

    /// Visits elements from the front, removing and yielding accepted elements.
    pub fn extract_if<'a, F>(&'a mut self, pred: F) -> ExtractIf<'a, T, F>
    where F: FnMut(&mut T) -> bool + 'a {
        let next = self.head;
        let remaining = self.len;
        ExtractIf { list: self, next, remaining, pred }
    }
}

/// A lazy iterator removing selected elements of a linked list.
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct ExtractIf<'a, T: 'a, F: 'a> {
    list: &'a mut LinkedList<T>,
    next: *mut Node<T>,
    remaining: usize,
    pred: F,
}

impl<T, F: FnMut(&mut T) -> bool> Iterator for ExtractIf<'_, T, F> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        while !self.next.is_null() {
            let node = self.next;
            // SAFETY: the list owns the current node. Advancing before
            // invoking pred leaves the cursor usable if pred unwinds.
            unsafe {
                self.next = (*node).next;
                self.remaining -= 1;
                if (self.pred)(&mut (*node).element) {
                    return Some(self.list.remove_node(node));
                }
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) { (0, Some(self.remaining)) }
}

impl<T: core::fmt::Debug, F> core::fmt::Debug for ExtractIf<'_, T, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // SAFETY: a nonnull cursor points to a node still owned by list.
        let peek = unsafe { self.next.as_ref().map(|node| &node.element) };
        f.debug_struct("ExtractIf").field("peek", &peek).finish_non_exhaustive()
    }
}
struct DropGuard<'a, T>(&'a mut LinkedList<T>);
impl<T> Drop for DropGuard<'_, T> {
    fn drop(&mut self) {
        self.0.clear();
    }
}
// SAFETY: payloads are accessed only for their own drop glue; PhantomData<Box<Node<T>>>
// retains all destructor obligations for T. Link maintenance touches no payload.
unsafe impl<#[may_dangle] T> Drop for LinkedList<T> {
    fn drop(&mut self) {
        let guard = DropGuard(self);
        while let Some(value) = guard.0.pop_front() {
            drop(value);
        }
    }
}
impl<T> Default for LinkedList<T> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T: Clone> Clone for LinkedList<T> {
    fn clone(&self) -> Self {
        self.iter().cloned().collect()
    }
}
impl<T: PartialEq> PartialEq for LinkedList<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.iter().eq(other.iter())
    }

    fn ne(&self, other: &Self) -> bool {
        self.len != other.len || self.iter().ne(other.iter())
    }
}
impl<T: Eq> Eq for LinkedList<T> {}
impl<T: PartialOrd> PartialOrd for LinkedList<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.iter().partial_cmp(other.iter())
    }
}
impl<T: Ord> Ord for LinkedList<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.iter().cmp(other.iter())
    }
}
impl<T: Hash> Hash for LinkedList<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_length_prefix(self.len);
        for item in self {
            item.hash(state);
        }
    }
}
impl<T: core::fmt::Debug> core::fmt::Debug for LinkedList<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}
impl<T> Extend<T> for LinkedList<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, values: I) {
        for value in values {
            self.push_back(value);
        }
    }
}
impl<T> FromIterator<T> for LinkedList<T> {
    fn from_iter<I: IntoIterator<Item = T>>(values: I) -> Self {
        let mut result = Self::new();
        result.extend(values);
        result
    }
}
impl<T, const N: usize> From<[T; N]> for LinkedList<T> {
    fn from(values: [T; N]) -> Self {
        values.into_iter().collect()
    }
}
#[derive(Clone)]
pub struct IntoIter<T> {
    list: LinkedList<T>,
}
impl<T: core::fmt::Debug> core::fmt::Debug for IntoIter<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("IntoIter").field(&self.list).finish()
    }
}
impl<T> Default for IntoIter<T> {
    fn default() -> Self { Self { list: LinkedList::new() } }
}
impl<T> Iterator for IntoIter<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.list.pop_front()
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.list.len, Some(self.list.len))
    }
}
impl<T> DoubleEndedIterator for IntoIter<T> {
    fn next_back(&mut self) -> Option<T> {
        self.list.pop_back()
    }
}
impl<T> ExactSizeIterator for IntoIter<T> {
    fn len(&self) -> usize {
        self.list.len
    }
}
impl<T> FusedIterator for IntoIter<T> {}
impl<T> IntoIterator for LinkedList<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;
    fn into_iter(self) -> IntoIter<T> {
        IntoIter { list: self }
    }
}
pub struct Iter<'a, T> {
    head: *mut Node<T>,
    tail: *mut Node<T>,
    len: usize,
    marker: PhantomData<&'a T>,
}
impl<T> Default for Iter<'_, T> {
    fn default() -> Self {
        Self { head: ptr::null_mut(), tail: ptr::null_mut(), len: 0, marker: PhantomData }
    }
}

impl<T: core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for Iter<'_, T> {}
impl<T: core::panic::RefUnwindSafe> core::panic::UnwindSafe for Iter<'_, T> {}

struct Remaining<'a, T>(Iter<'a, T>);

impl<T: core::fmt::Debug> core::fmt::Debug for Remaining<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.0.clone()).finish()
    }
}

impl<T: core::fmt::Debug> core::fmt::Debug for Iter<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Iter").field(&Remaining(self.clone())).field(&self.len).finish()
    }
}
impl<'a, T> Clone for Iter<'a, T> {
    fn clone(&self) -> Self {
        Self {
            head: self.head,
            tail: self.tail,
            len: self.len,
            marker: PhantomData,
        }
    }
}
impl<'a, T> Iterator for Iter<'a, T> {
    type Item = &'a T;
    fn next(&mut self) -> Option<&'a T> {
        if self.len == 0 {
            return None;
        }
        let node = self.head;
        // SAFETY: shared list ownership keeps nodes alive; len bounds both ends.
        unsafe {
            self.head = (*node).next;
            self.len -= 1;
            Some(&(*node).element)
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.len, Some(self.len))
    }
}
impl<'a, T> DoubleEndedIterator for Iter<'a, T> {
    fn next_back(&mut self) -> Option<&'a T> {
        if self.len == 0 {
            return None;
        }
        let node = self.tail;
        // SAFETY: shared list ownership keeps nodes alive; len bounds both ends.
        unsafe {
            self.tail = (*node).prev;
            self.len -= 1;
            Some(&(*node).element)
        }
    }
}
impl<T> ExactSizeIterator for Iter<'_, T> {
    fn len(&self) -> usize {
        self.len
    }
}
impl<T> FusedIterator for Iter<'_, T> {}
impl<'a, T> IntoIterator for &'a LinkedList<T> {
    type Item = &'a T;
    type IntoIter = Iter<'a, T>;
    fn into_iter(self) -> Iter<'a, T> {
        self.iter()
    }
}
pub struct IterMut<'a, T> {
    head: *mut Node<T>,
    tail: *mut Node<T>,
    len: usize,
    marker: PhantomData<&'a mut T>,
}
impl<T> Default for IterMut<'_, T> {
    fn default() -> Self {
        Self { head: ptr::null_mut(), tail: ptr::null_mut(), len: 0, marker: PhantomData }
    }
}

impl<T: core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for IterMut<'_, T> {}

impl<T: core::fmt::Debug> core::fmt::Debug for IterMut<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // Shared inspection visits only the remaining nodes while self is borrowed.
        let remaining = Iter { head: self.head, tail: self.tail, len: self.len, marker: PhantomData };
        f.debug_tuple("IterMut").field(&Remaining(remaining)).field(&self.len).finish()
    }
}
impl<'a, T> Iterator for IterMut<'a, T> {
    type Item = &'a mut T;
    fn next(&mut self) -> Option<&'a mut T> {
        if self.len == 0 {
            return None;
        }
        let node = self.head;
        // SAFETY: the exclusive list borrow prevents structural mutation. Each
        // call removes one node from the unyielded interval before borrowing it.
        unsafe {
            self.head = (*node).next;
            self.len -= 1;
            Some(&mut (*node).element)
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.len, Some(self.len))
    }
}
impl<'a, T> DoubleEndedIterator for IterMut<'a, T> {
    fn next_back(&mut self) -> Option<&'a mut T> {
        if self.len == 0 {
            return None;
        }
        let node = self.tail;
        // SAFETY: the shrinking interval never yields a node twice, including
        // when front and back calls are interleaved.
        unsafe {
            self.tail = (*node).prev;
            self.len -= 1;
            Some(&mut (*node).element)
        }
    }
}
impl<T> ExactSizeIterator for IterMut<'_, T> {
    fn len(&self) -> usize {
        self.len
    }
}
impl<T> FusedIterator for IterMut<'_, T> {}
impl<'a, T> IntoIterator for &'a mut LinkedList<T> {
    type Item = &'a mut T;
    type IntoIter = IterMut<'a, T>;
    fn into_iter(self) -> IterMut<'a, T> {
        self.iter_mut()
    }
}

// SAFETY: shared iterators retain a shared list borrow and expose only &T.
unsafe impl<T: Sync> Send for Iter<'_, T> {}
// SAFETY: advancing requires exclusive iterator access; shared access reads only.
unsafe impl<T: Sync> Sync for Iter<'_, T> {}
// SAFETY: mutable iteration owns exclusive access to the unyielded elements.
unsafe impl<T: Send> Send for IterMut<'_, T> {}
// SAFETY: shared iterator access cannot advance or mutate its elements.
unsafe impl<T: Sync> Sync for IterMut<'_, T> {}

impl<'a, T: 'a + Copy> Extend<&'a T> for LinkedList<T> {
    fn extend<I: IntoIterator<Item = &'a T>>(&mut self, iter: I) {
        for &value in iter { self.push_back(value); }
    }
}
