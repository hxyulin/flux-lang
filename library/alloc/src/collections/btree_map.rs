//! An ordered map with logarithmic lookup, insertion and removal.
//!
//! The public subset follows `BTreeMap`, and so does the storage: a B-tree
//! whose nodes hold up to 11 keys and values in inline arrays, which lookups
//! scan in order. An internal node also holds up to 12 child edges. All leaves
//! are at the same depth, and every node but the root holds at least 5
//! entries. Insertion splits a full node in two; removal merges an underfull
//! node with a sibling, or moves one entry over from it.
//!
//! Nodes live in one allocation and name each other by `u32` index: a parent
//! its children, and a child its parent and its edge there, so iterators step
//! from entry to entry without a stack. Freed nodes are reused through a free
//! list. The allocation begins with what only changes to its nodes need, so a
//! map is three words, as rustc's is.
//! A change allocates every node it needs before it moves an entry, so an
//! allocation that unwinds leaves the tree as it was.
//! Allocator-parameter APIs remain outside this subset.
use crate::alloc::{self, Layout};
use crate::vec::Vec;
use core::borrow::Borrow;
use core::cmp::Ordering;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use core::mem::{self, MaybeUninit};
use core::ptr::{self, NonNull};

// Literals, since array lengths here cannot refer to computed constants.
const B: usize = 6;
/// The most entries a node holds: `2 * B - 1`.
const CAPACITY: usize = 11;
/// The most edges an internal node holds.
const EDGES: usize = 12;
/// The fewest entries a node other than the root holds: `B - 1`.
const MIN_LEN: usize = 5;
const NONE: u32 = u32::MAX;

struct Node<K, V> {
    keys: [MaybeUninit<K>; CAPACITY],
    vals: [MaybeUninit<V>; CAPACITY],
    /// The children of an internal node. A leaf leaves them unused.
    edges: [u32; EDGES],
    /// The parent, or `NONE` at the root. A free node names the next free one.
    parent: u32,
    /// This node's edge in its parent.
    parent_idx: u16,
    /// The number of entries, which fill the front of `keys` and `vals`.
    len: u16,
}

type Slot<K, V> = (MaybeUninit<K>, MaybeUninit<V>);

/// What the allocation of a map's nodes begins with.
#[derive(Clone, Copy)]
struct Header {
    /// The nodes there is room for.
    capacity: u32,
    /// The nodes made so far, in use or free.
    count: u32,
    /// The first free node, or `NONE`.
    free: u32,
    free_len: u32,
}

/// The nodes of a map. Their entries are the map's to drop.
struct Nodes<K, V> {
    /// The first node, after the header; or nothing yet.
    first: Option<NonNull<Node<K, V>>>,
}

// SAFETY: the nodes are owned, and shared only as the map is.
unsafe impl<K: Send, V: Send> Send for Nodes<K, V> {}
// SAFETY: as above.
unsafe impl<K: Sync, V: Sync> Sync for Nodes<K, V> {}

// SAFETY: this frees memory, and uses no key or value.
unsafe impl<#[may_dangle] K, #[may_dangle] V> Drop for Nodes<K, V> {
    fn drop(&mut self) {
        if self.first.is_some() {
            let layout = Self::layout(self.header().capacity);
            // SAFETY: the allocation was made with this layout.
            unsafe { alloc::dealloc(self.base(), layout) };
        }
    }
}

impl<K, V> Nodes<K, V> {
    const fn new() -> Self {
        Nodes { first: None }
    }

    /// The bytes before the first node.
    fn offset() -> usize {
        let align = mem::align_of::<Node<K, V>>();
        if align > mem::size_of::<Header>() { align } else { mem::size_of::<Header>() }
    }

    fn layout(capacity: u32) -> Layout {
        let bytes = mem::size_of::<Node<K, V>>()
            .checked_mul(capacity as usize)
            .and_then(|bytes| bytes.checked_add(Self::offset()));
        // The header needs no more than a node's alignment: both hold `u32`s.
        bytes
            .and_then(|bytes| Layout::from_size_align(bytes, mem::align_of::<Node<K, V>>()).ok())
            .expect("capacity overflow")
    }

    fn as_ptr(&self) -> *const Node<K, V> {
        match self.first {
            Some(first) => first.as_ptr(),
            None => ptr::null(),
        }
    }

    fn as_mut_ptr(&mut self) -> *mut Node<K, V> {
        self.as_ptr() as *mut Node<K, V>
    }

    /// Where the allocation begins. There must be one.
    fn base(&self) -> *mut u8 {
        let first = self.as_ptr() as *mut u8;
        // SAFETY: the nodes begin this far into the allocation.
        unsafe { first.sub(Self::offset()) }
    }

    fn header(&self) -> Header {
        if self.first.is_none() {
            return Header { capacity: 0, count: 0, free: NONE, free_len: 0 };
        }
        // SAFETY: an allocation begins with its header.
        unsafe { (self.base() as *const Header).read() }
    }

    /// Writes the header of nodes that have an allocation.
    fn set_header(&mut self, header: Header) {
        assert!(self.first.is_some());
        // SAFETY: an allocation begins with its header.
        unsafe { (self.base() as *mut Header).write(header) };
    }

    /// Makes room for `additional` more nodes, for at least twice as many if
    /// there were some: a node is large, and most maps need just one.
    fn grow(&mut self, additional: u32) {
        let mut header = self.header();
        let needed = header.count.checked_add(additional).expect("BTreeMap node limit");
        let doubled = header.capacity.saturating_mul(2);
        let capacity = if doubled > needed { doubled } else { needed };
        let layout = Self::layout(capacity);
        // SAFETY: a layout with a header is not empty, and the old block has
        // the layout of its capacity.
        let base = unsafe {
            if self.first.is_none() {
                alloc::alloc(layout)
            } else {
                alloc::realloc(self.base(), Self::layout(header.capacity), layout.size())
            }
        };
        if base.is_null() {
            alloc::handle_alloc_error(layout);
        }
        // SAFETY: the block holds the header and then the nodes.
        self.first = Some(unsafe { NonNull::new_unchecked(base.add(Self::offset()) as *mut Node<K, V>) });
        header.capacity = capacity;
        self.set_header(header);
    }

    /// Makes `count` nodes free.
    fn reserve(&mut self, count: u32) {
        let mut header = self.header();
        if header.free_len >= count {
            return;
        }
        let missing = count - header.free_len;
        if header.capacity - header.count < missing {
            self.grow(missing);
            header = self.header();
        }
        for _ in 0..missing {
            let index = header.count;
            assert!(index != NONE, "BTreeMap node limit");
            // SAFETY: there is room for the node. Its entries may stay
            // uninitialized; writing the rest makes it a free node.
            unsafe {
                let node = self.as_mut_ptr().add(index as usize);
                (&raw mut (*node).edges).write([NONE; EDGES]);
                (&raw mut (*node).parent).write(header.free);
                (&raw mut (*node).parent_idx).write(0);
                (&raw mut (*node).len).write(0);
            }
            header.count += 1;
            header.free = index;
            header.free_len += 1;
        }
        self.set_header(header);
    }
}

