//! An ordered map with logarithmic lookup, insertion and removal.
//!
//! The public subset follows `BTreeMap`, and so does the storage: a B-tree
//! whose nodes hold up to 11 keys and values in inline arrays, which lookups
//! scan in order. An internal node also holds up to 12 child edges. All leaves
//! are at the same depth, and every node but the root holds at least 5
//! entries. Insertion splits a full node in two; removal merges an underfull
//! node with a sibling, or moves one entry over from it.
//!
//! Every node is an allocation of its own, so a map of up to 11 entries is one
//! leaf. A parent points at its children, and a child at its parent, where it
//! also knows its edge, so iterators step from entry to entry without a stack.
//! Code here reaches nodes through raw pointers alone and borrows single
//! entries, so a borrowed entry never conflicts with the links beside it.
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
use core::ptr;

// Literals, since array lengths here cannot refer to computed constants.
const B: usize = 6;
/// The most entries a node holds: `2 * B - 1`.
const CAPACITY: usize = 11;
/// The most edges an internal node holds.
const EDGES: usize = 12;
/// The fewest entries a node other than the root holds: `B - 1`.
const MIN_LEN: usize = 5;

/// A leaf, and the first part of an internal node. What a lookup reads first
/// comes first, next to the first keys.
#[repr(C)]
struct Leaf<K, V> {
    /// The parent, or null at the root.
    parent: Node<K, V>,
    /// This node's edge in its parent.
    parent_idx: u16,
    /// The number of entries, which fill the front of `keys` and `vals`.
    len: u16,
    keys: [MaybeUninit<K>; CAPACITY],
    vals: [MaybeUninit<V>; CAPACITY],
}

#[repr(C)]
struct Internal<K, V> {
    leaf: Leaf<K, V>,
    /// The children: one more than there are entries.
    edges: [MaybeUninit<Node<K, V>>; EDGES],
}

/// A pointer to a node, or null. Whoever follows it must know that it names a
/// node of a map that is alive, and that nothing else changes that node.
struct Node<K, V>(*const Leaf<K, V>);

// SAFETY: this is an address. The types that follow it say whether they own
// or borrow the entries.
unsafe impl<K, V> Send for Node<K, V> {}
// SAFETY: as above.
unsafe impl<K, V> Sync for Node<K, V> {}

impl<K, V> Clone for Node<K, V> {
    fn clone(&self) -> Self { *self }
}
impl<K, V> Copy for Node<K, V> {}
impl<K, V> PartialEq for Node<K, V> {
    fn eq(&self, other: &Self) -> bool { self.0 == other.0 }
}

/// Allocates a node of type `T`, which starts with its leaf part, and makes
/// that part an empty root.
fn allocate<K, V, T>() -> Node<K, V> {
    let layout = Layout::new::<T>();
    // SAFETY: a node holds its length at least, so the layout is not empty.
    let node = unsafe { alloc::alloc(layout) } as *mut Leaf<K, V>;
    if node.is_null() {
        alloc::handle_alloc_error(layout);
    }
    // SAFETY: the block has room for a node. Its entries and edges may stay
    // uninitialized.
    unsafe {
        (&raw mut (*node).parent).write(Node::NULL);
        (&raw mut (*node).parent_idx).write(0);
        (&raw mut (*node).len).write(0);
    }
    Node(node)
}

// Each function that reads or writes a node needs it to be alive, as `Node`
// says, and an index within the part of the array that the call is about.
impl<K, V> Node<K, V> {
    const NULL: Self = Node(ptr::null());

    fn is_null(self) -> bool {
        self.0.is_null()
    }

    fn leaf() -> Self {
        allocate::<K, V, Leaf<K, V>>()
    }

    fn internal() -> Self {
        allocate::<K, V, Internal<K, V>>()
    }

    /// Frees the node, whose entries have been moved or dropped. Its parent
    /// and children must not name it any more.
    unsafe fn free(self, height: u32) {
        let layout = if height == 0 { Layout::new::<Leaf<K, V>>() } else { Layout::new::<Internal<K, V>>() };
        // SAFETY: `leaf` and `internal` allocate with these layouts.
        unsafe { alloc::dealloc(self.0 as *mut u8, layout) };
    }

    unsafe fn len(self) -> usize {
        // SAFETY: as the caller guarantees.
        unsafe { (*self.0).len as usize }
    }

    unsafe fn set_len(self, len: usize) {
        // SAFETY: as the caller guarantees.
        unsafe { (*(self.0 as *mut Leaf<K, V>)).len = len as u16 };
    }

    unsafe fn parent(self) -> Self {
        // SAFETY: as the caller guarantees.
        unsafe { (*self.0).parent }
    }

    unsafe fn parent_idx(self) -> usize {
        // SAFETY: as the caller guarantees.
        unsafe { (*self.0).parent_idx as usize }
    }

    unsafe fn key(self, i: usize) -> *mut K {
        // SAFETY: as the caller guarantees.
        unsafe { (&raw const (*self.0).keys).cast::<K>().add(i) as *mut K }
    }

    unsafe fn val(self, i: usize) -> *mut V {
        // SAFETY: as the caller guarantees.
        unsafe { (&raw const (*self.0).vals).cast::<V>().add(i) as *mut V }
    }

    /// Edge `i` of an internal node.
    unsafe fn edge(self, i: usize) -> *mut Self {
        // SAFETY: as the caller guarantees.
        unsafe { (&raw const (*(self.0 as *const Internal<K, V>)).edges).cast::<Self>().add(i) as *mut Self }
    }

    unsafe fn child(self, i: usize) -> Self {
        // SAFETY: as the caller guarantees.
        unsafe { *self.edge(i) }
    }

    /// Makes `child` edge `i` of this node.
    unsafe fn link(self, i: usize, child: Self) {
        // SAFETY: as the caller guarantees.
        unsafe {
            self.edge(i).write(child);
            let child = child.0 as *mut Leaf<K, V>;
            (*child).parent = self;
            (*child).parent_idx = i as u16;
        }
    }

    /// Points the children on edges `from..=to` back at their places here.
    unsafe fn relink(self, from: usize, to: usize) {
        for i in from..=to {
            // SAFETY: as the caller guarantees.
            unsafe { self.link(i, self.child(i)) };
        }
    }

    /// Writes an entry to slot `i`, which holds none.
    unsafe fn write(self, i: usize, key: K, value: V) {
        // SAFETY: as the caller guarantees.
        unsafe {
            self.key(i).write(key);
            self.val(i).write(value);
        }
    }

    /// Moves the entry of slot `i` out.
    unsafe fn read(self, i: usize) -> (K, V) {
        // SAFETY: as the caller guarantees.
        unsafe { (self.key(i).read(), self.val(i).read()) }
    }

