//! An ordered map with logarithmic lookup and amortized logarithmic insertion.
//!
//! The public subset follows `BTreeMap`, but storage is an AVL tree in a flat
//! vector, not the standard library's private B-tree layout. Links are indices;
//! rotations never move keys or values between slots. Iterators follow the
//! links from slot to slot. Maps built from iterators have their slots in order. Removed slots are reused through an index free list.
//! Allocator-parameter APIs remain outside this subset.
use crate::vec::Vec;
use core::borrow::Borrow;
use core::cmp::Ordering;
use core::hash::{Hash, Hasher};

const NONE: usize = usize::MAX;

struct Node<K, V> {
    entry: Option<(K, V)>,
    parent: usize,
    left: usize,
    right: usize,
    height: usize,
}

pub struct BTreeMap<K, V> {
    nodes: Vec<Node<K, V>>,
    root: usize,
    free: usize,
    len: usize,
}

impl<K: Clone, V: Clone> Clone for Node<K, V> {
    fn clone(&self) -> Self {
        Self {
            entry: self.entry.clone(),
            parent: self.parent,
            left: self.left,
            right: self.right,
            height: self.height,
        }
    }
}

impl<K: Clone, V: Clone> Clone for BTreeMap<K, V> {
    fn clone(&self) -> Self {
        Self {
            nodes: self.nodes.clone(),
            root: self.root,
            free: self.free,
            len: self.len,
        }
    }
}

impl<K, V> Default for BTreeMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> BTreeMap<K, V> {
    pub const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            root: NONE,
            free: NONE,
            len: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// Removes every entry before dropping its former storage.
    pub fn clear(&mut self) { drop(core::mem::replace(self, Self::new())); }

    pub fn into_keys(self) -> IntoKeys<K, V> { IntoKeys { inner: self.into_iter() } }

    pub fn into_values(self) -> IntoValues<K, V> { IntoValues { inner: self.into_iter() } }

    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter { walk: Walk::new(&self.nodes, self.span()), remaining: self.len }
    }

    /// All slots.
    fn span(&self) -> Span {
        Span { front: self.end_index(self.root, true), back: self.end_index(self.root, false) }
    }

    fn find<Q: ?Sized>(&self, key: &Q) -> usize
    where
        K: Borrow<Q> + Ord,
        Q: Ord,
    {
        self.find_slot(key).unwrap_or(NONE)
    }

    fn find_slot<Q: ?Sized>(&self, key: &Q) -> Result<usize, (usize, bool)>
    where K: Borrow<Q> + Ord, Q: Ord {
        let mut index = self.root;
        let mut parent = NONE;
        let mut left = false;
        while index != NONE {
            let node = &self.nodes[index];
            left = match key.cmp(node.entry.as_ref().unwrap().0.borrow()) {
                Ordering::Less => true,
                Ordering::Greater => false,
                Ordering::Equal => return Ok(index),
            };
            parent = index;
            index = if left { node.left } else { node.right };
        }
        Err((parent, left))
    }

    pub fn get<Q: ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q> + Ord,
        Q: Ord,
    {
        let index = self.find(key);
        if index == NONE {
            None
        } else {
            Some(&self.nodes[index].entry.as_ref().unwrap().1)
        }
    }

    pub fn get_key_value<Q: ?Sized>(&self, key: &Q) -> Option<(&K, &V)>
    where K: Borrow<Q> + Ord, Q: Ord {
        let index = self.find(key);
        if index == NONE { None }
        else { self.nodes[index].entry.as_ref().map(|(key, value)| (key, value)) }
    }

    pub fn get_mut<Q: ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q> + Ord,
        Q: Ord,
    {
        let index = self.find(key);
        if index == NONE {
            None
        } else {
            Some(&mut self.nodes[index].entry.as_mut().unwrap().1)
        }
    }

    pub fn contains_key<Q: ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q> + Ord,
        Q: Ord,
    {
        self.find(key) != NONE
    }

    fn height(&self, index: usize) -> usize {
        if index == NONE {
            0
        } else {
            self.nodes[index].height
        }
    }

    fn update_height(&mut self, index: usize) {
        let left = self.height(self.nodes[index].left);
        let right = self.height(self.nodes[index].right);
        self.nodes[index].height = 1 + if left > right { left } else { right };
    }

    fn set_link(&mut self, parent: usize, left: bool, child: usize) {
        if parent == NONE {
            self.root = child;
        } else if left {
            self.nodes[parent].left = child;
        } else {
            self.nodes[parent].right = child;
        }
        if child != NONE {
            self.nodes[child].parent = parent;
        }
    }

    fn rotate_left(&mut self, index: usize) -> usize {
        let pivot = self.nodes[index].right;
        let parent = self.nodes[index].parent;
        self.set_link(index, false, self.nodes[pivot].left);
        self.set_link(pivot, true, index);
        self.nodes[pivot].parent = parent;
        self.update_height(index);
        self.update_height(pivot);
        pivot
    }

    fn rotate_right(&mut self, index: usize) -> usize {
        let pivot = self.nodes[index].left;
        let parent = self.nodes[index].parent;
        self.set_link(index, true, self.nodes[pivot].right);
        self.set_link(pivot, false, index);
        self.nodes[pivot].parent = parent;
        self.update_height(index);
        self.update_height(pivot);
        pivot
    }

    fn balance(&mut self, index: usize) -> usize {
        self.update_height(index);
        let left = self.nodes[index].left;
        let right = self.nodes[index].right;
        if self.height(left) > self.height(right) + 1 {
            if self.height(self.nodes[left].right) > self.height(self.nodes[left].left) {
                let child = self.rotate_left(left);
                self.set_link(index, true, child);
            }
            return self.rotate_right(index);
        }
        if self.height(right) > self.height(left) + 1 {
            if self.height(self.nodes[right].left) > self.height(self.nodes[right].right) {
                let child = self.rotate_right(right);
                self.set_link(index, false, child);
            }
            return self.rotate_left(index);
        }
        index
    }

    fn balance_to_root(&mut self, mut index: usize) {
        while index != NONE {
            let parent = self.nodes[index].parent;
            let left = parent != NONE && self.nodes[parent].left == index;
            let height = self.nodes[index].height;
            let root = self.balance(index);
            self.set_link(parent, left, root);
            if self.nodes[root].height == height {
                // Nothing above can tell the difference.
                break;
            }
            index = parent;
        }
    }

    fn end_index(&self, mut index: usize, first: bool) -> usize {
        while index != NONE {
            let node = &self.nodes[index];
            let child = if first { node.left } else { node.right };
            if child == NONE {
                break;
            }
            index = child;
        }
        index
    }

    fn successor(&self, index: usize) -> usize {
        // SAFETY: the links of the map's slots name slots of the map.
        unsafe { neighbour(self.nodes.as_ptr(), index, true) }
    }

    /// A map of entries in ascending order. Of equal keys, the last stays.
    fn from_sorted(entries: Vec<(K, V)>) -> Self where K: PartialEq {
        let mut map = Self::new();
        map.nodes.reserve(entries.len());
        let mut entries = entries.into_iter().peekable();
        while let Some(entry) = entries.next() {
            if entries.peek().is_some_and(|next| entry.0 == next.0) { continue; }
            map.nodes.push(Node { entry: Some(entry), parent: NONE, left: NONE, right: NONE, height: 1 });
        }
        map.len = map.nodes.len();
        map.root = map.link_sorted(0, map.len, NONE);
        map
    }

    /// Links the slots, in ascending order, to a balanced tree.
    fn link_sorted(&mut self, start: usize, end: usize, parent: usize) -> usize {
        if start == end { return NONE; }
        let root = start + (end - start) / 2;
        self.nodes[root].parent = parent;
        self.nodes[root].left = self.link_sorted(start, root, root);
        self.nodes[root].right = self.link_sorted(root + 1, end, root);
        self.update_height(root);
        root
    }
}