impl<K, V> Node<K, V> {
    fn len(&self) -> usize {
        self.len as usize
    }

    fn key(&self, i: usize) -> &K {
        assert!(i < self.len());
        // SAFETY: the first `len` keys are initialized.
        unsafe { self.keys[i].assume_init_ref() }
    }

    fn val(&self, i: usize) -> &V {
        assert!(i < self.len());
        // SAFETY: the first `len` values are initialized.
        unsafe { self.vals[i].assume_init_ref() }
    }

    fn entry_mut(&mut self, i: usize) -> (&mut K, &mut V) {
        assert!(i < self.len());
        // SAFETY: the first `len` entries are initialized.
        unsafe { (self.keys[i].assume_init_mut(), self.vals[i].assume_init_mut()) }
    }

    /// Puts an entry at `i`, moving the ones after it right. The node has room.
    fn insert(&mut self, i: usize, (key, value): Slot<K, V>) {
        let len = self.len();
        slide(&mut self.keys, i, i + 1, len - i);
        slide(&mut self.vals, i, i + 1, len - i);
        self.keys[i] = key;
        self.vals[i] = value;
        self.len += 1;
    }

    /// Takes the entry at `i` out, moving the ones after it left.
    fn remove(&mut self, i: usize) -> Slot<K, V> {
        let len = self.len();
        assert!(i < len);
        let entry = take_slot(self, i);
        slide(&mut self.keys, i + 1, i, len - i - 1);
        slide(&mut self.vals, i + 1, i, len - i - 1);
        self.len -= 1;
        entry
    }

    /// Swaps the entry at `i`, which must be initialized, for another.
    fn replace(&mut self, i: usize, key: K, value: V) -> (K, V) {
        assert!(i < self.len());
        let old = take_slot(self, i);
        self.keys[i] = MaybeUninit::new(key);
        self.vals[i] = MaybeUninit::new(value);
        // SAFETY: the slot held an entry.
        unsafe { (old.0.assume_init(), old.1.assume_init()) }
    }
}

/// Moves entry `i` out of its slots, leaving them uninitialized.
fn take_slot<K, V>(node: &mut Node<K, V>, i: usize) -> Slot<K, V> {
    (
        mem::replace(&mut node.keys[i], MaybeUninit::uninit()),
        mem::replace(&mut node.vals[i], MaybeUninit::uninit()),
    )
}

/// Moves `count` slots from `src` to `dst`; the ranges may overlap. A loop,
/// not `ptr::copy`, since the counts are too small to pay for a call.
fn slide<T>(slots: &mut [MaybeUninit<T>], src: usize, dst: usize, count: usize) {
    assert!(src + count <= slots.len() && dst + count <= slots.len());
    let base = slots.as_mut_ptr();
    // SAFETY: both ranges lie within `slots`. Copying from the end when
    // moving right, and from the start when moving left, reads each slot
    // before it is overwritten.
    unsafe {
        if dst > src {
            let mut i = count;
            while i > 0 {
                i -= 1;
                base.add(dst + i).write(base.add(src + i).read());
            }
        } else {
            for i in 0..count {
                base.add(dst + i).write(base.add(src + i).read());
            }
        }
    }
}

/// The entry `idx` of `node`, which is `height` levels above the leaves.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Pos {
    node: u32,
    idx: u32,
    height: u32,
}

impl Pos {
    const NONE: Pos = Pos { node: NONE, idx: 0, height: 0 };

    fn is_none(self) -> bool {
        self.node == NONE
    }
}

// Raw navigation, shared by the map and its iterators. It reads node links
// and lengths only, never entries, so it may run while entries are borrowed.
//
// # Safety
// `nodes` must point to the nodes of a map. The nodes given, and the links of
// every node reached, must name nodes of that map.

/// The first leaf below `node`, which is `height` above the leaves.
unsafe fn first_leaf<K, V>(nodes: *const Node<K, V>, mut node: u32, mut height: u32) -> u32 {
    while height > 0 {
        // SAFETY: as the caller guarantees.
        node = unsafe { (*nodes.add(node as usize)).edges[0] };
        height -= 1;
    }
    node
}

/// The last leaf below `node`, with the edge after its last entry.
unsafe fn last_leaf_edge<K, V>(nodes: *const Node<K, V>, mut node: u32, mut height: u32) -> (u32, u32) {
    // SAFETY: as the caller guarantees.
    unsafe {
        while height > 0 {
            let at = nodes.add(node as usize);
            node = (*at).edges[(*at).len as usize];
            height -= 1;
        }
        (node, (*nodes.add(node as usize)).len as u32)
    }
}

/// The first entry after edge `idx` of leaf `node`, if any.
unsafe fn kv_after<K, V>(nodes: *const Node<K, V>, mut node: u32, mut idx: u32) -> Pos {
    let mut height = 0;
    // SAFETY: as the caller guarantees.
    unsafe {
        loop {
            let at = nodes.add(node as usize);
            if idx < (*at).len as u32 {
                return Pos { node, idx, height };
            }
            if (*at).parent == NONE {
                return Pos::NONE;
            }
            idx = (*at).parent_idx as u32;
            node = (*at).parent;
            height += 1;
        }
    }
}

/// The last entry before edge `idx` of leaf `node`, if any.
unsafe fn kv_before<K, V>(nodes: *const Node<K, V>, mut node: u32, mut idx: u32) -> Pos {
    let mut height = 0;
    // SAFETY: as the caller guarantees.
    unsafe {
        loop {
            if idx > 0 {
                return Pos { node, idx: idx - 1, height };
            }
            let at = nodes.add(node as usize);
            if (*at).parent == NONE {
                return Pos::NONE;
            }
            idx = (*at).parent_idx as u32;
            node = (*at).parent;
            height += 1;
        }
    }
}

/// The entry after `pos`, if any.
unsafe fn next_kv<K, V>(nodes: *const Node<K, V>, pos: Pos) -> Pos {
    // SAFETY: as the caller guarantees.
    unsafe {
        if pos.height == 0 {
            return kv_after(nodes, pos.node, pos.idx + 1);
        }
        let child = (*nodes.add(pos.node as usize)).edges[pos.idx as usize + 1];
        kv_after(nodes, first_leaf(nodes, child, pos.height - 1), 0)
    }
}