    /// Puts an entry at `i`, moving the ones after it right. The node has room.
    unsafe fn insert(self, i: usize, key: K, value: V) {
        // SAFETY: as the caller guarantees.
        unsafe {
            let len = self.len();
            slide(self.key(0), i, i + 1, len - i);
            slide(self.val(0), i, i + 1, len - i);
            self.write(i, key, value);
            self.set_len(len + 1);
        }
    }

    /// Takes the entry at `i` out, moving the ones after it left.
    unsafe fn remove(self, i: usize) -> (K, V) {
        // SAFETY: as the caller guarantees.
        unsafe {
            let len = self.len();
            let entry = self.read(i);
            slide(self.key(0), i + 1, i, len - i - 1);
            slide(self.val(0), i + 1, i, len - i - 1);
            self.set_len(len - 1);
            entry
        }
    }

    /// Puts an entry at `i` of an internal node, with `edge` after it.
    unsafe fn insert_edge(self, i: usize, (key, value): (K, V), edge: Self) {
        // SAFETY: as the caller guarantees.
        unsafe {
            let len = self.len();
            self.insert(i, key, value);
            slide(self.edge(0), i + 1, i + 2, len - i);
            self.link(i + 1, edge);
            self.relink(i + 2, len + 1);
        }
    }

    /// Moves `count` entries from slot `i` to slot `j` of another node.
    unsafe fn move_entries(self, i: usize, to: Self, j: usize, count: usize) {
        // SAFETY: as the caller guarantees.
        unsafe {
            ptr::copy_nonoverlapping(self.key(0).add(i), to.key(0).add(j), count);
            ptr::copy_nonoverlapping(self.val(0).add(i), to.val(0).add(j), count);
        }
    }

    /// Moves `count` edges from edge `i` to edge `j` of another node.
    unsafe fn move_edges(self, i: usize, to: Self, j: usize, count: usize) {
        for k in 0..count {
            // SAFETY: as the caller guarantees.
            unsafe { to.link(j + k, self.child(i + k)) };
        }
    }

    /// Moves the entries after `middle`, and the edges after it, to the empty
    /// node `right`, and takes entry `middle` out.
    unsafe fn split(self, middle: usize, right: Self, internal: bool) -> (K, V) {
        // SAFETY: as the caller guarantees.
        unsafe {
            let count = self.len() - middle - 1;
            self.move_entries(middle + 1, right, 0, count);
            if internal {
                self.move_edges(middle + 1, right, 0, count + 1);
            }
            right.set_len(count);
            self.set_len(middle);
            self.read(middle)
        }
    }
}

/// Moves `count` slots from `src` to `dst`; the ranges may overlap, and both
/// lie within the array at `base`. A loop, not `ptr::copy`, since the counts
/// are too small to pay for a call.
unsafe fn slide<T>(base: *mut T, src: usize, dst: usize, count: usize) {
    // SAFETY: as the caller guarantees. Copying from the end when moving
    // right, and from the start when moving left, reads each slot before it is
    // overwritten.
    unsafe {
        if dst > src {
            let mut i = count;
            while i > 0 {
                i -= 1;
                base.add(dst + i).write(base.add(src + i).read());
            }
        } else {
            let mut i = 0;
            while i < count {
                base.add(dst + i).write(base.add(src + i).read());
                i += 1;
            }
        }
    }
}

/// The nodes that a change is about to use, allocated ahead: a leaf and then
/// internal nodes, each naming the next as its parent.
struct Spare<K, V> {
    next: Node<K, V>,
    leaf: bool,
}

impl<K, V> Spare<K, V> {
    /// Allocates a leaf and `internal` internal nodes.
    fn new(internal: usize) -> Self {
        let mut spare = Spare { next: Node::NULL, leaf: false };
        for _ in 0..internal {
            spare.push(Node::internal());
        }
        spare.push(Node::leaf());
        spare.leaf = true;
        spare
    }

    fn push(&mut self, node: Node<K, V>) {
        // SAFETY: the node is new.
        unsafe { (*(node.0 as *mut Leaf<K, V>)).parent = self.next };
        self.next = node;
    }

    fn take(&mut self) -> Node<K, V> {
        let node = self.next;
        assert!(!node.is_null());
        // SAFETY: spare nodes are alive and belong to nobody else.
        unsafe {
            self.next = node.parent();
            (*(node.0 as *mut Leaf<K, V>)).parent = Node::NULL;
        }
        self.leaf = false;
        node
    }
}

// SAFETY: this frees memory, and uses no key or value.
unsafe impl<#[may_dangle] K, #[may_dangle] V> Drop for Spare<K, V> {
    /// Frees what an allocation that unwinds leaves behind.
    fn drop(&mut self) {
        while !self.next.is_null() {
            let height = if self.leaf { 0 } else { 1 };
            let node = self.take();
            // SAFETY: the node holds no entries, and nothing names it.
            unsafe { node.free(height) };
        }
    }
}

/// The entry `idx` of `node`, which is `height` levels above the leaves. Or
/// the edge before that entry. The fields hold an entry's place in a map, and
/// as `Node`, must not outlive it.
struct Pos<K, V> {
    node: Node<K, V>,
    idx: u32,
    height: u32,
}

impl<K, V> Clone for Pos<K, V> {
    fn clone(&self) -> Self { *self }
}
impl<K, V> Copy for Pos<K, V> {}
impl<K, V> PartialEq for Pos<K, V> {
    fn eq(&self, other: &Self) -> bool { self.node == other.node && self.idx == other.idx }
}

// Navigation, shared by the map and its iterators. It reads node links and
// lengths only, never entries, so it may run while entries are borrowed. Every
// function needs a position in a tree that is alive.
impl<K, V> Pos<K, V> {
    /// No entry.
    const NONE: Self = Pos { node: Node::NULL, idx: 0, height: 0 };

    fn new(node: Node<K, V>, idx: usize, height: u32) -> Self {
        Pos { node, idx: idx as u32, height }
    }

    fn is_none(self) -> bool {
        self.node.is_null()
    }

    unsafe fn key(self) -> *mut K {
        // SAFETY: as the caller guarantees.
        unsafe { self.node.key(self.idx as usize) }
    }

    unsafe fn val(self) -> *mut V {
        // SAFETY: as the caller guarantees.
        unsafe { self.node.val(self.idx as usize) }
    }

    /// The first leaf edge below this edge.
    unsafe fn first_leaf_edge(self) -> Self {
        let Pos { mut node, mut idx, mut height } = self;
        while height > 0 {
            // SAFETY: as the caller guarantees.
            node = unsafe { node.child(idx as usize) };
            idx = 0;
            height -= 1;
        }
        Pos { node, idx, height }
    }

    /// The last leaf edge below this edge.
    unsafe fn last_leaf_edge(self) -> Self {
        let Pos { mut node, mut idx, mut height } = self;
        while height > 0 {
            // SAFETY: as the caller guarantees.
            unsafe {
                node = node.child(idx as usize);
                idx = node.len() as u32;
            }
            height -= 1;
        }
        Pos { node, idx, height }
    }