/// The slot after `index` in key order, or the one before.
///
/// # Safety
/// `index` and the links of occupied slots must name slots in `nodes`. Their
/// entries are not accessed, and may be borrowed.
unsafe fn neighbour<K, V>(nodes: *const Node<K, V>, mut index: usize, after: bool) -> usize {
    // SAFETY: as the caller guarantees.
    unsafe {
        let link = |index: usize, right: bool| {
            let node = nodes.add(index);
            if right { (*node).right } else { (*node).left }
        };
        let mut next = link(index, after);
        if next != NONE {
            loop {
                let inner = link(next, !after);
                if inner == NONE { return next; }
                next = inner;
            }
        }
        loop {
            next = (*nodes.add(index)).parent;
            if next == NONE || link(next, after) != index { return next; }
            index = next;
        }
    }
}

/// The slots from `front` to `back` in key order, or none if either is `NONE`.
#[derive(Clone, Copy)]
struct Span {
    front: usize,
    back: usize,
}

impl Span {
    const EMPTY: Span = Span { front: NONE, back: NONE };

    /// Takes the first slot, or the last.
    ///
    /// # Safety
    /// As for `neighbour`.
    unsafe fn take<K, V>(&mut self, nodes: *const Node<K, V>, first: bool) -> Option<usize> {
        if self.front == NONE || self.back == NONE { return None; }
        let index = if first { self.front } else { self.back };
        if self.front == self.back {
            *self = Span::EMPTY;
        } else {
            // SAFETY: as the caller guarantees.
            let next = unsafe { neighbour(nodes, index, first) };
            if first { self.front = next; } else { self.back = next; }
        }
        Some(index)
    }
}

/// Borrows the entries of a span, and of no other slot.
struct Walk<'a, K, V> {
    nodes: *const Node<K, V>,
    span: Span,
    marker: core::marker::PhantomData<&'a (K, V)>,
}

// SAFETY: this is a shared borrow of the entries.
unsafe impl<K: Sync, V: Sync> Send for Walk<'_, K, V> {}
// SAFETY: this is a shared borrow of the entries.
unsafe impl<K: Sync, V: Sync> Sync for Walk<'_, K, V> {}

impl<K, V> Clone for Walk<'_, K, V> {
    fn clone(&self) -> Self { Self { nodes: self.nodes, span: self.span, marker: self.marker } }
}

impl<K, V> Default for Walk<'_, K, V> {
    fn default() -> Self { Walk::new(&[], Span::EMPTY) }
}

impl<'a, K, V> Walk<'a, K, V> {
    fn new(nodes: &'a [Node<K, V>], span: Span) -> Self {
        Walk { nodes: nodes.as_ptr(), span, marker: core::marker::PhantomData }
    }

    fn take(&mut self, first: bool) -> Option<(&'a K, &'a V)> {
        // SAFETY: the span is of the map's slots, which are borrowed. Nothing
        // changes their links.
        unsafe {
            let index = self.span.take(self.nodes, first)?;
            (*self.nodes.add(index)).entry.as_ref().map(|(key, value)| (key, value))
        }
    }
}

/// Borrows the entries of a span exclusively. Each is given once.
struct WalkMut<'a, K, V> {
    nodes: *mut Node<K, V>,
    span: Span,
    marker: core::marker::PhantomData<&'a mut (K, V)>,
}

// SAFETY: this is an exclusive borrow of the entries not given yet.
unsafe impl<K: Send, V: Send> Send for WalkMut<'_, K, V> {}
// SAFETY: sharing it only shares the entries not given yet.
unsafe impl<K: Sync, V: Sync> Sync for WalkMut<'_, K, V> {}

impl<K, V> Default for WalkMut<'_, K, V> {
    fn default() -> Self { WalkMut::new(&mut [], Span::EMPTY) }
}

impl<'a, K, V> WalkMut<'a, K, V> {
    fn new(nodes: &'a mut [Node<K, V>], span: Span) -> Self {
        WalkMut { nodes: nodes.as_mut_ptr(), span, marker: core::marker::PhantomData }
    }

    fn take(&mut self, first: bool) -> Option<(&'a K, &'a mut V)> {
        // SAFETY: the span is of the map's slots, which are borrowed. This
        // slot leaves it, so its entry is not given again.
        unsafe {
            let index = self.span.take(self.nodes, first)?;
            (*self.nodes.add(index)).entry.as_mut().map(|(key, value)| (&*key, value))
        }
    }

    /// The entries not given yet.
    fn rest(&self) -> Range<'_, K, V> {
        Range { walk: Walk { nodes: self.nodes, span: self.span, marker: core::marker::PhantomData } }
    }
}

impl<K: Ord, V> BTreeMap<K, V> {
    /// Moves the source entries, replacing equal values but retaining our keys.
    pub fn append(&mut self, other: &mut Self) {
        for (key, value) in core::mem::take(other) { self.insert(key, value); }
    }

    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        match self.find_slot(&key) {
            Ok(index) => {
                // Keep the original key, including its identity and owned resources.
                let entry = self.nodes[index].entry.as_mut().unwrap();
                Some(core::mem::replace(&mut entry.1, value))
            }
            Err((parent, left)) => {
                self.insert_at(parent, left, key, value);
                None
            }
        }
    }

    fn insert_at(&mut self, parent: usize, left: bool, key: K, value: V) -> usize {
        let node = Node { entry: Some((key, value)), parent, left: NONE, right: NONE, height: 1 };
        let index = if self.free == NONE {
            let index = self.nodes.len();
            self.nodes.push(node);
            index
        } else {
            let index = self.free;
            self.free = self.nodes[index].right;
            self.nodes[index] = node;
            index
        };
        self.len += 1;
        self.set_link(parent, left, index);
        self.balance_to_root(parent);
        index
    }
}

pub struct Iter<'a, K, V> {
    walk: Walk<'a, K, V>,
    remaining: usize,
}

impl<K, V> Default for Iter<'_, K, V> {
    fn default() -> Self {
        Self { walk: Walk::default(), remaining: 0 }
    }
}

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);
    fn next(&mut self) -> Option<Self::Item> {
        let entry = self.walk.take(true)?;
        self.remaining -= 1;
        Some(entry)
    }
    fn size_hint(&self) -> (usize, Option<usize>) { (self.remaining, Some(self.remaining)) }
}

impl<'a, K, V> core::iter::DoubleEndedIterator for Iter<'a, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        let entry = self.walk.take(false)?;
        self.remaining -= 1;
        Some(entry)
    }
}

/// Unvisited entries remain owned by the vector and are dropped with it.
pub struct IntoIter<K, V> {
    map: BTreeMap<K, V>,
    span: Span,
}