/// The entry before `pos`, if any.
unsafe fn prev_kv<K, V>(nodes: *const Node<K, V>, pos: Pos) -> Pos {
    // SAFETY: as the caller guarantees.
    unsafe {
        if pos.height == 0 {
            return kv_before(nodes, pos.node, pos.idx);
        }
        let child = (*nodes.add(pos.node as usize)).edges[pos.idx as usize];
        let (leaf, idx) = last_leaf_edge(nodes, child, pos.height - 1);
        kv_before(nodes, leaf, idx)
    }
}

/// The entries from `front` to `back` in key order, or none if `front` is `NONE`.
#[derive(Clone, Copy)]
struct Span {
    front: Pos,
    back: Pos,
}

impl Span {
    const EMPTY: Span = Span { front: Pos::NONE, back: Pos::NONE };

    /// Takes the first entry, or the last.
    ///
    /// # Safety
    /// As for the navigation functions.
    unsafe fn take<K, V>(&mut self, nodes: *const Node<K, V>, first: bool) -> Option<Pos> {
        if self.front.is_none() {
            return None;
        }
        let pos = if first { self.front } else { self.back };
        if self.front == self.back {
            *self = Span::EMPTY;
        } else if first {
            // SAFETY: as the caller guarantees.
            self.front = unsafe { next_kv(nodes, pos) };
        } else {
            // SAFETY: as the caller guarantees.
            self.back = unsafe { prev_kv(nodes, pos) };
        }
        Some(pos)
    }
}

/// Borrows the entries of a span, and of no other slot.
struct Walk<'a, K, V> {
    nodes: *const Node<K, V>,
    span: Span,
    marker: PhantomData<&'a (K, V)>,
}

// SAFETY: this is a shared borrow of the entries.
unsafe impl<K: Sync, V: Sync> Send for Walk<'_, K, V> {}
// SAFETY: this is a shared borrow of the entries.
unsafe impl<K: Sync, V: Sync> Sync for Walk<'_, K, V> {}

impl<K, V> Clone for Walk<'_, K, V> {
    fn clone(&self) -> Self { Self { nodes: self.nodes, span: self.span, marker: self.marker } }
}

impl<K, V> Default for Walk<'_, K, V> {
    fn default() -> Self { Walk { nodes: core::ptr::null(), span: Span::EMPTY, marker: PhantomData } }
}

impl<'a, K, V> Walk<'a, K, V> {
    fn new(nodes: &'a Nodes<K, V>, span: Span) -> Self {
        Walk { nodes: nodes.as_ptr(), span, marker: PhantomData }
    }

    fn take(&mut self, first: bool) -> Option<(&'a K, &'a V)> {
        // SAFETY: the span is of the map's entries, which are borrowed, so
        // nothing changes their links.
        unsafe {
            let pos = self.span.take(self.nodes, first)?;
            let node = &*self.nodes.add(pos.node as usize);
            Some((node.key(pos.idx as usize), node.val(pos.idx as usize)))
        }
    }
}

/// Borrows the entries of a span exclusively. Each is given once.
struct WalkMut<'a, K, V> {
    nodes: *mut Node<K, V>,
    span: Span,
    marker: PhantomData<&'a mut (K, V)>,
}

// SAFETY: this is an exclusive borrow of the entries not given yet.
unsafe impl<K: Send, V: Send> Send for WalkMut<'_, K, V> {}
// SAFETY: sharing it only shares the entries not given yet.
unsafe impl<K: Sync, V: Sync> Sync for WalkMut<'_, K, V> {}

impl<K, V> Default for WalkMut<'_, K, V> {
    fn default() -> Self { WalkMut { nodes: core::ptr::null_mut(), span: Span::EMPTY, marker: PhantomData } }
}

impl<'a, K, V> WalkMut<'a, K, V> {
    fn new(nodes: &'a mut Nodes<K, V>, span: Span) -> Self {
        WalkMut { nodes: nodes.as_mut_ptr(), span, marker: PhantomData }
    }

    fn take(&mut self, first: bool) -> Option<(&'a K, &'a mut V)> {
        // SAFETY: the span is of the map's entries, which are borrowed. This
        // entry leaves it, so it is not given again; the references point at
        // its slots alone, not at the node.
        unsafe {
            let pos = self.span.take(self.nodes as *const Node<K, V>, first)?;
            let node = self.nodes.add(pos.node as usize);
            let i = pos.idx as usize;
            let key = &*(&raw const (*node).keys).cast::<K>().add(i);
            let value = &mut *(&raw mut (*node).vals).cast::<V>().add(i);
            Some((key, value))
        }
    }

    /// The entries not given yet.
    fn rest(&self) -> Range<'_, K, V> {
        Range { walk: Walk { nodes: self.nodes, span: self.span, marker: PhantomData } }
    }
}

pub struct BTreeMap<K, V> {
    nodes: Nodes<K, V>,
    /// The root node, or `NONE` before the first insertion.
    root: u32,
    /// The number of levels above the leaves at the root.
    height: u32,
    len: usize,
    /// The map owns the keys and values that `nodes` holds as `MaybeUninit`.
    marker: PhantomData<(K, V)>,
}

// SAFETY: dropping the map drops its keys and values, and uses nothing else
// of theirs.
unsafe impl<#[may_dangle] K, #[may_dangle] V> Drop for BTreeMap<K, V> {
    fn drop(&mut self) {
        drop(self.take_all());
    }
}

impl<K: Clone, V: Clone> Clone for BTreeMap<K, V> {
    /// Clones each key and then its value, in key order, as Rust's map does.
    fn clone(&self) -> Self {
        let mut map = Self::new();
        let mut leaf = NONE;
        for (key, value) in self {
            let (key, value) = (key.clone(), value.clone());
            map.push_last(&mut leaf, key, value);
        }
        map.fix_right_border();
        map
    }
}