    /// The first entry after this edge, if any.
    unsafe fn entry_after(self) -> Self {
        let Pos { mut node, mut idx, mut height } = self;
        // SAFETY: as the caller guarantees.
        unsafe {
            while idx as usize >= node.len() {
                let parent = node.parent();
                if parent.is_null() {
                    return Pos::NONE;
                }
                idx = node.parent_idx() as u32;
                node = parent;
                height += 1;
            }
        }
        Pos { node, idx, height }
    }

    /// The last entry before this edge, if any.
    unsafe fn entry_before(self) -> Self {
        let Pos { mut node, mut idx, mut height } = self;
        // SAFETY: as the caller guarantees.
        unsafe {
            while idx == 0 {
                let parent = node.parent();
                if parent.is_null() {
                    return Pos::NONE;
                }
                idx = node.parent_idx() as u32;
                node = parent;
                height += 1;
            }
        }
        Pos { node, idx: idx - 1, height }
    }

    /// The leaf edge after this entry.
    unsafe fn leaf_edge_after(self) -> Self {
        let edge = Pos { node: self.node, idx: self.idx + 1, height: self.height };
        // SAFETY: as the caller guarantees.
        unsafe { edge.first_leaf_edge() }
    }

    /// The leaf edge before this entry.
    unsafe fn leaf_edge_before(self) -> Self {
        // SAFETY: as the caller guarantees.
        unsafe { self.last_leaf_edge() }
    }
}

/// The entries between two edges. The front is a leaf edge. The back may lie
/// above the leaves, and stands for the last leaf edge below it, so that
/// walking from the front alone never looks for the back.
struct Span<K, V> {
    front: Pos<K, V>,
    back: Pos<K, V>,
}

impl<K, V> Clone for Span<K, V> {
    fn clone(&self) -> Self { *self }
}
impl<K, V> Copy for Span<K, V> {}

// Each function needs a span of a tree that is alive, with entries left.
impl<K, V> Span<K, V> {
    const EMPTY: Self = Span { front: Pos::NONE, back: Pos::NONE };

    /// Takes the first entry.
    unsafe fn first(&mut self) -> Pos<K, V> {
        // SAFETY: as the caller guarantees.
        unsafe {
            let Pos { mut node, mut idx, mut height } = self.front;
            while idx as usize >= node.len() {
                idx = node.parent_idx() as u32;
                node = node.parent();
                height += 1;
            }
            let pos = Pos { node, idx, height };
            self.front = pos.leaf_edge_after();
            pos
        }
    }

    /// Takes the last entry.
    unsafe fn last(&mut self) -> Pos<K, V> {
        // SAFETY: as the caller guarantees.
        unsafe {
            let Pos { mut node, mut idx, mut height } = self.back.last_leaf_edge();
            while idx == 0 {
                idx = node.parent_idx() as u32;
                node = node.parent();
                height += 1;
            }
            let pos = Pos { node, idx: idx - 1, height };
            self.back = pos.leaf_edge_before();
            pos
        }
    }
}

pub struct BTreeMap<K, V> {
    /// The root node, or null before the first insertion.
    root: Node<K, V>,
    /// The number of levels above the leaves at the root.
    height: u32,
    len: usize,
    /// The map owns the keys and values in its nodes.
    marker: PhantomData<(K, V)>,
}

/// Frees the nodes of a tree without dropping its entries.
unsafe fn free_tree<K, V>(node: Node<K, V>, height: u32) {
    // SAFETY: the caller owns the tree, and no entry needs dropping.
    unsafe {
        if height > 0 {
            for i in 0..=node.len() {
                free_tree(node.child(i), height - 1);
            }
        }
        node.free(height);
    }
}

/// Drops the `len` entries from leaf edge `front` to the end of a tree, and
/// frees the nodes on the way and those above. Nodes before `front` must be
/// gone already.
unsafe fn drop_tree<K, V>(mut front: Pos<K, V>, mut len: usize) {
    /// Drops the value and then the rest if dropping an entry unwinds.
    struct Rest<K, V> { value: *mut V, front: Pos<K, V>, len: usize }
    impl<K, V> Drop for Rest<K, V> {
        fn drop(&mut self) {
            // SAFETY: nothing else drops these once an entry has unwound.
            unsafe {
                if !self.value.is_null() {
                    ptr::drop_in_place(self.value);
                }
                drop_tree(self.front, self.len);
            }
        }
    }
    // SAFETY: the caller owns the entries and the nodes.
    unsafe {
        while len > 0 {
            len -= 1;
            let pos = free_to_entry(&mut front);
            let mut rest = Rest { value: pos.val(), front, len };
            ptr::drop_in_place(pos.key());
            rest.value = ptr::null_mut();
            ptr::drop_in_place(pos.val());
            mem::forget(rest);
        }
        free_up(front.node);
    }
}

/// Frees a leaf and every node above it.
unsafe fn free_up<K, V>(mut node: Node<K, V>) {
    let mut height = 0;
    while !node.is_null() {
        // SAFETY: the caller owns these nodes, which hold no entries any more.
        unsafe {
            let parent = node.parent();
            node.free(height);
            node = parent;
        }
        height += 1;
    }
}

/// Takes the entry after leaf edge `front`, which must exist, and frees the
/// nodes that end before it.
unsafe fn free_to_entry<K, V>(front: &mut Pos<K, V>) -> Pos<K, V> {
    let Pos { mut node, mut idx, mut height } = *front;
    // SAFETY: the caller owns the nodes. One that ends before the entry is
    // not needed any more.
    unsafe {
        while idx as usize >= node.len() {
            let parent = node.parent();
            idx = node.parent_idx() as u32;
            node.free(height);
            node = parent;
            height += 1;
        }
        let pos = Pos { node, idx, height };
        *front = pos.leaf_edge_after();
        pos
    }
}

/// Takes the entry before leaf edge `back`, which must exist, and frees the
/// nodes that begin after it.
unsafe fn free_back_to_entry<K, V>(back: &mut Pos<K, V>) -> Pos<K, V> {
    // SAFETY: as for `free_to_entry`.
    unsafe {
        let Pos { mut node, mut idx, mut height } = back.last_leaf_edge();
        while idx == 0 {
            let parent = node.parent();
            idx = node.parent_idx() as u32;
            node.free(height);
            node = parent;
            height += 1;
        }
        let pos = Pos { node, idx: idx - 1, height };
        *back = pos.leaf_edge_before();
        pos
    }
}

// SAFETY: dropping the map drops its keys and values, and uses nothing else
// of theirs.
unsafe impl<#[may_dangle] K, #[may_dangle] V> Drop for BTreeMap<K, V> {
    fn drop(&mut self) {
        if self.root.is_null() {
            return;
        }
        // SAFETY: the map owns its tree, and is not used again.
        unsafe {
            if mem::needs_drop::<(K, V)>() {
                drop_tree(self.span().front, self.len);
            } else {
                free_tree(self.root, self.height);
            }
        }
    }
}