impl<K, V> IntoIter<K, V> {
    fn take(&mut self, first: bool) -> Option<(K, V)> {
        // SAFETY: the span is of the map's slots, whose links stay.
        let index = unsafe { self.span.take(self.map.nodes.as_ptr(), first)? };
        self.map.len -= 1;
        self.map.nodes[index].entry.take()
    }
}

impl<K, V> IntoIterator for BTreeMap<K, V> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V>;
    fn into_iter(self) -> Self::IntoIter {
        let span = self.span();
        IntoIter { map: self, span }
    }
}

impl<K, V> Iterator for IntoIter<K, V> {
    type Item = (K, V);
    fn next(&mut self) -> Option<Self::Item> { self.take(true) }
    fn size_hint(&self) -> (usize, Option<usize>) { (self.map.len, Some(self.map.len)) }
}
impl<K, V> core::iter::DoubleEndedIterator for IntoIter<K, V> {
    fn next_back(&mut self) -> Option<(K, V)> { self.take(false) }
}
impl<K, V> core::iter::ExactSizeIterator for IntoIter<K, V> {}
impl<K, V> core::iter::FusedIterator for IntoIter<K, V> {}

pub struct IntoKeys<K, V> { inner: IntoIter<K, V> }
impl<K, V> Iterator for IntoKeys<K, V> {
    type Item = K;
    fn next(&mut self) -> Option<K> { self.inner.next().map(|(key, _)| key) }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}
impl<K, V> core::iter::DoubleEndedIterator for IntoKeys<K, V> {
    fn next_back(&mut self) -> Option<K> { self.inner.next_back().map(|(key, _)| key) }
}
impl<K, V> core::iter::ExactSizeIterator for IntoKeys<K, V> {}
impl<K, V> core::iter::FusedIterator for IntoKeys<K, V> {}

pub struct IntoValues<K, V> { inner: IntoIter<K, V> }
impl<K, V> Iterator for IntoValues<K, V> {
    type Item = V;
    fn next(&mut self) -> Option<V> { self.inner.next().map(|(_, value)| value) }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}
impl<K, V> core::iter::DoubleEndedIterator for IntoValues<K, V> {
    fn next_back(&mut self) -> Option<V> { self.inner.next_back().map(|(_, value)| value) }
}
impl<K, V> core::iter::ExactSizeIterator for IntoValues<K, V> {}
impl<K, V> core::iter::FusedIterator for IntoValues<K, V> {}

impl<K, V> BTreeMap<K, V> {
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        let span = self.span();
        IterMut { remaining: self.len, walk: WalkMut::new(&mut self.nodes, span) }
    }
    pub fn values_mut(&mut self) -> ValuesMut<'_, K, V> {
        ValuesMut { inner: self.iter_mut() }
    }
}

pub struct IterMut<'a, K, V> {
    walk: WalkMut<'a, K, V>,
    remaining: usize,
}
impl<K, V> Default for IterMut<'_, K, V> {
    fn default() -> Self { Self { walk: WalkMut::default(), remaining: 0 } }
}
impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);
    fn next(&mut self) -> Option<Self::Item> {
        let entry = self.walk.take(true)?;
        self.remaining -= 1;
        Some(entry)
    }
    fn size_hint(&self) -> (usize, Option<usize>) { (self.remaining, Some(self.remaining)) }
}
impl<'a, K, V> core::iter::DoubleEndedIterator for IterMut<'a, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        let entry = self.walk.take(false)?;
        self.remaining -= 1;
        Some(entry)
    }
}
impl<K, V> core::iter::ExactSizeIterator for IterMut<'_, K, V> {}
impl<K, V> core::iter::FusedIterator for IterMut<'_, K, V> {}

pub struct ValuesMut<'a, K, V> { inner: IterMut<'a, K, V> }
impl<K, V> Default for ValuesMut<'_, K, V> {
    fn default() -> Self { Self { inner: Default::default() } }
}
impl<'a, K, V> Iterator for ValuesMut<'a, K, V> {
    type Item = &'a mut V;
    fn next(&mut self) -> Option<Self::Item> { self.inner.next().map(|(_, value)| value) }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}
impl<'a, K, V> core::iter::DoubleEndedIterator for ValuesMut<'a, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> { self.inner.next_back().map(|(_, value)| value) }
}
impl<K, V> core::iter::ExactSizeIterator for ValuesMut<'_, K, V> {}
impl<K, V> core::iter::FusedIterator for ValuesMut<'_, K, V> {}

impl<K, V, Q: ?Sized> core::ops::Index<&Q> for BTreeMap<K, V>
where K: Borrow<Q> + Ord, Q: Ord {
    type Output = V;
    fn index(&self, key: &Q) -> &V { self.get(key).expect("no entry found for key") }
}

impl<K, V> BTreeMap<K, V> {
    pub fn keys(&self) -> Keys<'_, K, V> { Keys { inner: self.iter() } }
    pub fn values(&self) -> Values<'_, K, V> { Values { inner: self.iter() } }

    pub fn first_key_value(&self) -> Option<(&K, &V)> where K: Ord {
        self.end_key_value(true)
    }

    pub fn last_key_value(&self) -> Option<(&K, &V)> where K: Ord {
        self.end_key_value(false)
    }

    fn end_key_value(&self, first: bool) -> Option<(&K, &V)> {
        let index = self.end_index(self.root, first);
        if index == NONE { return None; }
        self.nodes[index].entry.as_ref().map(|(key, value)| (key, value))
    }

    pub fn pop_first(&mut self) -> Option<(K, V)> where K: Ord {
        self.first_entry().map(OccupiedEntry::remove_entry)
    }

    pub fn pop_last(&mut self) -> Option<(K, V)> where K: Ord {
        self.last_entry().map(OccupiedEntry::remove_entry)
    }

    /// Moves the entries with keys at or above `key` to a new map.
    pub fn split_off<Q: ?Sized>(&mut self, key: &Q) -> Self
    where K: Borrow<Q> + Ord, Q: Ord {
        use core::ops::Bound::{Excluded, Included, Unbounded};

        // Retain the existing storage for the larger half. In particular,
        // taking a few expired timers need not move all the future timers.
        let move_lower = {
            let mut lower = self.range((Unbounded, Excluded(key)));
            let mut upper = self.range((Included(key), Unbounded));
            loop {
                if lower.next().is_none() { break true; }
                if upper.next().is_none() { break false; }
            }
        };
        let mut moved = Self::new();
        if move_lower {
            while self.first_key_value().is_some_and(|(first, _)| first.borrow() < key) {
                let (k, v) = self.pop_first().unwrap();
                moved.insert(k, v);
            }
            core::mem::replace(self, moved)
        } else {
            while self.last_key_value().is_some_and(|(last, _)| last.borrow() >= key) {
                let (k, v) = self.pop_last().unwrap();
                moved.insert(k, v);
            }
            moved
        }
    }

    /// Visits entries in ascending key order, retaining those accepted by `f`.
    pub fn retain<F: FnMut(&K, &mut V) -> bool>(&mut self, mut f: F) where K: Ord {
        self.extract_if(.., |key, value| !f(key, value)).for_each(drop);
    }