impl<K, V> Default for BTreeMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> BTreeMap<K, V> {
    pub const fn new() -> Self {
        Self { nodes: Nodes::new(), root: NONE, height: 0, len: 0, marker: PhantomData }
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

    /// Moves every entry out to an iterator, leaving the map empty.
    fn take_all(&mut self) -> IntoIter<K, V> {
        let span = self.span();
        let len = self.len;
        let nodes = mem::replace(&mut self.nodes, Nodes::new());
        // Assigning a new map would drop this one, so reset it field by field.
        (self.root, self.height, self.len) = (NONE, 0, 0);
        IntoIter { nodes, span, len, marker: PhantomData }
    }

    /// The node `index`, which the map or one of its nodes names.
    #[inline]
    fn node(&self, index: u32) -> &Node<K, V> {
        // SAFETY: positions and links in the map name its nodes.
        unsafe { &*self.nodes.as_ptr().add(index as usize) }
    }

    #[inline]
    fn node_mut(&mut self, index: u32) -> &mut Node<K, V> {
        // SAFETY: positions and links in the map name its nodes.
        unsafe { &mut *self.nodes.as_mut_ptr().add(index as usize) }
    }

    /// Two distinct nodes.
    fn pair(&mut self, a: u32, b: u32) -> (&mut Node<K, V>, &mut Node<K, V>) {
        assert!(a != b);
        let nodes = self.nodes.as_mut_ptr();
        // SAFETY: positions and links in the map name its nodes, and these
        // are two.
        unsafe { (&mut *nodes.add(a as usize), &mut *nodes.add(b as usize)) }
    }

    fn next_kv(&self, pos: Pos) -> Pos {
        // SAFETY: positions and links in the map name its nodes.
        unsafe { next_kv(self.nodes.as_ptr(), pos) }
    }

    fn kv_after(&self, (node, idx): (u32, u32)) -> Pos {
        // SAFETY: positions and links in the map name its nodes.
        unsafe { kv_after(self.nodes.as_ptr(), node, idx) }
    }

    fn first_leaf(&self, node: u32, height: u32) -> u32 {
        // SAFETY: positions and links in the map name its nodes.
        unsafe { first_leaf(self.nodes.as_ptr(), node, height) }
    }

    fn last_leaf_edge(&self, node: u32, height: u32) -> (u32, u32) {
        // SAFETY: positions and links in the map name its nodes.
        unsafe { last_leaf_edge(self.nodes.as_ptr(), node, height) }
    }

    /// All entries.
    fn span(&self) -> Span {
        if self.len == 0 {
            return Span::EMPTY;
        }
        let front = self.kv_after((self.first_leaf(self.root, self.height), 0));
        let (leaf, idx) = self.last_leaf_edge(self.root, self.height);
        // SAFETY: positions and links in the map name its nodes.
        let back = unsafe { kv_before(self.nodes.as_ptr(), leaf, idx) };
        Span { front, back }
    }

    fn end_pos(&self, first: bool) -> Pos {
        let span = self.span();
        if first { span.front } else { span.back }
    }

    /// The entry with `key`, or the leaf edge where it would go.
    fn search<Q: ?Sized>(&self, key: &Q) -> Result<Pos, (u32, u32)>
    where K: Borrow<Q>, Q: Ord {
        let mut node = self.root;
        let mut height = self.height;
        if node == NONE {
            return Err((NONE, 0));
        }
        loop {
            let at = self.node(node);
            let keys = &at.keys[..at.len()];
            let mut i = 0;
            while i < keys.len() {
                // SAFETY: the first `len` keys are initialized.
                let stored = unsafe { keys[i].assume_init_ref() };
                match key.cmp(stored.borrow()) {
                    Ordering::Greater => i += 1,
                    Ordering::Equal => return Ok(Pos { node, idx: i as u32, height }),
                    Ordering::Less => break,
                }
            }
            if height == 0 {
                return Err((node, i as u32));
            }
            node = at.edges[i];
            height -= 1;
        }
    }

    /// The first entry whose key `above` accepts. It must accept every key
    /// after one it accepts.
    fn lower_bound<F: FnMut(&K) -> bool>(&self, mut above: F) -> Pos {
        let mut found = Pos::NONE;
        if self.len == 0 {
            return found;
        }
        let (mut node, mut height) = (self.root, self.height);
        loop {
            let at = self.node(node);
            let mut i = 0;
            while i < at.len() && !above(at.key(i)) {
                i += 1;
            }
            if i < at.len() {
                found = Pos { node, idx: i as u32, height };
            }
            if height == 0 {
                return found;
            }
            node = at.edges[i];
            height -= 1;
        }
    }

    /// The last entry whose key `below` accepts. It must accept every key
    /// before one it accepts.
    fn upper_bound<F: FnMut(&K) -> bool>(&self, mut below: F) -> Pos {
        let mut found = Pos::NONE;
        if self.len == 0 {
            return found;
        }
        let (mut node, mut height) = (self.root, self.height);
        loop {
            let at = self.node(node);
            let mut i = at.len();
            while i > 0 && !below(at.key(i - 1)) {
                i -= 1;
            }
            if i > 0 {
                found = Pos { node, idx: i as u32 - 1, height };
            }
            if height == 0 {
                return found;
            }
            node = at.edges[i];
            height -= 1;
        }
    }

    /// Makes `count` nodes free, so that the change that follows cannot fail
    /// to allocate half way.
    fn reserve_nodes(&mut self, count: u32) {
        self.nodes.reserve(count);
    }

    fn free_node(&mut self, index: u32) {
        let mut header = self.nodes.header();
        let node = self.node_mut(index);
        node.parent = header.free;
        node.len = 0;
        header.free = index;
        header.free_len += 1;
        self.nodes.set_header(header);
    }

    fn alloc_node(&mut self) -> u32 {
        let mut header = self.nodes.header();
        let index = header.free;
        assert!(index != NONE);
        let node = self.node_mut(index);
        header.free = node.parent;
        header.free_len -= 1;
        node.parent = NONE;
        node.parent_idx = 0;
        node.len = 0;
        self.nodes.set_header(header);
        index
    }

    /// Makes `child` edge `i` of `node`.
    fn link(&mut self, node: u32, i: usize, child: u32) {
        self.node_mut(node).edges[i] = child;
        let child = self.node_mut(child);
        child.parent = node;
        child.parent_idx = i as u16;
    }

    /// Points the children on edges `from..=to` of `node` back at it.
    fn relink(&mut self, node: u32, from: usize, to: usize) {
        for i in from..=to {
            let child = self.node(node).edges[i];
            self.link(node, i, child);
        }
    }

    fn take_kv(&mut self, node: u32, i: usize) -> Slot<K, V> {
        take_slot(self.node_mut(node), i)
    }

    fn put_kv(&mut self, node: u32, i: usize, (key, value): Slot<K, V>) {
        let node = self.node_mut(node);
        node.keys[i] = key;
        node.vals[i] = value;
    }

    /// Moves `count` entry slots of `from`, from `i`, to `to` at `j`.
    fn move_kvs(&mut self, from: u32, i: usize, to: u32, j: usize, count: usize) {
        let (from, to) = self.pair(from, to);
        to.keys[j..j + count].swap_with_slice(&mut from.keys[i..i + count]);
        to.vals[j..j + count].swap_with_slice(&mut from.vals[i..i + count]);
    }

    /// Moves `count` edges of `from`, from `i`, to `to` at `j`.
    fn move_edges(&mut self, from: u32, i: usize, to: u32, j: usize, count: usize) {
        for k in 0..count {
            let child = self.node(from).edges[i + k];
            self.link(to, j + k, child);
        }
    }

    /// Moves the entries after `middle`, and the edges after it, to a new
    /// right sibling, and takes entry `middle` out.
    fn split(&mut self, node: u32, middle: usize, internal: bool) -> (u32, Slot<K, V>) {
        let right = self.alloc_node();
        let count = self.node(node).len() - middle - 1;
        self.move_kvs(node, middle + 1, right, 0, count);
        if internal {
            self.move_edges(node, middle + 1, right, 0, count + 1);
        }
        self.node_mut(right).len = count as u16;
        let node = self.node_mut(node);
        node.len = middle as u16 + 1;
        (right, node.remove(middle))
    }

    /// Puts an entry at `i` of internal `node`, with `edge` after it.
    fn insert_edge(&mut self, node: u32, i: usize, entry: Slot<K, V>, edge: u32) {
        let at = self.node_mut(node);
        let len = at.len();
        at.insert(i, entry);
        at.edges.copy_within(i + 1..len + 1, i + 2);
        self.link(node, i + 1, edge);
        self.relink(node, i + 2, len + 1);
    }

    /// Inserts an entry at a leaf edge from `search`, splitting full nodes on
    /// the way up. Returns where the entry ends up.
    #[inline]
    fn insert_at(&mut self, (leaf, idx): (u32, u32), key: K, value: V) -> Pos {
        if leaf != NONE && self.node(leaf).len() < CAPACITY {
            self.len += 1;
            let entry = (MaybeUninit::new(key), MaybeUninit::new(value));
            self.node_mut(leaf).insert(idx as usize, entry);
            return Pos { node: leaf, idx, height: 0 };
        }
        self.insert_growing((leaf, idx), key, value)
    }

    /// Adds an entry that needs a new node: the first one of the map, or one
    /// whose leaf is full.
    #[inline(never)]
    fn insert_growing(&mut self, (mut leaf, idx): (u32, u32), key: K, value: V) -> Pos {
        if leaf == NONE {
            self.reserve_nodes(1);
            leaf = self.alloc_node();
            self.root = leaf;
            self.height = 0;
        }
        // Each full node on the way up splits, and a full root needs a new one.
        let mut needed = 0;
        let mut node = leaf;
        while self.node(node).len() == CAPACITY {
            needed += 1;
            node = self.node(node).parent;
            if node == NONE {
                needed += 1;
                break;
            }
        }
        self.reserve_nodes(needed);
        self.len += 1;
        let entry = (MaybeUninit::new(key), MaybeUninit::new(value));
        let idx = idx as usize;
        if self.node(leaf).len() < CAPACITY {
            self.node_mut(leaf).insert(idx, entry);
            return Pos { node: leaf, idx: idx as u32, height: 0 };
        }
        let (middle, right_side, at) = splitpoint(idx);
        let (mut right, mut median) = self.split(leaf, middle, false);
        let target = if right_side { right } else { leaf };
        self.node_mut(target).insert(at, entry);
        let pos = Pos { node: target, idx: at as u32, height: 0 };
        let mut child = leaf;
        loop {
            let parent = self.node(child).parent;
            if parent == NONE {
                let root = self.alloc_node();
                self.node_mut(root).insert(0, median);
                self.link(root, 0, child);
                self.link(root, 1, right);
                self.root = root;
                self.height += 1;
                return pos;
            }
            let idx = self.node(child).parent_idx as usize;
            if self.node(parent).len() < CAPACITY {
                self.insert_edge(parent, idx, median, right);
                return pos;
            }
            let (middle, right_side, at) = splitpoint(idx);
            let (new_right, new_median) = self.split(parent, middle, true);
            let target = if right_side { new_right } else { parent };
            self.insert_edge(target, at, median, right);
            (right, median, child) = (new_right, new_median, parent);
        }
    }

    /// Removes the entry at `pos` without comparing keys. Returns it, and the
    /// leaf edge where the entries after it begin.
    fn remove_kv(&mut self, pos: Pos) -> ((K, V), (u32, u32)) {
        self.len -= 1;
        let (entry, edge) = if pos.height == 0 {
            self.remove_leaf_kv(pos.node, pos.idx as usize)
        } else {
            // Take the entry before instead, from the end of a leaf, and put
            // it in place of this one.
            let child = self.node(pos.node).edges[pos.idx as usize];
            let (leaf, idx) = self.last_leaf_edge(child, pos.height - 1);
            let (before, edge) = self.remove_leaf_kv(leaf, idx as usize - 1);
            // Rebalancing may have moved this entry down, but it still
            // follows the edge.
            let at = self.kv_after(edge);
            // SAFETY: the slots held an entry.
            let (key, value) = unsafe { (before.0.assume_init(), before.1.assume_init()) };
            let old = self.node_mut(at.node).replace(at.idx as usize, key, value);
            let edge = if at.height == 0 {
                (at.node, at.idx + 1)
            } else {
                (self.first_leaf(self.node(at.node).edges[at.idx as usize + 1], at.height - 1), 0)
            };
            return (old, edge);
        };
        // SAFETY: the slots held an entry.
        (unsafe { (entry.0.assume_init(), entry.1.assume_init()) }, edge)
    }

    /// Takes entry `i` out of a leaf and rebalances. The returned edge follows
    /// the place of the entry through merges and moves.
    fn remove_leaf_kv(&mut self, node: u32, i: usize) -> (Slot<K, V>, (u32, u32)) {
        let entry = self.node_mut(node).remove(i);
        let mut edge = (node, i as u32);
        if node == self.root || self.node(node).len() >= MIN_LEN {
            return (entry, edge);
        }
        let mut parent = self.refill(node, false, &mut edge);
        while parent != NONE {
            if parent == self.root {
                if self.node(parent).len() == 0 {
                    let child = self.node(parent).edges[0];
                    self.free_node(parent);
                    let at = self.node_mut(child);
                    at.parent = NONE;
                    at.parent_idx = 0;
                    self.root = child;
                    self.height -= 1;
                }
                break;
            }
            if self.node(parent).len() >= MIN_LEN {
                break;
            }
            parent = self.refill(parent, true, &mut edge);
        }
        (entry, edge)
    }

    /// Refills underfull `node` from a sibling. Merging with it returns the
    /// parent, which lost an entry; moving one entry over returns `NONE`.
    /// `edge`, if in `node`, follows its entries.
    fn refill(&mut self, node: u32, internal: bool, edge: &mut (u32, u32)) -> u32 {
        let parent = self.node(node).parent;
        let at = self.node(node).parent_idx as usize;
        let len = self.node(node).len();
        if at > 0 {
            let left = self.node(parent).edges[at - 1];
            let left_len = self.node(left).len();
            if left_len + 1 + len <= CAPACITY {
                if edge.0 == node {
                    *edge = (left, (left_len + 1) as u32 + edge.1);
                }
                self.merge(parent, at - 1, internal);
                return parent;
            }
            self.steal_left(parent, at, 1, internal);
            if edge.0 == node {
                edge.1 += 1;
            }
        } else {
            let right = self.node(parent).edges[1];
            if len + 1 + self.node(right).len() <= CAPACITY {
                self.merge(parent, 0, internal);
                return parent;
            }
            self.steal_right(parent, 0, internal);
        }
        NONE
    }

    /// Merges the children on both sides of entry `at` of `parent`, with
    /// that entry between them, into the left one.
    fn merge(&mut self, parent: u32, at: usize, internal: bool) {
        let (left, right) = (self.node(parent).edges[at], self.node(parent).edges[at + 1]);
        let left_len = self.node(left).len();
        let right_len = self.node(right).len();
        let p = self.node_mut(parent);
        let parent_len = p.len();
        let separator = p.remove(at);
        p.edges.copy_within(at + 2..parent_len + 1, at + 1);
        self.relink(parent, at + 1, parent_len - 1);
        self.put_kv(left, left_len, separator);
        self.move_kvs(right, 0, left, left_len + 1, right_len);
        if internal {
            self.move_edges(right, 0, left, left_len + 1, right_len + 1);
        }
        self.node_mut(left).len = (left_len + 1 + right_len) as u16;
        self.free_node(right);
    }

    /// Moves `count` entries into child `at` of `parent` from its left
    /// sibling, rotating them through the entry between the two.
    fn steal_left(&mut self, parent: u32, at: usize, count: usize, internal: bool) {
        let (left, node) = (self.node(parent).edges[at - 1], self.node(parent).edges[at]);
        let left_len = self.node(left).len();
        let n = self.node_mut(node);
        let len = n.len();
        slide(&mut n.keys, 0, count, len);
        slide(&mut n.vals, 0, count, len);
        if internal {
            n.edges.copy_within(0..len + 1, count);
        }
        self.move_kvs(left, left_len + 1 - count, node, 0, count - 1);
        let separator = self.take_kv(parent, at - 1);
        self.move_kvs(left, left_len - count, parent, at - 1, 1);
        self.put_kv(node, count - 1, separator);
        if internal {
            self.move_edges(left, left_len + 1 - count, node, 0, count);
            self.relink(node, count, len + count);
        }
        self.node_mut(left).len -= count as u16;
        self.node_mut(node).len += count as u16;
    }

    /// Moves one entry into child `at` of `parent` from its right sibling.
    fn steal_right(&mut self, parent: u32, at: usize, internal: bool) {
        let (node, right) = (self.node(parent).edges[at], self.node(parent).edges[at + 1]);
        let len = self.node(node).len();
        let right_len = self.node(right).len();
        let separator = self.take_kv(parent, at);
        self.put_kv(node, len, separator);
        self.move_kvs(right, 0, parent, at, 1);
        let r = self.node_mut(right);
        slide(&mut r.keys, 1, 0, right_len - 1);
        slide(&mut r.vals, 1, 0, right_len - 1);
        if internal {
            let child = r.edges[0];
            r.edges.copy_within(1..right_len + 1, 0);
            self.link(node, len + 1, child);
            self.relink(right, 0, right_len - 1);
        }
        self.node_mut(node).len += 1;
        self.node_mut(right).len -= 1;
    }

    /// Appends an entry after all others, for building a map from sorted
    /// entries. `leaf` is the last leaf, `NONE` at first. Until
    /// `fix_right_border` runs, nodes on the right border may be underfull.
    fn push_last(&mut self, leaf: &mut u32, key: K, value: V) {
        if *leaf == NONE {
            self.reserve_nodes(1);
            *leaf = self.alloc_node();
            self.root = *leaf;
            self.height = 0;
        }
        let entry = (MaybeUninit::new(key), MaybeUninit::new(value));
        if self.node(*leaf).len() < CAPACITY {
            let at = self.node(*leaf).len();
            self.node_mut(*leaf).insert(at, entry);
            self.len += 1;
            return;
        }
        // Push to the lowest ancestor with room, or to a new root, with a
        // new right edge of empty nodes down to a new last leaf.
        let mut open = self.node(*leaf).parent;
        let mut height = 1;
        while open != NONE && self.node(open).len() == CAPACITY {
            open = self.node(open).parent;
            height += 1;
        }
        self.reserve_nodes(height + if open == NONE { 1 } else { 0 });
        if open == NONE {
            open = self.alloc_node();
            let root = self.root;
            self.link(open, 0, root);
            self.root = open;
            self.height += 1;
        }
        let top = self.alloc_node();
        let mut bottom = top;
        for _ in 1..height {
            let child = self.alloc_node();
            self.link(bottom, 0, child);
            bottom = child;
        }
        *leaf = bottom;
        let at = self.node(open).len();
        self.node_mut(open).insert(at, entry);
        self.link(open, at + 1, top);
        self.len += 1;
    }

    /// Fills the underfull nodes that `push_last` leaves on the right border
    /// from their full left siblings.
    fn fix_right_border(&mut self) {
        let (mut node, mut height) = (self.root, self.height);
        while height > 0 {
            let at = self.node(node).len();
            let child = self.node(node).edges[at];
            let len = self.node(child).len();
            if len < MIN_LEN {
                self.steal_left(node, at, MIN_LEN - len, height > 1);
            }
            node = child;
            height -= 1;
        }
    }

    /// A map of entries in ascending order. Of equal keys, the last stays.
    fn from_sorted(entries: Vec<(K, V)>) -> Self where K: PartialEq {
        let mut map = Self::new();
        let mut leaf = NONE;
        let mut entries = entries.into_iter().peekable();
        while let Some(entry) = entries.next() {
            if entries.peek().is_some_and(|next| entry.0 == next.0) { continue; }
            map.push_last(&mut leaf, entry.0, entry.1);
        }
        map.fix_right_border();
        map
    }
}

/// Where to split a full node to insert at edge `i`: the entry that moves
/// up, whether the insertion goes to the new right node, and its edge there.
fn splitpoint(i: usize) -> (usize, bool, usize) {
    if i < B - 1 {
        (B - 2, false, i)
    } else if i == B - 1 {
        (B - 1, false, i)
    } else if i == B {
        (B - 1, true, 0)
    } else {
        (B, true, i - (B + 1))
    }
}

impl<K, V> BTreeMap<K, V> {
    pub fn get<Q: ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q> + Ord,
        Q: Ord,
    {
        let pos = self.search(key).ok()?;
        Some(self.node(pos.node).val(pos.idx as usize))
    }