impl<K: Clone, V: Clone> Clone for BTreeMap<K, V> {
    /// Clones each key and then its value, in key order, as Rust's map does.
    fn clone(&self) -> Self {
        if self.len == 0 {
            return Self::new();
        }
        // SAFETY: the map has a root.
        unsafe { clone_tree(self.root, self.height) }
    }
}

/// A map with clones of the entries in and below `node`. The map owns what is
/// there so far whenever a clone may unwind.
unsafe fn clone_tree<K: Clone, V: Clone>(node: Node<K, V>, height: u32) -> BTreeMap<K, V> {
    // SAFETY: the caller borrows the tree, and the new nodes mirror it.
    unsafe {
        let len = node.len();
        if height == 0 {
            let root = Node::leaf();
            let mut map = BTreeMap { root, height, len: 0, marker: PhantomData };
            while map.len < len {
                let i = map.len;
                let key = (*node.key(i)).clone();
                let value = (*node.val(i)).clone();
                root.write(i, key, value);
                root.set_len(i + 1);
                map.len = i + 1;
            }
            return map;
        }
        let mut map = clone_tree(node.child(0), height - 1);
        let root = Node::internal();
        root.link(0, map.root);
        (map.root, map.height) = (root, height);
        for i in 0..len {
            let key = (*node.key(i)).clone();
            let value = (*node.val(i)).clone();
            let below = clone_tree(node.child(i + 1), height - 1);
            root.write(i, key, value);
            root.link(i + 1, below.root);
            root.set_len(i + 1);
            map.len += 1 + below.len;
            mem::forget(below);
        }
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
        Self { root: Node::NULL, height: 0, len: 0, marker: PhantomData }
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
        Iter { span: self.span(), remaining: self.len, marker: PhantomData }
    }

    /// All entries.
    fn span(&self) -> Span<K, V> {
        if self.root.is_null() {
            return Span::EMPTY;
        }
        // SAFETY: the map has a root.
        unsafe {
            Span {
                front: Pos::new(self.root, 0, self.height).first_leaf_edge(),
                back: Pos::new(self.root, self.root.len(), self.height),
            }
        }
    }

    /// The first entry or the last, if any.
    fn end_pos(&self, first: bool) -> Pos<K, V> {
        if self.len == 0 {
            return Pos::NONE;
        }
        let mut span = self.span();
        // SAFETY: the span is of this map's entries, and there are some.
        unsafe { if first { span.first() } else { span.last() } }
    }

    /// The entry with `key`, or the leaf edge where it would go.
    fn search<Q: ?Sized>(&self, key: &Q) -> Result<Pos<K, V>, Pos<K, V>>
    where K: Borrow<Q>, Q: Ord {
        let mut node = self.root;
        let mut height = self.height;
        if node.is_null() {
            return Err(Pos::NONE);
        }
        // SAFETY: links in the map name its nodes, whose first `len` keys are
        // initialized.
        unsafe {
            loop {
                let len = node.len();
                let mut i = 0;
                while i < len {
                    match key.cmp((*node.key(i)).borrow()) {
                        Ordering::Greater => i += 1,
                        Ordering::Equal => return Ok(Pos::new(node, i, height)),
                        Ordering::Less => break,
                    }
                }
                if height == 0 {
                    return Err(Pos::new(node, i, 0));
                }
                node = node.child(i);
                height -= 1;
            }
        }
    }

    /// The entries from the first whose key `above` accepts to the last whose
    /// key `below` accepts. `above` must accept every key after one it
    /// accepts, and `below` every key before one it accepts. If they do not,
    /// the span is of other entries, but still begins before it ends.
    fn span_between<F: FnMut(&K) -> bool, G: FnMut(&K) -> bool>(&self, mut above: F, mut below: G) -> Span<K, V> {
        if self.len == 0 {
            return Span::EMPTY;
        }
        let (mut node, mut height) = (self.root, self.height);
        // SAFETY: links in the map name its nodes, whose first `len` keys are
        // initialized.
        unsafe {
            loop {
                let len = node.len();
                let mut start = 0;
                while start < len && !above(&*node.key(start)) {
                    start += 1;
                }
                let mut end = start;
                while end < len && below(&*node.key(end)) {
                    end += 1;
                }
                let (mut front, mut back) = (Pos::new(node, start, height), Pos::new(node, end, height));
                if height == 0 {
                    return Span { front, back };
                }
                if start == end {
                    node = node.child(start);
                    height -= 1;
                    continue;
                }
                // The ends part here, so they go down apart.
                while front.height > 0 {
                    let node = front.node.child(front.idx as usize);
                    let mut i = 0;
                    while i < node.len() && !above(&*node.key(i)) {
                        i += 1;
                    }
                    front = Pos::new(node, i, front.height - 1);
                }
                while back.height > 0 {
                    let node = back.node.child(back.idx as usize);
                    let mut i = node.len();
                    while i > 0 && !below(&*node.key(i - 1)) {
                        i -= 1;
                    }
                    back = Pos::new(node, i, back.height - 1);
                }
                return Span { front, back };
            }
        }
    }

    /// The first entry whose key `above` accepts. It must accept every key
    /// after one it accepts.
    fn lower_bound<F: FnMut(&K) -> bool>(&self, above: F) -> Pos<K, V> {
        let span = self.span_between(above, |_| false);
        if span.front.is_none() {
            return Pos::NONE;
        }
        // SAFETY: the edge is one of this map's.
        unsafe { span.front.entry_after() }
    }

    /// Inserts an entry at a leaf edge from `search`, splitting full nodes on
    /// the way up. Returns where the entry ends up.
    #[inline]
    fn insert_at(&mut self, edge: Pos<K, V>, key: K, value: V) -> Pos<K, V> {
        if edge.is_none() {
            return self.insert_first(key, value);
        }
        // SAFETY: the edge is of a leaf of this map.
        unsafe {
            if edge.node.len() < CAPACITY {
                edge.node.insert(edge.idx as usize, key, value);
                self.len += 1;
                return edge;
            }
        }
        self.insert_splitting(edge, key, value)
    }

    /// Allocates the first leaf without setting up a node split.
    fn insert_first(&mut self, key: K, value: V) -> Pos<K, V> {
        let root = Node::leaf();
        // SAFETY: the leaf is new.
        unsafe {
            root.write(0, key, value);
            root.set_len(1);
        }
        (self.root, self.len) = (root, 1);
        Pos::new(root, 0, 0)
    }

    /// Inserts at a full leaf, splitting full ancestors on the way up.
    #[inline(never)]
    fn insert_splitting(&mut self, edge: Pos<K, V>, key: K, value: V) -> Pos<K, V> {
        // SAFETY: the edge is of a leaf of this map.
        unsafe {
            let leaf = edge.node;
            // Each full node on the way up splits, and a full root needs a new one.
            let mut needed = 0;
            let mut node = leaf.parent();
            while !node.is_null() && node.len() == CAPACITY {
                needed += 1;
                node = node.parent();
            }
            let mut spare = Spare::new(if node.is_null() { needed + 1 } else { needed });
            self.len += 1;
            let mut right = spare.take();
            let (middle, right_side, at) = splitpoint(edge.idx as usize);
            let mut median = leaf.split(middle, right, false);
            let target = if right_side { right } else { leaf };
            target.insert(at, key, value);
            let pos = Pos::new(target, at, 0);
            let mut child = leaf;
            loop {
                let parent = child.parent();
                if parent.is_null() {
                    let root = spare.take();
                    root.write(0, median.0, median.1);
                    root.set_len(1);
                    root.link(0, child);
                    root.link(1, right);
                    self.root = root;
                    self.height += 1;
                    return pos;
                }
                let idx = child.parent_idx();
                if parent.len() < CAPACITY {
                    parent.insert_edge(idx, median, right);
                    return pos;
                }
                let (middle, right_side, at) = splitpoint(idx);
                let new_right = spare.take();
                let new_median = parent.split(middle, new_right, true);
                let target = if right_side { new_right } else { parent };
                target.insert_edge(at, median, right);
                (right, median, child) = (new_right, new_median, parent);
            }
        }
    }

    /// Removes the entry at `pos` without comparing keys. Returns it, and the
    /// leaf edge where the entries after it begin.
    fn remove_kv(&mut self, pos: Pos<K, V>) -> ((K, V), Pos<K, V>) {
        self.len -= 1;
        // SAFETY: the entry is one of this map's, and every node but the root
        // has entries.
        unsafe {
            if pos.height == 0 {
                return self.remove_leaf_kv(pos);
            }
            // Take the entry before instead, from the end of a leaf, and put
            // it in place of this one.
            let before = pos.leaf_edge_before();
            let (entry, edge) = self.remove_leaf_kv(Pos::new(before.node, before.idx as usize - 1, 0));
            // Rebalancing may have moved this entry down, but it still
            // follows the edge.
            let at = edge.entry_after();
            let old = at.node.read(at.idx as usize);
            at.node.write(at.idx as usize, entry.0, entry.1);
            (old, at.leaf_edge_after())
        }
    }

    /// Takes an entry out of a leaf and rebalances. The returned edge follows
    /// the place of the entry through merges and moves.
    unsafe fn remove_leaf_kv(&mut self, pos: Pos<K, V>) -> ((K, V), Pos<K, V>) {
        // SAFETY: as the caller guarantees.
        unsafe {
            let node = pos.node;
            let entry = node.remove(pos.idx as usize);
            let mut edge = pos;
            if node == self.root || node.len() >= MIN_LEN {
                return (entry, edge);
            }
            let mut parent = refill(node, 0, &mut edge);
            let mut height = 1;
            while !parent.is_null() {
                if parent == self.root {
                    if parent.len() == 0 {
                        let child = parent.child(0);
                        parent.free(height);
                        let root = child.0 as *mut Leaf<K, V>;
                        (*root).parent = Node::NULL;
                        (*root).parent_idx = 0;
                        self.root = child;
                        self.height -= 1;
                    }
                    break;
                }
                if parent.len() >= MIN_LEN {
                    break;
                }
                parent = refill(parent, height, &mut edge);
                height += 1;
            }
            (entry, edge)
        }
    }

    /// Appends an entry after all others, for building a map from sorted
    /// entries. `leaf` is the last leaf, null at first. Until
    /// `fix_right_border` runs, nodes on the right border may be underfull.
    fn push_last(&mut self, leaf: &mut Node<K, V>, key: K, value: V) {
        if leaf.is_null() {
            *leaf = self.insert_first(key, value).node;
            return;
        }
        // SAFETY: the leaf and the nodes above it are this map's.
        unsafe {
            let at = leaf.len();
            if at < CAPACITY {
                leaf.write(at, key, value);
                leaf.set_len(at + 1);
                self.len += 1;
                return;
            }
            // Push to the lowest ancestor with room, or to a new root, with a
            // new right edge of empty nodes down to a new last leaf.
            let mut open = leaf.parent();
            let mut height = 1;
            while !open.is_null() && open.len() == CAPACITY {
                open = open.parent();
                height += 1;
            }
            let mut spare = Spare::new(if open.is_null() { height } else { height - 1 });
            *leaf = spare.take();
            let mut top = *leaf;
            for _ in 1..height {
                let node = spare.take();
                node.link(0, top);
                top = node;
            }
            if open.is_null() {
                open = spare.take();
                open.link(0, self.root);
                self.root = open;
                self.height += 1;
            }
            let at = open.len();
            open.write(at, key, value);
            open.set_len(at + 1);
            open.link(at + 1, top);
            self.len += 1;
        }
    }

    /// Fills the underfull nodes that `push_last` leaves on the right border
    /// from their full left siblings.
    fn fix_right_border(&mut self) {
        let (mut node, mut height) = (self.root, self.height);
        while height > 0 {
            // SAFETY: links in the map name its nodes.
            unsafe {
                let at = node.len();
                let child = node.child(at);
                let len = child.len();
                if len < MIN_LEN {
                    steal_left(node, at, MIN_LEN - len, height > 1);
                }
                node = child;
            }
            height -= 1;
        }
    }

    /// A map of entries in ascending order. Of equal keys, the last stays.
    fn from_sorted(entries: Vec<(K, V)>) -> Self where K: PartialEq {
        let mut map = Self::new();
        let mut leaf = Node::NULL;
        let mut entries = entries.into_iter().peekable();
        while let Some(entry) = entries.next() {
            if entries.peek().is_some_and(|next| entry.0 == next.0) { continue; }
            map.push_last(&mut leaf, entry.0, entry.1);
        }
        map.fix_right_border();
        map
    }
}