    /// Lazily removes and yields entries within `range` accepted by `pred`.
    pub fn extract_if<F, R>(&mut self, range: R, pred: F) -> ExtractIf<'_, K, V, R, F>
    where K: Ord, R: core::ops::RangeBounds<K>, F: FnMut(&K, &mut V) -> bool {
        ExtractIf { pred, inner: self.extract_if_inner(range) }
    }

    pub(super) fn extract_if_inner<R>(&mut self, range: R) -> ExtractIfInner<'_, K, V, R>
    where K: Ord, R: core::ops::RangeBounds<K> {
        use core::ops::Bound::{Excluded, Included, Unbounded};

        let mut next = NONE;
        if self.root != NONE {
            let start = range.start_bound();
            let mut index = self.root;
            while index != NONE {
                let node = &self.nodes[index];
                let key = &node.entry.as_ref().unwrap().0;
                let accept = match start {
                    Included(start) => key.cmp(start) != Ordering::Less,
                    Excluded(start) => key.cmp(start) == Ordering::Greater,
                    Unbounded => true,
                };
                if accept {
                    next = index;
                    index = node.left;
                } else {
                    index = node.right;
                }
            }
        }
        ExtractIfInner { map: self, range, next }
    }

    /// Iterates over keys in the given bounds without copying entries.
    ///
    /// # Panics
    /// Panics for reversed bounds or two equal excluded bounds.
    pub fn range<Q: ?Sized, R>(&self, range: R) -> Range<'_, K, V>
    where K: Borrow<Q> + Ord, Q: Ord, R: core::ops::RangeBounds<Q> {
        Range { walk: Walk::new(&self.nodes, self.range_span(range)) }
    }

    fn range_span<Q: ?Sized, R>(&self, range: R) -> Span
    where K: Borrow<Q> + Ord, Q: Ord, R: core::ops::RangeBounds<Q> {
        use core::ops::Bound::{Included, Excluded, Unbounded};
        // As in Rust's map, an empty tree has no interval to validate.
        if self.root == NONE {
            return Span::EMPTY;
        }
        let start = range.start_bound();
        let end = range.end_bound();
        match (&start, &end) {
            (Included(a) | Excluded(a), Included(b) | Excluded(b)) => {
                match a.cmp(b) {
                    Ordering::Greater => panic!("range start is greater than range end in BTreeMap"),
                    Ordering::Equal if matches!((&start, &end), (Excluded(_), Excluded(_))) =>
                        panic!("range start and end are equal and excluded in BTreeMap"),
                    _ => {},
                }
            }
            _ => {},
        }
        // The first slot within the start, and the last within the end.
        let mut span = Span::EMPTY;
        let mut at = self.root;
        while at != NONE {
            let key: &Q = self.nodes[at].entry.as_ref().unwrap().0.borrow();
            let accept = match start { Included(bound) => key >= bound, Excluded(bound) => key > bound, Unbounded => true };
            if accept { span.front = at; at = self.nodes[at].left; }
            else { at = self.nodes[at].right; }
        }
        at = self.root;
        while at != NONE {
            let key: &Q = self.nodes[at].entry.as_ref().unwrap().0.borrow();
            let accept = match end { Included(bound) => key <= bound, Excluded(bound) => key < bound, Unbounded => true };
            if accept { span.back = at; at = self.nodes[at].right; }
            else { at = self.nodes[at].left; }
        }
        // Without a key between the bounds, they are the wrong way round.
        if span.back != NONE && self.successor(span.back) == span.front {
            span = Span::EMPTY;
        }
        span
    }

    /// Iterates over the keys and mutable values in the given bounds.
    ///
    /// # Panics
    /// Panics for reversed bounds or two equal excluded bounds.
    pub fn range_mut<Q: ?Sized, R>(&mut self, range: R) -> RangeMut<'_, K, V>
    where K: Borrow<Q> + Ord, Q: Ord, R: core::ops::RangeBounds<Q> {
        let span = self.range_span(range);
        RangeMut { walk: WalkMut::new(&mut self.nodes, span) }
    }

    pub fn remove<Q: ?Sized>(&mut self, key: &Q) -> Option<V>
    where K: Borrow<Q> + Ord, Q: Ord {
        self.remove_entry(key).map(|(_, value)| value)
    }

    pub fn remove_entry<Q: ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
    where K: Borrow<Q> + Ord, Q: Ord {
        let index = self.find_slot(key).ok()?;
        Some(self.remove_index(index))
    }

    // Relink the successor in place so an extracting iterator can keep its
    // slot across the mutation. Rebalancing needs no key comparisons.
    fn remove_index(&mut self, index: usize) -> (K, V) {
        let node = &mut self.nodes[index];
        let (parent, left, right) = (node.parent, node.left, node.right);
        let entry = node.entry.take().unwrap();
        let is_left = parent != NONE && self.nodes[parent].left == index;
        let replacement = if left == NONE {
            right
        } else if right == NONE {
            left
        } else {
            let (right, next) = self.detach_min(right);
            self.set_link(next, true, left);
            self.set_link(next, false, right);
            self.nodes[next].parent = parent;
            self.balance(next)
        };
        self.set_link(parent, is_left, replacement);
        self.release(index);
        self.balance_to_root(parent);
        entry
    }

    // Detaching a successor never compares or drops keys. Once removal changes
    // ownership, unwinding user comparisons can no longer interrupt rebalancing.
    fn detach_min(&mut self, index: usize) -> (usize, usize) {
        let left = self.nodes[index].left;
        if left == NONE { return (self.nodes[index].right, index); }
        let (child, minimum) = self.detach_min(left);
        self.set_link(index, true, child);
        (self.balance(index), minimum)
    }

    fn release(&mut self, index: usize) {
        self.nodes[index].right = self.free;
        self.free = index;
        self.len -= 1;
    }
}

impl<K, V> Clone for Iter<'_, K, V> {
    fn clone(&self) -> Self {
        Self { walk: self.walk.clone(), remaining: self.remaining }
    }
}
impl<K, V> core::iter::ExactSizeIterator for Iter<'_, K, V> {}
impl<K, V> core::iter::FusedIterator for Iter<'_, K, V> {}

pub struct Keys<'a, K, V> { inner: Iter<'a, K, V> }
impl<K, V> Default for Keys<'_, K, V> {
    fn default() -> Self { Self { inner: Default::default() } }
}
impl<'a, K, V> Iterator for Keys<'a, K, V> {
    type Item = &'a K;
    fn next(&mut self) -> Option<Self::Item> { self.inner.next().map(|(key, _)| key) }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}
impl<'a, K, V> core::iter::DoubleEndedIterator for Keys<'a, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> { self.inner.next_back().map(|(key, _)| key) }
}
impl<K, V> Clone for Keys<'_, K, V> {
    fn clone(&self) -> Self { Self { inner: self.inner.clone() } }
}
impl<K, V> core::iter::ExactSizeIterator for Keys<'_, K, V> {}
impl<K, V> core::iter::FusedIterator for Keys<'_, K, V> {}

pub struct Values<'a, K, V> { inner: Iter<'a, K, V> }
impl<K, V> Default for Values<'_, K, V> {
    fn default() -> Self { Self { inner: Default::default() } }
}
impl<'a, K, V> Iterator for Values<'a, K, V> {
    type Item = &'a V;
    fn next(&mut self) -> Option<Self::Item> { self.inner.next().map(|(_, value)| value) }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}