    pub fn get_key_value<Q: ?Sized>(&self, key: &Q) -> Option<(&K, &V)>
    where K: Borrow<Q> + Ord, Q: Ord {
        let pos = self.search(key).ok()?;
        let node = self.node(pos.node);
        Some((node.key(pos.idx as usize), node.val(pos.idx as usize)))
    }

    pub fn get_mut<Q: ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q> + Ord,
        Q: Ord,
    {
        let pos = self.search(key).ok()?;
        Some(self.node_mut(pos.node).entry_mut(pos.idx as usize).1)
    }

    pub fn contains_key<Q: ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q> + Ord,
        Q: Ord,
    {
        self.search(key).is_ok()
    }
}

impl<K: Ord, V> BTreeMap<K, V> {
    /// Moves the source entries, replacing equal values but retaining our keys.
    pub fn append(&mut self, other: &mut Self) {
        if other.is_empty() { return; }
        if self.is_empty() { mem::swap(self, other); return; }
        for (key, value) in core::mem::take(other) { self.insert(key, value); }
    }

    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        match self.search(&key) {
            Ok(pos) => {
                // Keep the original key, including its identity and owned resources.
                let entry = self.node_mut(pos.node).entry_mut(pos.idx as usize);
                Some(core::mem::replace(entry.1, value))
            }
            Err(edge) => {
                self.insert_at(edge, key, value);
                None
            }
        }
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

/// Owns the entries of a span. Its nodes never drop entries themselves.
pub struct IntoIter<K, V> {
    nodes: Nodes<K, V>,
    span: Span,
    len: usize,
    marker: PhantomData<(K, V)>,
}

impl<K, V> IntoIter<K, V> {
    fn take(&mut self, first: bool) -> Option<(K, V)> {
        // SAFETY: the span is of the nodes' entries, whose links stay.
        let pos = unsafe { self.span.take(self.nodes.as_ptr(), first)? };
        self.len -= 1;
        let node = self.node_entry(pos);
        // SAFETY: the entry was in the span, which it has left, so it is read once.
        Some(unsafe { (node.0.assume_init_read(), node.1.assume_init_read()) })
    }