// Rebalancing. Each function needs nodes of a tree that the caller owns, with
// the siblings and lengths it names.

/// Refills underfull `node` from a sibling. Merging with it returns the
/// parent, which lost an entry; moving one entry over returns null. `edge`,
/// if in `node`, follows its entries.
unsafe fn refill<K, V>(node: Node<K, V>, height: u32, edge: &mut Pos<K, V>) -> Node<K, V> {
    // SAFETY: as the caller guarantees.
    unsafe {
        let parent = node.parent();
        let at = node.parent_idx();
        let len = node.len();
        if at > 0 {
            let left = parent.child(at - 1);
            let left_len = left.len();
            if left_len + 1 + len <= CAPACITY {
                if edge.node == node {
                    *edge = Pos::new(left, left_len + 1 + edge.idx as usize, 0);
                }
                merge(parent, at - 1, height);
                return parent;
            }
            steal_left(parent, at, 1, height > 0);
            if edge.node == node {
                edge.idx += 1;
            }
        } else {
            let right = parent.child(1);
            if len + 1 + right.len() <= CAPACITY {
                merge(parent, 0, height);
                return parent;
            }
            steal_right(parent, 0, height > 0);
        }
    }
    Node::NULL
}

/// Merges the children on both sides of entry `at` of `parent`, with that
/// entry between them, into the left one. They are `height` above the leaves.
unsafe fn merge<K, V>(parent: Node<K, V>, at: usize, height: u32) {
    // SAFETY: as the caller guarantees.
    unsafe {
        let (left, right) = (parent.child(at), parent.child(at + 1));
        let (left_len, right_len, parent_len) = (left.len(), right.len(), parent.len());
        let separator = parent.remove(at);
        slide(parent.edge(0), at + 2, at + 1, parent_len - at - 1);
        parent.relink(at + 1, parent_len - 1);
        left.write(left_len, separator.0, separator.1);
        right.move_entries(0, left, left_len + 1, right_len);
        if height > 0 {
            right.move_edges(0, left, left_len + 1, right_len + 1);
        }
        left.set_len(left_len + 1 + right_len);
        right.free(height);
    }
}