impl<'a, K, V> core::iter::DoubleEndedIterator for Values<'a, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> { self.inner.next_back().map(|(_, value)| value) }
}
impl<K, V> Clone for Values<'_, K, V> {
    fn clone(&self) -> Self { Self { inner: self.inner.clone() } }
}
impl<K, V> core::iter::ExactSizeIterator for Values<'_, K, V> {}
impl<K, V> core::iter::FusedIterator for Values<'_, K, V> {}

impl<'a, K, V> IntoIterator for &'a BTreeMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter { self.iter() }
}
impl<'a, K, V> IntoIterator for &'a mut BTreeMap<K, V> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = IterMut<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter { self.iter_mut() }
}
impl<K: Ord, V, const N: usize> From<[(K, V); N]> for BTreeMap<K, V> {
    fn from(entries: [(K, V); N]) -> Self { entries.into_iter().collect() }
}
impl<K: Hash, V: Hash> Hash for BTreeMap<K, V> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Stable Hasher protocol for the collection length prefix.
        state.write_usize(self.len());
        for entry in self { entry.hash(state); }
    }
}
impl<K: Ord, V> core::iter::Extend<(K, V)> for BTreeMap<K, V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, entries: I) {
        for (key, value) in entries { self.insert(key, value); }
    }
}
impl<K: Ord, V> core::iter::FromIterator<(K, V)> for BTreeMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(entries: I) -> Self {
        let mut entries: Vec<(K, V)> = entries.into_iter().collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Self::from_sorted(entries)
    }
}
impl<K: PartialEq, V: PartialEq> PartialEq for BTreeMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().zip(other.iter()).all(|((a, x), (b, y))| a == b && x == y)
    }
}
impl<K: Eq, V: Eq> Eq for BTreeMap<K, V> {}
impl<K: PartialOrd, V: PartialOrd> PartialOrd for BTreeMap<K, V> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.iter().partial_cmp(other.iter())
    }
}
impl<K: Ord, V: Ord> Ord for BTreeMap<K, V> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.iter().cmp(other.iter())
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for BTreeMap<K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// A vacant or occupied slot held under the map's exclusive borrow.
pub enum Entry<'a, K, V> {
    Vacant(VacantEntry<'a, K, V>),
    Occupied(OccupiedEntry<'a, K, V>),
}
pub struct VacantEntry<'a, K, V> {
    map: &'a mut BTreeMap<K, V>,
    key: K,
    parent: usize,
    left: bool,
}
pub struct OccupiedEntry<'a, K, V> { map: &'a mut BTreeMap<K, V>, index: usize }

impl<K: Ord, V> BTreeMap<K, V> {
    pub(super) fn replace_key(&mut self, key: K, value: V) -> Option<K> {
        match self.find_slot(&key) {
            Ok(index) => {
                let entry = self.nodes[index].entry.as_mut().unwrap();
                Some(core::mem::replace(&mut entry.0, key))
            }
            Err((parent, left)) => {
                self.insert_at(parent, left, key, value);
                None
            }
        }
    }

    pub fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        match self.find_slot(&key) {
            Ok(index) => Entry::Occupied(OccupiedEntry { map: self, index }),
            Err((parent, left)) => {
                Entry::Vacant(VacantEntry { map: self, key, parent, left })
            }
        }
    }

    /// Borrows the smallest entry for inspection, update, or removal.
    pub fn first_entry(&mut self) -> Option<OccupiedEntry<'_, K, V>> {
        self.end_entry(true)
    }

    /// Borrows the largest entry for inspection, update, or removal.
    pub fn last_entry(&mut self) -> Option<OccupiedEntry<'_, K, V>> {
        self.end_entry(false)
    }

    fn end_entry(&mut self, first: bool) -> Option<OccupiedEntry<'_, K, V>> {
        let index = self.end_index(self.root, first);
        if index == NONE {
            None
        } else {
            Some(OccupiedEntry { map: self, index })
        }
    }
}
impl<'a, K: Ord, V> Entry<'a, K, V> {
    pub fn key(&self) -> &K {
        match self { Entry::Vacant(entry) => entry.key(), Entry::Occupied(entry) => entry.key() }
    }
    pub fn or_insert(self, default: V) -> &'a mut V {
        match self { Entry::Vacant(entry) => entry.insert(default), Entry::Occupied(entry) => entry.into_mut() }
    }
    /// Sets the entry to `value` and returns its occupied handle.
    pub fn insert_entry(self, value: V) -> OccupiedEntry<'a, K, V> {
        match self {
            Entry::Vacant(entry) => entry.insert_entry(value),
            Entry::Occupied(mut entry) => {
                entry.insert(value);
                entry
            }
        }
    }
    pub fn or_insert_with<F: FnOnce() -> V>(self, default: F) -> &'a mut V {
        match self { Entry::Vacant(entry) => entry.insert(default()), Entry::Occupied(entry) => entry.into_mut() }
    }
    pub fn or_insert_with_key<F: FnOnce(&K) -> V>(self, default: F) -> &'a mut V {
        match self {
            Entry::Vacant(entry) => { let value = default(entry.key()); entry.insert(value) }
            Entry::Occupied(entry) => entry.into_mut(),
        }
    }
    pub fn or_default(self) -> &'a mut V where V: Default { self.or_insert_with(V::default) }
    pub fn and_modify<F: FnOnce(&mut V)>(self, f: F) -> Self {
        match self {
            Entry::Vacant(entry) => Entry::Vacant(entry),
            Entry::Occupied(mut entry) => { f(entry.get_mut()); Entry::Occupied(entry) },
        }
    }
}
impl<'a, K: Ord, V> VacantEntry<'a, K, V> {
    pub fn key(&self) -> &K { &self.key }
    pub fn into_key(self) -> K { self.key }
    pub fn insert(self, value: V) -> &'a mut V {
        self.insert_entry(value).into_mut()
    }
    /// Fills this vacant slot and returns its occupied handle.
    pub fn insert_entry(self, value: V) -> OccupiedEntry<'a, K, V> {
        let index = self.map.insert_at(self.parent, self.left, self.key, value);
        OccupiedEntry { map: self.map, index }
    }
}
impl<'a, K: Ord, V> OccupiedEntry<'a, K, V> {
    pub fn remove(self) -> V { self.remove_entry().1 }
    pub fn remove_entry(self) -> (K, V) {
        self.map.remove_index(self.index)
    }
    pub fn key(&self) -> &K { &self.map.nodes[self.index].entry.as_ref().unwrap().0 }
    pub fn get(&self) -> &V { &self.map.nodes[self.index].entry.as_ref().unwrap().1 }
    pub fn get_mut(&mut self) -> &mut V { &mut self.map.nodes[self.index].entry.as_mut().unwrap().1 }
    pub fn into_mut(self) -> &'a mut V { &mut self.map.nodes[self.index].entry.as_mut().unwrap().1 }
    pub fn insert(&mut self, value: V) -> V {
        core::mem::replace(&mut self.map.nodes[self.index].entry.as_mut().unwrap().1, value)
    }
}