    fn node_entry(&self, pos: Pos) -> (&MaybeUninit<K>, &MaybeUninit<V>) {
        // SAFETY: positions name these nodes.
        let node = unsafe { &*self.nodes.as_ptr().add(pos.node as usize) };
        (&node.keys[pos.idx as usize], &node.vals[pos.idx as usize])
    }
}

// SAFETY: dropping the iterator drops the remaining keys and values, and uses
// nothing else of theirs.
unsafe impl<#[may_dangle] K, #[may_dangle] V> Drop for IntoIter<K, V> {
    fn drop(&mut self) {
        /// Drops the rest if dropping one entry unwinds.
        struct Rest<'a, K, V>(&'a mut IntoIter<K, V>);
        impl<K, V> Drop for Rest<'_, K, V> {
            fn drop(&mut self) {
                while let Some(entry) = self.0.take(true) { drop(entry); }
            }
        }
        while let Some(entry) = self.take(true) {
            let rest = Rest(self);
            drop(entry);
            mem::forget(rest);
        }
    }
}

impl<K, V> IntoIterator for BTreeMap<K, V> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V>;
    fn into_iter(self) -> Self::IntoIter {
        let mut map = self;
        map.take_all()
    }
}

impl<K, V> Iterator for IntoIter<K, V> {
    type Item = (K, V);
    fn next(&mut self) -> Option<Self::Item> { self.take(true) }
    fn size_hint(&self) -> (usize, Option<usize>) { (self.len, Some(self.len)) }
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
        let pos = self.end_pos(first);
        if pos.is_none() { return None; }
        let node = self.node(pos.node);
        Some((node.key(pos.idx as usize), node.val(pos.idx as usize)))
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
        // Compare only to find the split, then move whichever side is
        // smaller. In particular, taking a few expired timers need not move
        // all the future timers.
        let split = self.lower_bound(|stored| {
            let stored: &Q = stored.borrow();
            stored >= key
        });
        if split.is_none() { return Self::new(); }
        let mut lower = Span { front: self.end_pos(true), back: self.end_pos(false) };
        let mut upper = Span { front: split, back: lower.back };
        let (mut lower_len, mut upper_len) = (0, 0);
        let move_lower = loop {
            // SAFETY: both spans are of this map's entries.
            unsafe {
                if lower.take(self.nodes.as_ptr(), true) == Some(split) { break true; }
                lower_len += 1;
                if upper.take(self.nodes.as_ptr(), true).is_none() { break false; }
                upper_len += 1;
            }
        };
        if move_lower {
            let mut moved = Self::new();
            let mut leaf = NONE;
            for _ in 0..lower_len {
                let (key, value) = self.pop_first().unwrap();
                moved.push_last(&mut leaf, key, value);
            }
            moved.fix_right_border();
            core::mem::replace(self, moved)
        } else {
            let mut entries = Vec::new();
            for _ in 0..upper_len {
                entries.push(self.pop_last().unwrap());
            }
            entries.reverse();
            let mut moved = Self::new();
            let mut leaf = NONE;
            for (key, value) in entries { moved.push_last(&mut leaf, key, value); }
            moved.fix_right_border();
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

        let start = range.start_bound();
        let next = self.lower_bound(|key| match start {
            Included(start) => key.cmp(start) != Ordering::Less,
            Excluded(start) => key.cmp(start) == Ordering::Greater,
            Unbounded => true,
        });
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
        if self.len == 0 {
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
        // The first entry within the start, and the last within the end.
        let front = self.lower_bound(|key| {
            let key: &Q = key.borrow();
            match start { Included(bound) => key >= bound, Excluded(bound) => key > bound, Unbounded => true }
        });
        let back = self.upper_bound(|key| {
            let key: &Q = key.borrow();
            match end { Included(bound) => key <= bound, Excluded(bound) => key < bound, Unbounded => true }
        });
        // Without a key between the bounds, they are the wrong way round.
        if front.is_none() || back.is_none() || self.next_kv(back) == front {
            return Span::EMPTY;
        }
        Span { front, back }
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
        let pos = self.search(key).ok()?;
        Some(self.remove_kv(pos).0)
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

/// A vacant or occupied slot held under the map's exclusive borrow.
pub enum Entry<'a, K, V> {
    Vacant(VacantEntry<'a, K, V>),
    Occupied(OccupiedEntry<'a, K, V>),
}
pub struct VacantEntry<'a, K, V> {
    map: &'a mut BTreeMap<K, V>,
    key: K,
    /// The leaf edge where the key goes.
    edge: (u32, u32),
}
pub struct OccupiedEntry<'a, K, V> { map: &'a mut BTreeMap<K, V>, pos: Pos }

impl<K: Ord, V> BTreeMap<K, V> {
    pub(super) fn replace_key(&mut self, key: K, value: V) -> Option<K> {
        match self.search(&key) {
            Ok(pos) => {
                let entry = self.node_mut(pos.node).entry_mut(pos.idx as usize);
                Some(core::mem::replace(entry.0, key))
            }
            Err(edge) => {
                self.insert_at(edge, key, value);
                None
            }
        }
    }

    pub fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        match self.search(&key) {
            Ok(pos) => Entry::Occupied(OccupiedEntry { map: self, pos }),
            Err(edge) => Entry::Vacant(VacantEntry { map: self, key, edge }),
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
        let pos = self.end_pos(first);
        if pos.is_none() {
            None
        } else {
            Some(OccupiedEntry { map: self, pos })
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
        let pos = self.map.insert_at(self.edge, self.key, value);
        OccupiedEntry { map: self.map, pos }
    }
}
impl<'a, K: Ord, V> OccupiedEntry<'a, K, V> {
    pub fn remove(self) -> V { self.remove_entry().1 }
    pub fn remove_entry(self) -> (K, V) {
        self.map.remove_kv(self.pos).0
    }
    pub fn key(&self) -> &K { self.map.node(self.pos.node).key(self.pos.idx as usize) }
    pub fn get(&self) -> &V { self.map.node(self.pos.node).val(self.pos.idx as usize) }
    pub fn get_mut(&mut self) -> &mut V { self.map.node_mut(self.pos.node).entry_mut(self.pos.idx as usize).1 }
    pub fn into_mut(self) -> &'a mut V { self.map.node_mut(self.pos.node).entry_mut(self.pos.idx as usize).1 }
    pub fn insert(&mut self, value: V) -> V {
        core::mem::replace(self.get_mut(), value)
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
        Iter { walk: Walk::new(&self.nodes, self.span), remaining: self.len }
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
        fn visit(map: &BTreeMap<i32, i32>, node: u32, height: u32, parent: u32, at: usize, lower: Option<i32>, upper: Option<i32>, seen: &mut [bool]) -> usize {
            assert!(!seen[node as usize], "tree link repeats node {node}");
            seen[node as usize] = true;
            let n = map.node(node);
            assert_eq!(n.parent, parent);
            if parent == NONE {
                assert!(height == 0 || n.len() > 0, "empty internal root");
            } else {
                assert_eq!(n.parent_idx as usize, at);
                assert!(n.len() >= MIN_LEN, "underfull node {node}");
            }
            assert!(n.len() <= CAPACITY);
            let mut count = n.len();
            for i in 0..=n.len() {
                let low = if i == 0 { lower } else { Some(*n.key(i - 1)) };
                let high = if i == n.len() { upper } else { Some(*n.key(i)) };
                if let (Some(low), Some(high)) = (low, high) { assert!(low < high); }
                if height > 0 {
                    count += visit(map, n.edges[i], height - 1, node, i, low, high, seen);
                }
            }
            count
        }
        let mut seen = vec![false; map.nodes.header().count as usize];
        if map.root == NONE {
            assert_eq!(map.len(), 0);
        } else {
            assert_eq!(visit(map, map.root, map.height, NONE, 0, None, None, &mut seen), map.len());
        }
        let (mut free, mut free_len) = (map.nodes.header().free, 0);
        while free != NONE {
            assert!(!seen[free as usize], "free list repeats node {free}");
            seen[free as usize] = true;
            free_len += 1;
            free = map.node(free).parent;
        }
        assert_eq!(free_len, map.nodes.header().free_len);
        assert!(seen.iter().all(|&reachable| reachable));
    }

    #[test]
    fn mixed_removal_entry_and_reuse_preserve_tree_invariants() {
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
        let slots = map.nodes.header().count;
        for key in 0..257 { assert_eq!(map.remove(&key), reference.remove(&key)); validate(&map); }
        assert!(map.is_empty());
        for key in 0..128 { map.insert(key, key); validate(&map); }
        assert!(map.nodes.header().count <= slots, "insertion must reuse free nodes");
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

    #[test]
    fn bulk_building_splitting_and_appending_preserve_tree_invariants() {
        let mut state = 5u32;
        for size in [0, 1, 5, 11, 12, 66, 67, 143, 144, 1000, 4321] {
            let mut keys: Vec<i32> = (0..size).map(|_| { state = state.wrapping_mul(1664525).wrapping_add(1013904223); (state >> 8) as i32 % 5000 }).collect();
            let map: BTreeMap<i32, i32> = keys.iter().map(|&key| (key, key * 2)).collect();
            validate(&map);
            keys.sort();
            keys.dedup();
            assert_eq!(map.keys().copied().collect::<Vec<_>>(), keys);
            let copy = map.clone();
            validate(&copy);
            assert!(copy == map);
            for split in [-1, 0, 7, 2500, 4999, 5000] {
                let mut lower = map.clone();
                let upper = lower.split_off(&split);
                validate(&lower);
                validate(&upper);
                assert!(lower.keys().all(|&key| key < split) && upper.keys().all(|&key| key >= split));
                assert_eq!(lower.len() + upper.len(), map.len());
                let mut joined = upper.clone();
                let mut rest = lower;
                joined.append(&mut rest);
                validate(&joined);
                assert!(rest.is_empty() && joined == map);
            }
            let mut reverse = map.clone();
            let mut sorted = keys.clone();
            while let Some((key, _)) = reverse.pop_last() {
                assert_eq!(Some(key), sorted.pop());
                validate(&reverse);
            }
        }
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

/// An iterator that removes entries accepted by the predicate as it advances.
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct ExtractIf<'a, K, V, R, F> {
    pred: F,
    inner: ExtractIfInner<'a, K, V, R>,
}

pub(super) struct ExtractIfInner<'a, K, V, R> {
    map: &'a mut BTreeMap<K, V>,
    range: R,
    next: Pos,
}

impl<K, V, R> ExtractIfInner<'_, K, V, R> {
    pub(super) fn peek(&self) -> Option<(&K, &V)> {
        if self.next.is_none() {
            return None;
        }
        let node = self.map.node(self.next.node);
        Some((node.key(self.next.idx as usize), node.val(self.next.idx as usize)))
    }

    pub(super) fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.map.len()))
    }

    pub(super) fn next<F>(&mut self, pred: &mut F) -> Option<(K, V)>
    where K: PartialOrd, R: core::ops::RangeBounds<K>, F: FnMut(&K, &mut V) -> bool {
        use core::ops::Bound::{Excluded, Included, Unbounded};

        while !self.next.is_none() {
            // If the predicate unwinds, the current entry stays in the map
            // and the iterator cannot call the predicate a second time.
            let pos = core::mem::replace(&mut self.next, Pos::NONE);
            let (key, value) = self.map.node_mut(pos.node).entry_mut(pos.idx as usize);
            match self.range.end_bound() {
                Included(end) if (*key).le(end) => {},
                Excluded(end) if (*key).lt(end) => {},
                Unbounded => {},
                _ => return None,
            }
            if pred(key, value) {
                let (entry, edge) = self.map.remove_kv(pos);
                self.next = self.map.kv_after(edge);
                return Some(entry);
            }
            self.next = self.map.next_kv(pos);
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