/// Moves `count` entries into child `at` of `parent` from its left sibling,
/// rotating them through the entry between the two.
unsafe fn steal_left<K, V>(parent: Node<K, V>, at: usize, count: usize, internal: bool) {
    // SAFETY: as the caller guarantees.
    unsafe {
        let (left, node) = (parent.child(at - 1), parent.child(at));
        let (left_len, len) = (left.len(), node.len());
        slide(node.key(0), 0, count, len);
        slide(node.val(0), 0, count, len);
        left.move_entries(left_len + 1 - count, node, 0, count - 1);
        parent.move_entries(at - 1, node, count - 1, 1);
        left.move_entries(left_len - count, parent, at - 1, 1);
        if internal {
            slide(node.edge(0), 0, count, len + 1);
            left.move_edges(left_len + 1 - count, node, 0, count);
            node.relink(count, len + count);
        }
        left.set_len(left_len - count);
        node.set_len(len + count);
    }
}

/// Moves one entry into child `at` of `parent` from its right sibling.
unsafe fn steal_right<K, V>(parent: Node<K, V>, at: usize, internal: bool) {
    // SAFETY: as the caller guarantees.
    unsafe {
        let (node, right) = (parent.child(at), parent.child(at + 1));
        let (len, right_len) = (node.len(), right.len());
        parent.move_entries(at, node, len, 1);
        right.move_entries(0, parent, at, 1);
        slide(right.key(0), 1, 0, right_len - 1);
        slide(right.val(0), 1, 0, right_len - 1);
        if internal {
            node.link(len + 1, right.child(0));
            slide(right.edge(0), 1, 0, right_len);
            right.relink(0, right_len - 1);
        }
        node.set_len(len + 1);
        right.set_len(right_len - 1);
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
        // SAFETY: `search` found the entry, and the map stays borrowed.
        Some(unsafe { &*pos.val() })
    }

    pub fn get_key_value<Q: ?Sized>(&self, key: &Q) -> Option<(&K, &V)>
    where K: Borrow<Q> + Ord, Q: Ord {
        let pos = self.search(key).ok()?;
        // SAFETY: as for `get`.
        Some(unsafe { (&*pos.key(), &*pos.val()) })
    }

    pub fn get_mut<Q: ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q> + Ord,
        Q: Ord,
    {
        let pos = self.search(key).ok()?;
        // SAFETY: as for `get`, and the borrow is exclusive.
        Some(unsafe { &mut *pos.val() })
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
            // Keep the original key, including its identity and owned resources.
            // SAFETY: `search` found the entry, and the borrow is exclusive.
            Ok(pos) => Some(mem::replace(unsafe { &mut *pos.val() }, value)),
            Err(edge) => {
                self.insert_at(edge, key, value);
                None
            }
        }
    }
}

pub struct Iter<'a, K, V> {
    span: Span<K, V>,
    /// The entries in the span.
    remaining: usize,
    marker: PhantomData<&'a (K, V)>,
}

impl<K, V> Default for Iter<'_, K, V> {
    fn default() -> Self {
        Self { span: Span::EMPTY, remaining: 0, marker: PhantomData }
    }
}

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        self.remaining -= 1;
        // SAFETY: the span is of the entries of a map that stays borrowed.
        unsafe {
            let pos = self.span.first();
            Some((&*pos.key(), &*pos.val()))
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) { (self.remaining, Some(self.remaining)) }
}

impl<'a, K, V> core::iter::DoubleEndedIterator for Iter<'a, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        self.remaining -= 1;
        // SAFETY: as for `next`.
        unsafe {
            let pos = self.span.last();
            Some((&*pos.key(), &*pos.val()))
        }
    }
}

/// Owns the entries of a span, and the nodes that it has not left behind.
pub struct IntoIter<K, V> {
    span: Span<K, V>,
    len: usize,
    marker: PhantomData<(K, V)>,
}

// SAFETY: dropping the iterator drops the remaining keys and values, and uses
// nothing else of theirs.
unsafe impl<#[may_dangle] K, #[may_dangle] V> Drop for IntoIter<K, V> {
    fn drop(&mut self) {
        // SAFETY: the iterator owns these entries, and is not used again. The
        // nodes it has left are gone.
        unsafe { drop_tree(self.span.front, self.len) };
    }
}

impl<K, V> IntoIterator for BTreeMap<K, V> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V>;
    fn into_iter(self) -> Self::IntoIter {
        let iter = IntoIter { span: self.span(), len: self.len, marker: PhantomData };
        // The iterator owns the tree now.
        mem::forget(self);
        iter
    }
}

impl<K, V> Iterator for IntoIter<K, V> {
    type Item = (K, V);
    fn next(&mut self) -> Option<Self::Item> {
        if self.len == 0 { return None; }
        self.len -= 1;
        // SAFETY: the iterator owns the entry, which leaves the span.
        unsafe {
            let pos = free_to_entry(&mut self.span.front);
            Some(pos.node.read(pos.idx as usize))
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) { (self.len, Some(self.len)) }
}
impl<K, V> core::iter::DoubleEndedIterator for IntoIter<K, V> {
    fn next_back(&mut self) -> Option<(K, V)> {
        if self.len == 0 { return None; }
        self.len -= 1;
        // SAFETY: as for `next`.
        unsafe {
            let pos = free_back_to_entry(&mut self.span.back);
            Some(pos.node.read(pos.idx as usize))
        }
    }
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
        IterMut { span: self.span(), remaining: self.len, marker: PhantomData }
    }
    pub fn values_mut(&mut self) -> ValuesMut<'_, K, V> {
        ValuesMut { inner: self.iter_mut() }
    }
}