impl<K: Ord + core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for Entry<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Entry::Occupied(entry) => f.debug_tuple("Entry").field(entry).finish(),
            Entry::Vacant(entry) => f.debug_tuple("Entry").field(entry).finish(),
        }
    }
}
impl<K: Ord + core::fmt::Debug, V> core::fmt::Debug for VacantEntry<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("VacantEntry").field(self.key()).finish()
    }
}
impl<K: Ord + core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for OccupiedEntry<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("OccupiedEntry")
            .field("key", self.key())
            .field("value", self.get())
            .finish()
    }
}

impl<K, V> IntoIter<K, V> {
    fn remaining(&self) -> Iter<'_, K, V> {
        Iter { walk: Walk::new(&self.map.nodes, self.span), remaining: self.map.len }
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for Iter<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_list().entries(self.clone()).finish() }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for IterMut<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.walk.rest()).finish()
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for IntoIter<K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_list().entries(self.remaining()).finish() }
}
impl<K: core::fmt::Debug, V> core::fmt::Debug for Keys<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_list().entries(self.clone()).finish() }
}
impl<K, V: core::fmt::Debug> core::fmt::Debug for Values<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_list().entries(self.clone()).finish() }
}
impl<K, V: core::fmt::Debug> core::fmt::Debug for ValuesMut<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.inner.walk.rest().map(|(_, value)| value)).finish()
    }
}
impl<K, V: core::fmt::Debug> core::fmt::Debug for IntoValues<K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_list().entries(self.inner.remaining().map(|(_, value)| value)).finish() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(map: &BTreeMap<i32, i32>) {
        fn visit(map: &BTreeMap<i32, i32>, index: usize, parent: usize, lower: Option<i32>, upper: Option<i32>, seen: &mut [bool]) -> usize {
            if index == NONE { return 0; }
            assert!(!seen[index], "tree link repeats slot {index}");
            seen[index] = true;
            let node = &map.nodes[index];
            assert_eq!(node.parent, parent);
            let key = node.entry.as_ref().unwrap().0;
            assert!(lower.is_none_or(|bound| bound < key));
            assert!(upper.is_none_or(|bound| key < bound));
            let left = visit(map, node.left, index, lower, Some(key), seen);
            let right = visit(map, node.right, index, Some(key), upper, seen);
            assert!(left.abs_diff(right) <= 1, "unbalanced key {key}: {left}, {right}");
            assert_eq!(node.height, 1 + left.max(right));
            node.height
        }
        let mut seen = vec![false; map.nodes.len()];
        visit(map, map.root, NONE, None, None, &mut seen);
        assert_eq!(seen.iter().filter(|&&live| live).count(), map.len());
        let mut free = map.free;
        while free != NONE {
            assert!(!seen[free], "free link repeats occupied slot {free}");
            seen[free] = true;
            assert!(map.nodes[free].entry.is_none());
            free = map.nodes[free].right;
        }
        assert!(seen.iter().all(|&reachable| reachable));
    }

    #[test]
    fn mixed_removal_entry_and_reuse_preserve_avl_invariants() {
        let mut map = BTreeMap::new();
        let mut reference = std::collections::BTreeMap::new();
        let mut state = 17u32;
        for step in 0..12000 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let key = ((state >> 8) % 257) as i32;
            match state & 3 {
                0 => assert_eq!(map.remove_entry(&key), reference.remove_entry(&key)),
                1 => assert_eq!(map.insert(key, step), reference.insert(key, step)),
                _ => {
                    *map.entry(key).and_modify(|value| *value += 1).or_default() += 3;
                    *reference.entry(key).and_modify(|value| *value += 1).or_default() += 3;
                }
            }
            validate(&map);
            assert_eq!(map.iter().collect::<Vec<_>>(), reference.iter().collect::<Vec<_>>());
        }
        let slots = map.nodes.len();
        for key in 0..257 { assert_eq!(map.remove(&key), reference.remove(&key)); validate(&map); }
        assert!(map.is_empty());
        for key in 0..128 { map.insert(key, key); validate(&map); }
        assert_eq!(map.nodes.len(), slots, "insertion must reuse vacant slots");
    }

    #[test]
    fn comparator_and_entry_callback_panics_leave_map_usable() {
        use std::cell::Cell;
        use std::panic::{AssertUnwindSafe, catch_unwind};
        struct Key<'a> { value: i32, remaining: &'a Cell<usize> }
        impl PartialEq for Key<'_> { fn eq(&self, other: &Self) -> bool { self.value == other.value } }
        impl Eq for Key<'_> {}
        impl PartialOrd for Key<'_> { fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) } }
        impl Ord for Key<'_> {
            fn cmp(&self, other: &Self) -> Ordering {
                let remaining = self.remaining.get();
                assert_ne!(remaining, 0, "comparison panic");
                self.remaining.set(remaining - 1);
                self.value.cmp(&other.value)
            }
        }
        for quota in 0..8 {
            let remaining = Cell::new(usize::MAX);
            let mut map = BTreeMap::new();
            for value in 0..257 { map.insert(Key { value, remaining: &remaining }, value); }
            remaining.set(quota);
            let removed = catch_unwind(AssertUnwindSafe(|| map.remove(&Key { value: 149, remaining: &remaining })));
            remaining.set(usize::MAX);
            assert_eq!(map.len(), if removed.is_err() { 257 } else { 256 });
            let values: Vec<_> = map.iter().map(|(key, &value)| (key.value, value)).collect();
            assert!(values.windows(2).all(|pair| pair[0].0 < pair[1].0));
            for (key, value) in values { assert_eq!(map.get(&Key { value: key, remaining: &remaining }), Some(&value)); }
        }
        let mut map = BTreeMap::new();
        map.insert(1, 2);
        assert!(catch_unwind(AssertUnwindSafe(|| { map.entry(3).or_insert_with(|| panic!("initializer panic")); })).is_err());
        assert_eq!(map.len(), 1);
        assert!(catch_unwind(AssertUnwindSafe(|| { map.entry(1).and_modify(|value| { *value = 9; panic!("callback panic"); }); })).is_err());
        assert_eq!(map.get(&1), Some(&9));
        validate(&map);
    }

    #[test]
    fn removed_key_drop_panics_after_tree_is_consistent() {
        use std::cell::Cell;
        use std::panic::{AssertUnwindSafe, catch_unwind};
        struct Key<'a> { rank: i32, tag: i32, armed: &'a Cell<bool>, drops: &'a Cell<usize> }
        impl Borrow<i32> for Key<'_> { fn borrow(&self) -> &i32 { &self.rank } }
        impl PartialEq for Key<'_> { fn eq(&self, other: &Self) -> bool { self.rank == other.rank } }
        impl Eq for Key<'_> {}
        impl PartialOrd for Key<'_> { fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) } }
        impl Ord for Key<'_> { fn cmp(&self, other: &Self) -> Ordering { self.rank.cmp(&other.rank) } }
        impl Drop for Key<'_> {
            fn drop(&mut self) {
                self.drops.set(self.drops.get() + 1);
                if self.rank == 15 && self.armed.replace(false) { panic!("key destructor panic"); }
            }
        }
        let armed = Cell::new(false);
        let drops = Cell::new(0);
        let mut map = BTreeMap::new();
        for rank in 0..31 { map.insert(Key { rank, tag: 0, armed: &armed, drops: &drops }, rank); }
        let called = Cell::new(false);
        map.entry(Key { rank: 0, tag: 1, armed: &armed, drops: &drops }).or_insert_with(|| { called.set(true); 99 });
        assert!(!called.get());
        assert_eq!(drops.get(), 1);
        assert_eq!(map.first_key_value().unwrap().0.tag, 0);
        armed.set(true);
        assert!(catch_unwind(AssertUnwindSafe(|| map.remove(&15))).is_err());
        assert_eq!(map.len(), 30);
        assert_eq!(drops.get(), 2);
        assert!(!map.contains_key(&15));
        for rank in 0..31 { if rank != 15 { assert_eq!(map.get(&rank), Some(&rank)); } }
        map.insert(Key { rank: 15, tag: 2, armed: &armed, drops: &drops }, 150);
        assert_eq!(map.len(), 31);
        assert_eq!(map.get(&15), Some(&150));
        drop(map);
        assert_eq!(drops.get(), 33);
    }

    #[test]
    fn retain_and_range_preserve_tree_and_unwinding_invariants() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        use core::ops::Bound::{Included, Excluded};
        let mut map = BTreeMap::new();
        let mut reference = std::collections::BTreeMap::new();
        for i in (0..1023).rev() { map.insert(i, i); reference.insert(i, i); }
        for divisor in [3, 7, 13, 2] {
            map.retain(|key, value| { *value += 3; key % divisor != 0 });
            reference.retain(|key, value| { *value += 3; key % divisor != 0 });
            validate(&map);
            assert_eq!(map.iter().collect::<Vec<_>>(), reference.iter().collect::<Vec<_>>());
        }
        assert!(catch_unwind(AssertUnwindSafe(|| map.retain(|key, value| {
            *value += 1;
            if *key > 400 { panic!("retain callback"); }
            key % 5 != 0
        }))).is_err());
        assert!(catch_unwind(AssertUnwindSafe(|| reference.retain(|key, value| {
            *value += 1;
            if *key > 400 { panic!("retain callback"); }
            key % 5 != 0
        }))).is_err());
        validate(&map);
        assert_eq!(map.iter().collect::<Vec<_>>(), reference.iter().collect::<Vec<_>>());
        for lower in 0..32 {
            for upper in lower..32 {
                for (left, right) in [(Included(lower), Included(upper)), (Included(lower), Excluded(upper)), (Excluded(lower), Included(upper)), (Excluded(lower), Excluded(upper))] {
                    if lower == upper && matches!((left, right), (Excluded(_), Excluded(_))) { continue; }
                    let expected: Vec<_> = reference.range((left, right)).collect();
                    assert_eq!(map.range((left, right)).collect::<Vec<_>>(), expected);
                    let mut iter = map.range((left, right));
                    let mut host = reference.range((left, right));
                    while host.clone().next().is_some() {
                        assert_eq!(iter.next(), host.next());
                        assert_eq!(iter.next_back(), host.next_back());
                    }
                    assert!(iter.next().is_none());
                    assert!(iter.next_back().is_none());
                }
            }
        }
        for bounds in [(Included(9), Included(2)), (Excluded(4), Excluded(4))] {
            assert!(catch_unwind(|| map.range(bounds)).is_err());
            assert!(catch_unwind(|| reference.range(bounds)).is_err());
        }
        map.clear(); reference.clear();
        assert_eq!(map.range((Excluded(4), Excluded(4))).count(), 0);
        validate(&map);
        map.insert(1, 1); validate(&map);
    }

    #[test]
    fn retained_value_drop_panics_after_tree_links_are_consistent() {
        use std::cell::Cell;
        use std::panic::{AssertUnwindSafe, catch_unwind};
        struct Value<'a> { key: i32, armed: &'a Cell<bool>, drops: &'a Cell<usize> }
        impl Drop for Value<'_> {
            fn drop(&mut self) {
                self.drops.set(self.drops.get() + 1);
                if self.key == 5 && self.armed.replace(false) { panic!("value destructor"); }
            }
        }
        let armed = Cell::new(true);
        let drops = Cell::new(0);
        let mut map = BTreeMap::new();
        for key in 0..31 { map.insert(key, Value { key, armed: &armed, drops: &drops }); }
        assert!(catch_unwind(AssertUnwindSafe(|| map.retain(|key, _| key % 2 == 0))).is_err());
        assert_eq!(map.len(), 28);
        assert_eq!(drops.get(), 3);
        assert!(!map.contains_key(&1) && !map.contains_key(&3) && !map.contains_key(&5));
        assert_eq!(map.last_key_value().unwrap().0, &30);
        map.insert(33, Value { key: 33, armed: &armed, drops: &drops });
        drop(map);
        assert_eq!(drops.get(), 32);
    }

    #[test]
    fn occupied_removal_does_not_compare_after_lookup() {
        use std::cell::Cell;
        struct Key<'a> { value: i32, allowed: &'a Cell<bool> }
        impl PartialEq for Key<'_> { fn eq(&self, other: &Self) -> bool { self.value == other.value } }
        impl Eq for Key<'_> {}
        impl PartialOrd for Key<'_> { fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) } }
        impl Ord for Key<'_> {
            fn cmp(&self, other: &Self) -> Ordering {
                assert!(self.allowed.get(), "occupied removal called Ord");
                self.value.cmp(&other.value)
            }
        }
        let allowed = Cell::new(true);
        let mut map = BTreeMap::new();
        for value in 0..127 { map.insert(Key { value, allowed: &allowed }, value); }
        for value in [63, 31, 95, 0, 126] {
            let entry = match map.entry(Key { value, allowed: &allowed }) {
                Entry::Occupied(entry) => entry,
                Entry::Vacant(_) => panic!("missing key"),
            };
            allowed.set(false);
            let removed = entry.remove_entry();
            allowed.set(true);
            assert_eq!((removed.0.value, removed.1), (value, value));
            assert!(!map.contains_key(&Key { value, allowed: &allowed }));
            assert!(map.iter().map(|(key, _)| key.value).collect::<Vec<_>>().windows(2).all(|w| w[0] < w[1]));
        }
    }

    #[test]
    fn append_comparison_and_replaced_value_panics_preserve_ownership() {
        use std::cell::Cell;
        use std::panic::{AssertUnwindSafe, catch_unwind};
        struct Key<'a> { value: i32, remaining: &'a Cell<usize> }
        impl PartialEq for Key<'_> { fn eq(&self, other: &Self) -> bool { self.value == other.value } }
        impl Eq for Key<'_> {}
        impl PartialOrd for Key<'_> { fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) } }
        impl Ord for Key<'_> {
            fn cmp(&self, other: &Self) -> Ordering {
                let remaining = self.remaining.get();
                assert!(remaining != 0, "comparison once");
                self.remaining.set(remaining - 1);
                self.value.cmp(&other.value)
            }
        }
        struct Value<'a> { value: i32, bomb: &'a Cell<bool>, drops: &'a Cell<usize> }
        impl Drop for Value<'_> {
            fn drop(&mut self) {
                self.drops.set(self.drops.get() + 1);
                if self.value == 5 && self.bomb.replace(false) { panic!("drop once"); }
            }
        }
        for quota in 0..9 {
            let remaining = Cell::new(usize::MAX);
            let bomb = Cell::new(false);
            let drops = Cell::new(0);
            let mut left = BTreeMap::new();
            let mut right = BTreeMap::new();
            for value in 0..15 { left.insert(Key { value, remaining: &remaining }, Value { value, bomb: &bomb, drops: &drops }); }
            for value in 7..22 { right.insert(Key { value, remaining: &remaining }, Value { value: value + 100, bomb: &bomb, drops: &drops }); }
            remaining.set(quota);
            let _ = catch_unwind(AssertUnwindSafe(|| left.append(&mut right)));
            remaining.set(usize::MAX);
            assert!(right.is_empty());
            let keys: Vec<_> = left.keys().map(|key| key.value).collect();
            assert!(keys.windows(2).all(|w| w[0] < w[1]));
            for key in keys { assert!(left.contains_key(&Key { value: key, remaining: &remaining })); }
            drop(left); drop(right);
            assert_eq!(drops.get(), 30);
        }
        let remaining = Cell::new(usize::MAX);
        let bomb = Cell::new(false);
        let drops = Cell::new(0);
        let mut left = BTreeMap::new();
        let mut right = BTreeMap::new();
        left.insert(Key { value: 5, remaining: &remaining }, Value { value: 5, bomb: &bomb, drops: &drops });
        for value in 4..7 { right.insert(Key { value, remaining: &remaining }, Value { value: value + 100, bomb: &bomb, drops: &drops }); }
        bomb.set(true);
        assert!(catch_unwind(AssertUnwindSafe(|| left.append(&mut right))).is_err());
        assert!(right.is_empty());
        assert_eq!(left.get(&Key { value: 5, remaining: &remaining }).unwrap().value, 105);
        drop(left); drop(right); assert_eq!(drops.get(), 4);
    }

    #[test]
    fn mutable_iterator_debug_panic_does_not_consume_entries() {
        use std::cell::Cell;
        use std::panic::{AssertUnwindSafe, catch_unwind};
        struct Value<'a>(&'a Cell<bool>, i32);
        impl core::fmt::Debug for Value<'_> {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                assert!(!self.0.replace(false), "format once");
                self.1.fmt(f)
            }
        }
        let bomb = Cell::new(false);
        let mut map = BTreeMap::new();
        for key in 0..7 { map.insert(key, Value(&bomb, key)); }
        let mut iter = map.iter_mut();
        iter.next().unwrap().1.1 += 10;
        iter.next_back().unwrap().1.1 += 20;
        bomb.set(true);
        assert!(catch_unwind(AssertUnwindSafe(|| format!("{iter:?}"))).is_err());
        assert_eq!(iter.len(), 5);
        let references: Vec<_> = iter.collect();
        for (key, value) in references { value.1 += *key; }
        assert_eq!(map.values().map(|v| v.1).collect::<Vec<_>>(), [10, 2, 4, 6, 8, 10, 26]);
    }

}