/// Borrows the entries of a span exclusively. Each is given once.
pub struct IterMut<'a, K, V> {
    span: Span<K, V>,
    /// The entries in the span.
    remaining: usize,
    marker: PhantomData<&'a mut (K, V)>,
}
impl<K, V> Default for IterMut<'_, K, V> {
    fn default() -> Self { Self { span: Span::EMPTY, remaining: 0, marker: PhantomData } }
}
impl<K, V> IterMut<'_, K, V> {
    /// The entries not given yet.
    fn rest(&self) -> Iter<'_, K, V> {
        Iter { span: self.span, remaining: self.remaining, marker: PhantomData }
    }
}
impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        self.remaining -= 1;
        // SAFETY: the span is of the entries of a map that stays borrowed.
        // This one leaves the span, so it is not given again.
        unsafe {
            let pos = self.span.first();
            Some((&*pos.key(), &mut *pos.val()))
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) { (self.remaining, Some(self.remaining)) }
}
impl<'a, K, V> core::iter::DoubleEndedIterator for IterMut<'a, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 { return None; }
        self.remaining -= 1;
        // SAFETY: as for `next`.
        unsafe {
            let pos = self.span.last();
            Some((&*pos.key(), &mut *pos.val()))
        }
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
        // SAFETY: the entry is one of this map's, which stays borrowed.
        Some(unsafe { (&*pos.key(), &*pos.val()) })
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
        let (mut lower, mut upper) = (self.end_pos(true), split);
        let (mut lower_len, mut upper_len) = (0, 0);
        let move_lower = loop {
            if lower == split { break true; }
            lower_len += 1;
            if upper.is_none() { break false; }
            upper_len += 1;
            // SAFETY: both are entries of this map.
            unsafe {
                lower = lower.leaf_edge_after().entry_after();
                upper = upper.leaf_edge_after().entry_after();
            }
        };
        if move_lower {
            let mut moved = Self::new();
            let mut leaf = Node::NULL;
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
            let mut leaf = Node::NULL;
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
        Range { span: self.range_span(range), marker: PhantomData }
    }

    fn range_span<Q: ?Sized, R>(&self, range: R) -> Span<K, V>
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
        self.span_between(
            |key| {
                let key: &Q = key.borrow();
                match start { Included(bound) => key >= bound, Excluded(bound) => key > bound, Unbounded => true }
            },
            |key| {
                let key: &Q = key.borrow();
                match end { Included(bound) => key <= bound, Excluded(bound) => key < bound, Unbounded => true }
            },
        )
    }

    /// Iterates over the keys and mutable values in the given bounds.
    ///
    /// # Panics
    /// Panics for reversed bounds or two equal excluded bounds.
    pub fn range_mut<Q: ?Sized, R>(&mut self, range: R) -> RangeMut<'_, K, V>
    where K: Borrow<Q> + Ord, Q: Ord, R: core::ops::RangeBounds<Q> {
        RangeMut { span: self.range_span(range), marker: PhantomData }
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
        Self { span: self.span, remaining: self.remaining, marker: PhantomData }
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
    /// The leaf edge where the key goes.
    edge: Pos<K, V>,
}
pub struct OccupiedEntry<'a, K, V> { map: &'a mut BTreeMap<K, V>, pos: Pos<K, V> }

impl<K: Ord, V> BTreeMap<K, V> {
    pub(super) fn replace_key(&mut self, key: K, value: V) -> Option<K> {
        match self.search(&key) {
            // SAFETY: `search` found the entry, and the borrow is exclusive.
            Ok(pos) => Some(mem::replace(unsafe { &mut *pos.key() }, key)),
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
    // SAFETY, for all four: the entry is one of the map's, which this borrows
    // exclusively.
    pub fn key(&self) -> &K { unsafe { &*self.pos.key() } }
    pub fn get(&self) -> &V { unsafe { &*self.pos.val() } }
    pub fn get_mut(&mut self) -> &mut V { unsafe { &mut *self.pos.val() } }
    pub fn into_mut(self) -> &'a mut V { unsafe { &mut *self.pos.val() } }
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
        Iter { span: self.span, remaining: self.len, marker: PhantomData }
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for Iter<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_list().entries(self.clone()).finish() }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for IterMut<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.rest()).finish()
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
        f.debug_list().entries(self.inner.rest().map(|(_, value)| value)).finish()
    }
}
impl<K, V: core::fmt::Debug> core::fmt::Debug for IntoValues<K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_list().entries(self.inner.remaining().map(|(_, value)| value)).finish() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(map: &BTreeMap<i32, i32>) {
        unsafe fn visit(node: Node<i32, i32>, height: u32, parent: Node<i32, i32>, at: usize, lower: Option<i32>, upper: Option<i32>) -> usize {
            unsafe {
                let len = node.len();
                assert!(node.parent() == parent);
                assert_eq!(node.parent_idx(), at);
                if parent.is_null() {
                    assert!(height == 0 || len > 0, "empty internal root");
                } else {
                    assert!(len >= MIN_LEN, "underfull node");
                }
                assert!(len <= CAPACITY);
                let mut count = len;
                for i in 0..=len {
                    let low = if i == 0 { lower } else { Some(*node.key(i - 1)) };
                    let high = if i == len { upper } else { Some(*node.key(i)) };
                    if let (Some(low), Some(high)) = (low, high) { assert!(low < high); }
                    if height > 0 {
                        count += visit(node.child(i), height - 1, node, i, low, high);
                    }
                }
                count
            }
        }
        if map.root.is_null() {
            assert_eq!(map.len(), 0);
        } else {
            assert_eq!(unsafe { visit(map.root, map.height, Node::NULL, 0, None, None) }, map.len());
        }
    }

    #[test]
    fn mixed_removal_and_entries_preserve_tree_invariants() {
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
        for key in 0..257 { assert_eq!(map.remove(&key), reference.remove(&key)); validate(&map); }
        assert!(map.is_empty());
        for key in 0..128 { map.insert(key, key); validate(&map); }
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
    fn unwinding_drops_and_clones_visit_every_entry_once() {
        use std::cell::{Cell, RefCell};
        use std::panic::{AssertUnwindSafe, catch_unwind};
        struct Part<'a> { name: (u32, char), bomb: &'a Cell<Option<(u32, char)>>, log: &'a RefCell<std::vec::Vec<(u32, char)>> }
        impl Part<'_> {
            fn go_off(&self) {
                if self.bomb.get() == Some(self.name) { self.bomb.set(None); panic!("bomb"); }
            }
        }
        impl Clone for Part<'_> {
            fn clone(&self) -> Self { self.go_off(); Part { ..*self } }
        }
        impl Drop for Part<'_> {
            fn drop(&mut self) { self.log.borrow_mut().push(self.name); self.go_off(); }
        }
        impl PartialEq for Part<'_> { fn eq(&self, other: &Self) -> bool { self.name == other.name } }
        impl Eq for Part<'_> {}
        impl PartialOrd for Part<'_> { fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) } }
        impl Ord for Part<'_> { fn cmp(&self, other: &Self) -> Ordering { self.name.cmp(&other.name) } }
        let (bomb, log) = (Cell::new(None), RefCell::new(std::vec::Vec::new()));
        let part = |i, kind| Part { name: (i, kind), bomb: &bomb, log: &log };
        let entries = |from: u32, to: u32| (from..to).flat_map(|i| [(i, 'k'), (i, 'v')]).collect::<std::vec::Vec<_>>();
        for n in [1, 11, 12, 80] {
            for at in (0..n).step_by(7) {
                for kind in ['k', 'v'] {
                    let build = || { let mut map = BTreeMap::new(); for i in 0..n { map.insert(part(i, 'k'), part(i, 'v')); } map };
                    let map = build();
                    bomb.set(Some((at, kind)));
                    assert!(catch_unwind(AssertUnwindSafe(|| map.clone())).is_err());
                    // The clones made before the panic: dropped once, in any order.
                    let mut dropped = log.take();
                    dropped.sort();
                    let made = if kind == 'k' { 2 * at } else { 2 * at + 1 };
                    assert_eq!(dropped, entries(0, n)[..made as usize]);
                    bomb.set(Some((at, kind)));
                    assert!(catch_unwind(AssertUnwindSafe(|| drop(map))).is_err());
                    assert_eq!(log.take(), entries(0, n));
                    let mut iter = build().into_iter();
                    for _ in 0..at / 2 { iter.next(); iter.next_back(); }
                    log.take();
                    if n > 1 { bomb.set(Some((at.clamp(at / 2, n - at / 2 - 1), kind))); }
                    assert_eq!(catch_unwind(AssertUnwindSafe(|| drop(iter))).is_err(), n > 1);
                    assert_eq!(log.take(), entries(at / 2, n - at / 2));
                }
            }
        }
    }

    #[test]
    fn inconsistent_order_stays_within_the_map() {
        use std::cell::Cell;
        struct Key<'a>(u32, &'a Cell<u32>);
        impl PartialEq for Key<'_> { fn eq(&self, other: &Self) -> bool { self.cmp(other) == Ordering::Equal } }
        impl Eq for Key<'_> {}
        impl PartialOrd for Key<'_> { fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) } }
        impl Ord for Key<'_> {
            /// Any answer, whatever the keys are.
            fn cmp(&self, _: &Self) -> Ordering {
                self.1.set(self.1.get().wrapping_mul(1664525).wrapping_add(1013904223));
                match self.1.get() >> 13 & 3 { 0 => Ordering::Equal, 1 => Ordering::Less, _ => Ordering::Greater }
            }
        }
        let state = Cell::new(1);
        for round in 0..200 {
            let mut map = BTreeMap::new();
            for i in 0..300 { map.insert(Key(i, &state), std::boxed::Box::new(i)); }
            let len = map.len();
            assert_eq!(map.iter().count(), len);
            for i in 0..20 {
                let bounds = Key(i, &state)..Key(round, &state);
                let Ok(range) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| map.range_mut(bounds))) else { continue };
                // No entry is given twice, from whichever end.
                let mut range = range;
                let mut seen = std::vec::Vec::new();
                while let Some((_, value)) = if seen.len() % 2 == 0 { range.next() } else { range.next_back() } { seen.push(value); }
                let count = seen.len();
                seen.sort();
                seen.dedup_by(|a, b| ptr::eq::<u32>(&***a, &***b));
                assert_eq!(seen.len(), count);
                map.remove(&Key(i, &state));
            }
            map.retain(|_, value| **value % 2 == 0);
            assert!(map.into_iter().all(|(_, value)| *value % 2 == 0));
        }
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