/// A borrowed, double-ended view over an ordered key interval.
pub struct Range<'a, K, V> {
    walk: Walk<'a, K, V>,
}
impl<K, V> Clone for Range<'_, K, V> {
    fn clone(&self) -> Self { Self { walk: self.walk.clone() } }
}
impl<K, V> Default for Range<'_, K, V> {
    fn default() -> Self { Self { walk: Walk::default() } }
}
impl<'a, K, V> Iterator for Range<'a, K, V> {
    type Item = (&'a K, &'a V);
    fn next(&mut self) -> Option<Self::Item> { self.walk.take(true) }
}
impl<'a, K, V> core::iter::DoubleEndedIterator for Range<'a, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> { self.walk.take(false) }
}
impl<K, V> core::iter::FusedIterator for Range<'_, K, V> {}

impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for Range<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}

/// A mutable, double-ended view over an ordered key interval.
pub struct RangeMut<'a, K, V> {
    walk: WalkMut<'a, K, V>,
}
impl<K, V> Default for RangeMut<'_, K, V> {
    fn default() -> Self { Self { walk: WalkMut::default() } }
}
impl<'a, K, V> Iterator for RangeMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);
    fn next(&mut self) -> Option<Self::Item> { self.walk.take(true) }
}
impl<'a, K, V> core::iter::DoubleEndedIterator for RangeMut<'a, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> { self.walk.take(false) }
}
impl<K, V> core::iter::FusedIterator for RangeMut<'_, K, V> {}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for RangeMut<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.walk.rest()).finish()
    }
}