/// A borrowed, double-ended view over an ordered key interval. Both ends of
/// the span are leaf edges, which are the same once it is empty.
pub struct Range<'a, K, V> {
    span: Span<K, V>,
    marker: PhantomData<&'a (K, V)>,
}
impl<K, V> Clone for Range<'_, K, V> {
    fn clone(&self) -> Self { Self { span: self.span, marker: PhantomData } }
}
impl<K, V> Default for Range<'_, K, V> {
    fn default() -> Self { Self { span: Span::EMPTY, marker: PhantomData } }
}
impl<'a, K, V> Iterator for Range<'a, K, V> {
    type Item = (&'a K, &'a V);
    fn next(&mut self) -> Option<Self::Item> {
        if self.span.front == self.span.back { return None; }
        // SAFETY: the span is of the entries of a map that stays borrowed.
        unsafe {
            let pos = self.span.first();
            Some((&*pos.key(), &*pos.val()))
        }
    }
}
impl<'a, K, V> core::iter::DoubleEndedIterator for Range<'a, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.span.front == self.span.back { return None; }
        // SAFETY: as for `next`.
        unsafe {
            let pos = self.span.last();
            Some((&*pos.key(), &*pos.val()))
        }
    }
}
impl<K, V> core::iter::FusedIterator for Range<'_, K, V> {}

impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for Range<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}

/// A mutable, double-ended view over an ordered key interval. The span ends as
/// that of a `Range` does.
pub struct RangeMut<'a, K, V> {
    span: Span<K, V>,
    marker: PhantomData<&'a mut (K, V)>,
}
impl<K, V> Default for RangeMut<'_, K, V> {
    fn default() -> Self { Self { span: Span::EMPTY, marker: PhantomData } }
}
impl<'a, K, V> Iterator for RangeMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);
    fn next(&mut self) -> Option<Self::Item> {
        if self.span.front == self.span.back { return None; }
        // SAFETY: the span is of the entries of a map that stays borrowed.
        // This one leaves the span, so it is not given again.
        unsafe {
            let pos = self.span.first();
            Some((&*pos.key(), &mut *pos.val()))
        }
    }
}
impl<'a, K, V> core::iter::DoubleEndedIterator for RangeMut<'a, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.span.front == self.span.back { return None; }
        // SAFETY: as for `next`.
        unsafe {
            let pos = self.span.last();
            Some((&*pos.key(), &mut *pos.val()))
        }
    }
}
impl<K, V> core::iter::FusedIterator for RangeMut<'_, K, V> {}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for RangeMut<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(Range { span: self.span, marker: PhantomData }).finish()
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
    next: Pos<K, V>,
}

impl<K, V, R> ExtractIfInner<'_, K, V, R> {
    pub(super) fn peek(&self) -> Option<(&K, &V)> {
        if self.next.is_none() {
            return None;
        }
        // SAFETY: the entry is one of the map's, which this borrows.
        Some(unsafe { (&*self.next.key(), &*self.next.val()) })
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
            // SAFETY: the entry is one of the map's, which this borrows
            // exclusively.
            let (key, value) = unsafe { (&*pos.key(), &mut *pos.val()) };
            match self.range.end_bound() {
                Included(end) if key.le(end) => {},
                Excluded(end) if key.lt(end) => {},
                Unbounded => {},
                _ => return None,
            }
            if pred(key, value) {
                let (entry, edge) = self.map.remove_kv(pos);
                // SAFETY: the edge is of a leaf of the map.
                self.next = unsafe { edge.entry_after() };
                return Some(entry);
            }
            // SAFETY: the entry is still there.
            self.next = unsafe { pos.leaf_edge_after().entry_after() };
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