/// An iterator that removes entries accepted by the predicate as it advances.
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct ExtractIf<'a, K, V, R, F> {
    pred: F,
    inner: ExtractIfInner<'a, K, V, R>,
}

pub(super) struct ExtractIfInner<'a, K, V, R> {
    map: &'a mut BTreeMap<K, V>,
    range: R,
    next: usize,
}

impl<K, V, R> ExtractIfInner<'_, K, V, R> {
    pub(super) fn peek(&self) -> Option<(&K, &V)> {
        if self.next == NONE {
            return None;
        }
        self.map.nodes[self.next].entry.as_ref().map(|(key, value)| (key, value))
    }

    pub(super) fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.map.len()))
    }

    pub(super) fn next<F>(&mut self, pred: &mut F) -> Option<(K, V)>
    where K: PartialOrd, R: core::ops::RangeBounds<K>, F: FnMut(&K, &mut V) -> bool {
        use core::ops::Bound::{Excluded, Included, Unbounded};

        while self.next != NONE {
            // If the predicate unwinds, the current entry stays in the map
            // and the iterator cannot call the predicate a second time.
            let index = core::mem::replace(&mut self.next, NONE);
            let (key, value) = self.map.nodes[index].entry.as_mut().unwrap();
            match self.range.end_bound() {
                Included(end) if (*key).le(end) => {},
                Excluded(end) if (*key).lt(end) => {},
                Unbounded => {},
                _ => return None,
            }
            let remove = pred(key, value);
            let next = self.map.successor(index);
            if remove {
                let entry = self.map.remove_index(index);
                self.next = next;
                return Some(entry);
            }
            self.next = next;
        }
        None
    }
}

impl<K, V, R, F> Iterator for ExtractIf<'_, K, V, R, F>
where K: PartialOrd, R: core::ops::RangeBounds<K>, F: FnMut(&K, &mut V) -> bool {
    type Item = (K, V);
    fn next(&mut self) -> Option<Self::Item> { self.inner.next(&mut self.pred) }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}

impl<K, V, R, F> core::iter::FusedIterator for ExtractIf<'_, K, V, R, F>
where K: PartialOrd, R: core::ops::RangeBounds<K>, F: FnMut(&K, &mut V) -> bool {}

impl<K: core::fmt::Debug, V: core::fmt::Debug, R, F> core::fmt::Debug for ExtractIf<'_, K, V, R, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ExtractIf").field("peek", &self.inner.peek()).finish_non_exhaustive()
    }
}

impl<'a, K: 'a + Copy + Ord, V: 'a + Copy> core::iter::Extend<(&'a K, &'a V)> for BTreeMap<K, V> {
    fn extend<I: IntoIterator<Item = (&'a K, &'a V)>>(&mut self, iter: I) {
        for (&key, &value) in iter { self.insert(key, value); }
    }
}
