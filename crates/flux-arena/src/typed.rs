use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::ops::{Index, IndexMut};
use std::sync::Arc;

/// The index of a `T` in an [`Arena<T>`]. Four bytes, `Copy`, and typed,
/// so an index into one arena cannot be used with an arena of another
/// type.
pub struct Idx<T> {
    raw: u32,
    // `fn() -> T` keeps `Idx<T>` `Send`, `Sync` and covariant whatever `T`
    // is: an index does not own a `T`.
    _ty: PhantomData<fn() -> T>,
}

impl<T> Idx<T> {
    pub const fn from_raw(raw: u32) -> Idx<T> {
        Idx {
            raw,
            _ty: PhantomData,
        }
    }

    pub const fn into_raw(self) -> u32 {
        self.raw
    }

    pub const fn index(self) -> usize {
        self.raw as usize
    }
}

// Manual impls: derives would require `T: Clone` and so on.
impl<T> Clone for Idx<T> {
    fn clone(&self) -> Idx<T> {
        *self
    }
}

impl<T> Copy for Idx<T> {}

impl<T> PartialEq for Idx<T> {
    fn eq(&self, other: &Idx<T>) -> bool {
        self.raw == other.raw
    }
}

impl<T> Eq for Idx<T> {}

impl<T> PartialOrd for Idx<T> {
    fn partial_cmp(&self, other: &Idx<T>) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<T> Ord for Idx<T> {
    fn cmp(&self, other: &Idx<T>) -> std::cmp::Ordering {
        self.raw.cmp(&other.raw)
    }
}

impl<T> Hash for Idx<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.raw.hash(state);
    }
}

impl<T> fmt::Debug for Idx<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = std::any::type_name::<T>();
        let name = name.rsplit("::").next().unwrap_or(name);
        write!(f, "Idx::<{name}>({})", self.raw)
    }
}

/// Values of one type, named by [`Idx`]. Allocation is a vector push;
/// values are never removed individually.
///
/// ```
/// use flux_arena::Arena;
/// let mut exprs = Arena::new();
/// let one = exprs.alloc("1");
/// let two = exprs.alloc("2");
/// assert_eq!((exprs[one], exprs[two]), ("1", "2"));
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct Arena<T> {
    data: Vec<T>,
}

impl<T> Default for Arena<T> {
    fn default() -> Arena<T> {
        Arena { data: Vec::new() }
    }
}

impl<T> Arena<T> {
    pub const fn new() -> Arena<T> {
        Arena { data: Vec::new() }
    }

    pub fn with_capacity(capacity: usize) -> Arena<T> {
        Arena {
            data: Vec::with_capacity(capacity),
        }
    }

    /// Adds `value` and returns its index.
    ///
    /// # Panics
    ///
    /// If the arena already holds `u32::MAX` values.
    #[inline]
    pub fn alloc(&mut self, value: T) -> Idx<T> {
        let idx = self.next_idx();
        self.data.push(value);
        idx
    }

    /// The index the next allocation will get.
    #[inline]
    pub fn next_idx(&self) -> Idx<T> {
        let raw = u32::try_from(self.data.len()).expect("arena holds more than u32::MAX values");
        Idx::from_raw(raw)
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn get(&self, idx: Idx<T>) -> Option<&T> {
        self.data.get(idx.index())
    }

    pub fn get_mut(&mut self, idx: Idx<T>) -> Option<&mut T> {
        self.data.get_mut(idx.index())
    }

    /// Every value with its index, in allocation order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (Idx<T>, &T)> + DoubleEndedIterator {
        self.data
            .iter()
            .enumerate()
            .map(|(i, value)| (Idx::from_raw(i as u32), value))
    }

    pub fn values(&self) -> std::slice::Iter<'_, T> {
        self.data.iter()
    }

    pub fn values_mut(&mut self) -> std::slice::IterMut<'_, T> {
        self.data.iter_mut()
    }

    /// The values, in allocation order.
    pub fn into_values(self) -> std::vec::IntoIter<T> {
        self.data.into_iter()
    }

    pub fn shrink_to_fit(&mut self) {
        self.data.shrink_to_fit();
    }
}

impl<T> Index<Idx<T>> for Arena<T> {
    type Output = T;

    #[inline]
    fn index(&self, idx: Idx<T>) -> &T {
        &self.data[idx.index()]
    }
}

impl<T> IndexMut<Idx<T>> for Arena<T> {
    #[inline]
    fn index_mut(&mut self, idx: Idx<T>) -> &mut T {
        &mut self.data[idx.index()]
    }
}

impl<T: fmt::Debug> fmt::Debug for Arena<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.iter().map(|(i, v)| (i.raw, v)))
            .finish()
    }
}

/// An [`Arena<T>`] whose first values are *frozen*: shared, through an
/// `Arc`, with every copy of the arena, and never changed. Values
/// allocated after freezing are the arena's own and get the next
/// indices, so copying an arena that continues a large frozen one costs
/// only its own values.
///
/// ```
/// use flux_arena::LayeredArena;
/// let mut base = LayeredArena::new();
/// let one = base.alloc("1");
/// base.freeze();
/// let mut copy = base.clone();
/// let two = copy.alloc("2");
/// assert_eq!((copy[one], copy[two]), ("1", "2"));
/// assert_eq!((base.len(), copy.len()), (1, 2));
/// ```
#[derive(Clone)]
pub struct LayeredArena<T> {
    frozen: Arc<[T]>,
    frozen_tail: Option<Arc<[T]>>,
    data: Vec<T>,
}

impl<T> Default for LayeredArena<T> {
    fn default() -> LayeredArena<T> {
        LayeredArena {
            frozen: Arc::new([]),
            frozen_tail: None,
            data: Vec::new(),
        }
    }
}

impl<T> LayeredArena<T> {
    pub fn new() -> LayeredArena<T> {
        LayeredArena::default()
    }

    /// Adds `value` and returns its index.
    ///
    /// # Panics
    ///
    /// If the arena already holds `u32::MAX` values.
    #[inline]
    pub fn alloc(&mut self, value: T) -> Idx<T> {
        let raw = u32::try_from(self.len()).expect("arena holds more than u32::MAX values");
        self.data.push(value);
        Idx::from_raw(raw)
    }

    /// Adds `values` in order, after every value the arena has.
    ///
    /// # Panics
    ///
    /// If the arena would hold more than `u32::MAX` values.
    pub fn append(&mut self, values: Vec<T>) {
        u32::try_from(self.len() + values.len()).expect("arena holds more than u32::MAX values");
        if self.data.is_empty() {
            self.data = values;
        } else {
            self.data.extend(values);
        }
    }

    /// Freezes every value: from now on they are shared by copies.
    pub fn freeze(&mut self)
    where
        T: Clone,
    {
        if self.data.is_empty() {
            return;
        }
        let data = std::mem::take(&mut self.data);
        if self.frozen.is_empty() {
            self.frozen = data.into();
        } else {
            // Preserve the shared built-in prefix when freezing dependencies.
            self.frozen_tail = Some(match &self.frozen_tail {
                Some(tail) => tail.iter().cloned().chain(data).collect(),
                None => data.into(),
            });
        }
    }

    /// Freezes every value, unless an earlier freeze has more of them.
    /// Adding to those copies them all, so the copy that this prepares for
    /// is cheaper with values of its own.
    pub fn freeze_most(&mut self)
    where
        T: Clone,
    {
        if self.frozen_tail().len() < self.data.len() {
            self.freeze();
        }
    }

    #[inline]
    fn frozen_tail(&self) -> &[T] {
        self.frozen_tail.as_deref().unwrap_or_default()
    }

    fn frozen_len(&self) -> usize {
        self.frozen.len() + self.frozen_tail().len()
    }

    /// Whether these values start with the same immutable storage as a
    /// fully frozen arena.
    pub fn shares_frozen_prefix(&self, prefix: &Self) -> bool {
        prefix.data.is_empty()
            && Arc::ptr_eq(&self.frozen, &prefix.frozen)
            && prefix.frozen_tail.as_ref().is_none_or(|tail| {
                self.frozen_tail
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, tail))
            })
    }

    pub fn len(&self) -> usize {
        self.frozen_len() + self.data.len()
    }

    /// Discards a suffix of unfrozen entries, preserving the prefix's indices.
    pub fn truncate(&mut self, len: usize) {
        let own = len
            .checked_sub(self.frozen_len())
            .expect("frozen values cannot be removed");
        self.data.truncate(own);
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn get(&self, idx: Idx<T>) -> Option<&T> {
        let i = idx.index();
        match i.checked_sub(self.frozen.len()) {
            None => Some(&self.frozen[i]),
            Some(i) => {
                let tail = self.frozen_tail();
                match i.checked_sub(tail.len()) {
                    None => Some(&tail[i]),
                    Some(own) => self.data.get(own),
                }
            }
        }
    }

    /// Every value with its index, in allocation order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (Idx<T>, &T)> + DoubleEndedIterator {
        self.values()
            .enumerate()
            .map(|(i, value)| (Idx::from_raw(i as u32), value))
    }

    pub fn values(&self) -> impl ExactSizeIterator<Item = &T> + DoubleEndedIterator {
        Values {
            frozen: self.frozen.iter(),
            tail: self.frozen_tail().iter(),
            data: self.data.iter(),
        }
    }
}

/// The values of a [`LayeredArena`]: `Chain`, but with an exact size.
struct Values<'a, T> {
    frozen: std::slice::Iter<'a, T>,
    tail: std::slice::Iter<'a, T>,
    data: std::slice::Iter<'a, T>,
}

impl<'a, T> Iterator for Values<'a, T> {
    type Item = &'a T;

    #[inline]
    fn next(&mut self) -> Option<&'a T> {
        self.frozen
            .next()
            .or_else(|| self.tail.next())
            .or_else(|| self.data.next())
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.frozen.len() + self.tail.len() + self.data.len();
        (n, Some(n))
    }

    fn nth(&mut self, n: usize) -> Option<&'a T> {
        let base = n.min(self.frozen.len());
        let tail = (n - base).min(self.tail.len());
        self.frozen
            .nth(base)
            .or_else(|| self.tail.nth(tail))
            .or_else(|| self.data.nth(n - base - tail))
    }
}

impl<T> DoubleEndedIterator for Values<'_, T> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.data
            .next_back()
            .or_else(|| self.tail.next_back())
            .or_else(|| self.frozen.next_back())
    }
}

impl<T> ExactSizeIterator for Values<'_, T> {}

impl<T> Index<Idx<T>> for LayeredArena<T> {
    type Output = T;

    #[inline]
    fn index(&self, idx: Idx<T>) -> &T {
        self.get(idx).expect("arena index out of bounds")
    }
}

impl<T> IndexMut<Idx<T>> for LayeredArena<T> {
    /// # Panics
    ///
    /// If the value is frozen.
    #[inline]
    fn index_mut(&mut self, idx: Idx<T>) -> &mut T {
        let own = idx
            .index()
            .checked_sub(self.frozen_len())
            .expect("frozen values cannot be changed");
        &mut self.data[own]
    }
}

impl<T: fmt::Debug> fmt::Debug for LayeredArena<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.iter().map(|(i, v)| (i.raw, v)))
            .finish()
    }
}

/// Extra data for some values of an [`Arena<T>`], keyed by their indices.
/// Dense within the covered index range; leading unused indices take no space.
pub struct ArenaMap<T, V> {
    // The vector starts at the first inserted index, avoiding library-ID
    // prefix holes in maps that contain only one program's local items.
    offset: usize,
    data: Vec<Option<V>>,
    _ty: PhantomData<fn() -> T>,
}

impl<T, V: Clone> Clone for ArenaMap<T, V> {
    fn clone(&self) -> Self {
        Self {
            offset: self.offset,
            data: self.data.clone(),
            _ty: PhantomData,
        }
    }
}

// Maps with the same entries can differ in `offset` and unused slots.
impl<T, V: PartialEq> PartialEq for ArenaMap<T, V> {
    fn eq(&self, other: &ArenaMap<T, V>) -> bool {
        self.iter().eq(other.iter())
    }
}
impl<T, V: Eq> Eq for ArenaMap<T, V> {}

impl<T, V> Default for ArenaMap<T, V> {
    fn default() -> ArenaMap<T, V> {
        ArenaMap {
            offset: 0,
            data: Vec::new(),
            _ty: PhantomData,
        }
    }
}

impl<T, V> ArenaMap<T, V> {
    pub fn new() -> ArenaMap<T, V> {
        ArenaMap::default()
    }

    /// Sets the value for `idx`, returning the previous one.
    pub fn insert(&mut self, idx: Idx<T>, value: V) -> Option<V> {
        let index = idx.index();
        if self.data.is_empty() {
            self.offset = index;
        } else if index < self.offset {
            // Keep geometric spare space before the new index, so descending
            // insertions move existing entries only amortized linearly.
            let offset = index.saturating_sub(self.data.len());
            let prefix = self.offset - offset;
            self.data.resize_with(self.data.len() + prefix, || None);
            self.data.rotate_right(prefix);
            self.offset = offset;
        }
        let i = index - self.offset;
        if i >= self.data.len() {
            self.data.resize_with(i + 1, || None);
        }
        self.data[i].replace(value)
    }

    pub fn get(&self, idx: Idx<T>) -> Option<&V> {
        self.data
            .get(idx.index().checked_sub(self.offset)?)?
            .as_ref()
    }

    pub fn get_mut(&mut self, idx: Idx<T>) -> Option<&mut V> {
        self.data
            .get_mut(idx.index().checked_sub(self.offset)?)?
            .as_mut()
    }

    pub fn remove(&mut self, idx: Idx<T>) -> Option<V> {
        self.data
            .get_mut(idx.index().checked_sub(self.offset)?)?
            .take()
    }

    pub fn contains(&self, idx: Idx<T>) -> bool {
        self.get(idx).is_some()
    }

    /// The stored entries, in index order.
    pub fn iter(&self) -> impl Iterator<Item = (Idx<T>, &V)> {
        self.data
            .iter()
            .enumerate()
            .filter_map(|(i, v)| Some((Idx::from_raw((i + self.offset) as u32), v.as_ref()?)))
    }

    /// The owned entries, in index order.
    pub fn into_entries(self) -> impl Iterator<Item = (Idx<T>, V)> {
        self.data
            .into_iter()
            .enumerate()
            .filter_map(move |(i, v)| Some((Idx::from_raw((i + self.offset) as u32), v?)))
    }
}

impl<T, V> Index<Idx<T>> for ArenaMap<T, V> {
    type Output = V;

    fn index(&self, idx: Idx<T>) -> &V {
        self.get(idx)
            .expect("no value for this index in the ArenaMap")
    }
}

impl<T, V: fmt::Debug> fmt::Debug for ArenaMap<T, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.iter().map(|(i, v)| (i.raw, v)))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indices_are_dense_and_stable() {
        let mut arena = Arena::new();
        let a = arena.alloc(String::from("a"));
        let b = arena.alloc(String::from("b"));
        arena[a].push('!');
        assert_eq!((a.into_raw(), b.into_raw()), (0, 1));
        assert_eq!(
            arena.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>(),
            ["a!", "b"]
        );
        assert_eq!(format!("{a:?}"), "Idx::<String>(0)");
    }

    #[test]
    fn map_attaches_data_sparsely() {
        let mut arena = Arena::new();
        let ids: Vec<_> = (0..5).map(|i| arena.alloc(i)).collect();
        let mut types: ArenaMap<i32, &str> = ArenaMap::new();
        assert_eq!(types.insert(ids[3], "u8"), None);
        assert_eq!(types.insert(ids[3], "u16"), Some("u8"));
        types.insert(ids[1], "bool");
        assert_eq!(types[ids[3]], "u16");
        assert!(!types.contains(ids[2]));
        assert_eq!(
            types
                .iter()
                .map(|(i, v)| (i.index(), *v))
                .collect::<Vec<_>>(),
            [(1, "bool"), (3, "u16")]
        );
        assert_eq!(types.remove(ids[1]), Some("bool"));
        assert_eq!(types.into_entries().collect::<Vec<_>>(), [(ids[3], "u16")]);
    }

    #[test]
    fn map_omits_prefix_holes_and_can_grow_backwards() {
        let mut map = ArenaMap::<(), String>::new();
        let high = Idx::from_raw(100_000);
        map.insert(high, String::from("high"));
        assert_eq!(map.data.len(), 1);
        assert!(map.get(Idx::from_raw(0)).is_none());
        assert!(map.get_mut(Idx::from_raw(0)).is_none());
        assert!(map.remove(Idx::from_raw(0)).is_none());
        map.insert(Idx::from_raw(99_998), String::from("low"));
        assert_eq!(map.data.len(), 4);
        assert_eq!(map[high], "high");
        assert!(map.iter().map(|(i, _)| i.into_raw()).eq([99_998, 100_000]));
        assert_eq!(map.remove(high).as_deref(), Some("high"));
    }

    #[test]
    fn descending_map_inserts_move_entries_amortized_linearly() {
        const START: u32 = 100_000;
        const COUNT: u32 = 4096;
        let mut map = ArenaMap::<(), u32>::new();
        let mut moved = 0;
        for index in (START - COUNT..START).rev() {
            let old_offset = map.offset;
            let old_len = map.data.len();
            map.insert(Idx::from_raw(index), index);
            if map.offset < old_offset {
                moved += old_len;
            }
        }
        // Exact prefix growth moves COUNT * (COUNT - 1) / 2 entries.
        // Geometric growth bounds both the shifts and retained front slack.
        assert!(moved < 2 * COUNT as usize, "moved {moved} entries");
        assert!(map.data.len() < 2 * COUNT as usize);
        assert_eq!(map.iter().count(), COUNT as usize);
        for index in START - COUNT..START {
            assert_eq!(map[Idx::from_raw(index)], index);
        }
    }

    #[test]
    fn layered_arena_shares_frozen_values() {
        let mut base = LayeredArena::new();
        let a = base.alloc(String::from("a"));
        base.freeze();
        let mut copy = base.clone();
        let b = copy.alloc(String::from("b"));
        copy[b].push('!');
        copy.freeze();
        assert!(std::ptr::eq(&copy[a], &base[a]));
        let c = copy.alloc(String::from("c"));
        let all: Vec<_> = copy.iter().map(|(i, s)| (i.index(), s.as_str())).collect();
        assert_eq!(all, [(0, "a"), (1, "b!"), (2, "c")]);
        assert_eq!(copy.values().len(), 3);
        assert_eq!(copy.values().nth(2).map(String::as_str), Some("c"));
        assert_eq!(copy.values().rev().nth(2).map(String::as_str), Some("a"));
        assert_eq!(
            (copy.get(a), copy.get(Idx::from_raw(3))),
            (Some(&base[a]), None)
        );
        assert_eq!((base.len(), copy[c].as_str()), (1, "c"));
        copy.freeze();
        assert!(std::ptr::eq(&copy[a], &base[a]));
        assert_eq!((copy[b].as_str(), copy[c].as_str()), ("b!", "c"));
        let frozen = std::panic::catch_unwind(move || copy[c].push('?'));
        assert!(frozen.is_err());
    }

    #[test]
    fn freezing_most_values_copies_no_larger_frozen_part() {
        let mut arena: LayeredArena<Arc<u32>> = LayeredArena::new();
        let values: Vec<_> = (0..8).map(|value| arena.alloc(Arc::new(value))).collect();
        arena.freeze();
        let tail: Vec<_> = (8..12).map(|value| arena.alloc(Arc::new(value))).collect();
        // Nothing was frozen after the first part yet.
        arena.freeze_most();
        let copy = arena.clone();
        let own = arena.alloc(Arc::new(12));
        arena.freeze_most();
        assert_eq!(Arc::strong_count(&arena[values[0]]), 1);
        assert_eq!(Arc::strong_count(&arena[tail[0]]), 1);
        assert!(arena.shares_frozen_prefix(&copy));
        let copy = arena.clone();
        assert_eq!(Arc::strong_count(&arena[own]), 2);
        let found: Vec<u32> = copy.values().map(|value| **value).collect();
        assert_eq!(found, (0..13).collect::<Vec<_>>());
        arena.append((13..20).map(Arc::new).collect());
        arena.freeze_most();
        assert!(!arena.shares_frozen_prefix(&copy));
        assert_eq!(arena.len(), 20);
    }

    #[test]
    fn idx_is_small_and_thread_safe() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Idx<std::rc::Rc<u8>>>();
        assert_eq!(std::mem::size_of::<Idx<String>>(), 4);
        assert_eq!(std::mem::size_of::<Option<Idx<String>>>(), 8);
    }
}

/// An arena map with shared frozen rows and private entry overrides.
/// Mutating an inherited value clones only that value.
pub struct LayeredArenaMap<T, V> {
    base: Arc<ArenaMap<T, V>>,
    // Dependency rows can be frozen alongside the existing built-in prefix.
    frozen_tail: Option<Arc<ArenaMap<T, V>>>,
    own: ArenaMap<T, V>,
    overrides: std::collections::BTreeMap<Idx<T>, V>,
}

impl<T, V: Clone> Clone for LayeredArenaMap<T, V> {
    fn clone(&self) -> Self {
        Self {
            base: Arc::clone(&self.base),
            frozen_tail: self.frozen_tail.clone(),
            own: self.own.clone(),
            overrides: self.overrides.clone(),
        }
    }
}

impl<T, V> Default for LayeredArenaMap<T, V> {
    fn default() -> Self {
        Self {
            base: Arc::new(ArenaMap::new()),
            frozen_tail: None,
            own: ArenaMap::new(),
            overrides: Default::default(),
        }
    }
}

impl<T, V> LayeredArenaMap<T, V> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, idx: Idx<T>) -> Option<&V> {
        self.own
            .get(idx)
            .or_else(|| self.overrides.get(&idx))
            .or_else(|| self.frozen_get(idx))
    }

    #[inline]
    fn frozen_get(&self, idx: Idx<T>) -> Option<&V> {
        if let Some(tail) = &self.frozen_tail
            && idx.index() >= self.base.offset + self.base.data.len()
        {
            return tail.get(idx);
        }
        self.base.get(idx)
    }

    #[inline]
    fn frozen_end(&self) -> usize {
        let last = self.frozen_tail.as_ref().unwrap_or(&self.base);
        last.offset + last.data.len()
    }

    fn frozen_entries(&self) -> impl Iterator<Item = (Idx<T>, &V)> {
        self.base
            .iter()
            .chain(self.frozen_tail.iter().flat_map(|tail| tail.iter()))
    }

    pub fn contains(&self, idx: Idx<T>) -> bool {
        self.get(idx).is_some()
    }

    pub fn iter(&self) -> impl Iterator<Item = (Idx<T>, &V)> {
        let mut base = self.frozen_entries().peekable();
        let mut own = self
            .overrides
            .iter()
            .map(|(&idx, value)| (idx, value))
            .peekable();
        std::iter::from_fn(move || match (base.peek(), own.peek()) {
            (Some((a, _)), Some((b, _))) if a < b => base.next(),
            (Some((a, _)), Some((b, _))) if a == b => {
                base.next();
                own.next()
            }
            (_, Some(_)) => own.next(),
            _ => base.next(),
        })
        .chain(self.own.iter())
    }
}

impl<T, V: Clone> LayeredArenaMap<T, V> {
    /// Moves entries from a newly collected map before it has been frozen.
    pub fn append_unfrozen(&mut self, other: Self) {
        assert!(
            other.base.data.is_empty() && other.frozen_tail.is_none() && other.overrides.is_empty()
        );
        if self.base.data.is_empty() && self.own.data.is_empty() {
            self.own = other.own;
            return;
        }
        for (id, value) in other.own.into_entries() {
            self.insert(id, value);
        }
    }

    /// Share all current entries with future copies.
    pub fn freeze(&mut self) {
        if self.own.data.is_empty() && self.overrides.is_empty() {
            return;
        }
        if self.base.data.is_empty() {
            self.base = Arc::new(std::mem::take(&mut self.own));
        } else if self.overrides.is_empty() {
            // Extending a dependency prefix does not change any built-in rows.
            let own = std::mem::take(&mut self.own);
            if let Some(tail) = &mut self.frozen_tail {
                let tail = Arc::make_mut(tail);
                for (idx, value) in own.into_entries() {
                    tail.insert(idx, value);
                }
            } else {
                self.frozen_tail = Some(Arc::new(own));
            }
        } else {
            let mut merged = (*self.base).clone();
            if let Some(tail) = self.frozen_tail.take() {
                for (idx, value) in tail.iter() {
                    merged.insert(idx, value.clone());
                }
            }
            for (idx, value) in std::mem::take(&mut self.own).into_entries() {
                merged.insert(idx, value);
            }
            for (idx, value) in std::mem::take(&mut self.overrides) {
                merged.insert(idx, value);
            }
            self.base = Arc::new(merged);
        }
    }

    pub fn insert(&mut self, idx: Idx<T>, value: V) -> Option<V> {
        if idx.index() < self.frozen_end() {
            self.overrides
                .insert(idx, value)
                .or_else(|| self.frozen_get(idx).cloned())
        } else {
            self.own.insert(idx, value)
        }
    }

    pub fn get_mut(&mut self, idx: Idx<T>) -> Option<&mut V> {
        if idx.index() < self.frozen_end() {
            if !self.overrides.contains_key(&idx) {
                self.overrides.insert(idx, self.frozen_get(idx)?.clone());
            }
            self.overrides.get_mut(&idx)
        } else {
            self.own.get_mut(idx)
        }
    }
}

impl<T, V> Index<Idx<T>> for LayeredArenaMap<T, V> {
    type Output = V;
    fn index(&self, idx: Idx<T>) -> &V {
        self.get(idx)
            .expect("no value for this index in the LayeredArenaMap")
    }
}

#[cfg(test)]
mod layered_map_tests {
    use super::*;
    #[test]
    fn local_tail_omits_library_prefix() {
        let mut map = LayeredArenaMap::<(), _>::new();
        map.insert(Idx::from_raw(0), "base");
        map.insert(Idx::from_raw(999), "base end");
        map.freeze();
        let mut copy = map.clone();
        copy.insert(Idx::from_raw(1000), "own");
        assert_eq!(copy.own.data.len(), 1);
        assert!(copy.iter().map(|(i, _)| i.into_raw()).eq([0, 999, 1000]));
        copy.insert(Idx::from_raw(999), "override");
        assert_eq!(copy.own.data.len(), 1);
        copy.insert(Idx::from_raw(0), "override first");
        assert_eq!(copy.own.data.len(), 1);
        assert_eq!(copy.overrides.len(), 2);
        assert!(
            copy.iter()
                .map(|(_, v)| *v)
                .eq(["override first", "override", "own"])
        );
    }

    #[test]
    fn cloning_a_frozen_map_clones_only_mutated_entries() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[derive(Debug)]
        struct Counted(Arc<AtomicUsize>);
        impl Clone for Counted {
            fn clone(&self) -> Self {
                self.0.fetch_add(1, Ordering::Relaxed);
                Self(self.0.clone())
            }
        }
        let clones = Arc::new(AtomicUsize::new(0));
        let mut base = LayeredArenaMap::<(), _>::new();
        for i in 0..32 {
            base.insert(Idx::from_raw(i), Counted(clones.clone()));
        }
        base.freeze();
        let mut copy = base.clone();
        assert_eq!(clones.load(Ordering::Relaxed), 0);
        copy.get_mut(Idx::from_raw(17)).unwrap();
        copy.get_mut(Idx::from_raw(17)).unwrap();
        assert_eq!(clones.load(Ordering::Relaxed), 1);
        assert!(copy.iter().map(|(i, _)| i.into_raw()).eq(0..32));
        assert!(copy.get_mut(Idx::from_raw(99)).is_none());
    }

    #[test]
    fn overrides_are_private_and_frozen_values_are_shared() {
        let a = Idx::<String>::from_raw(0);
        let b = Idx::from_raw(2);
        let mut base = LayeredArenaMap::new();
        base.insert(a, String::from("a"));
        base.freeze();
        let mut copy = base.clone();
        assert!(std::ptr::eq(&base[a], &copy[a]));
        copy.get_mut(a).unwrap().push('!');
        copy.insert(b, String::from("b"));
        assert_eq!(base[a], "a");
        assert_eq!(copy[a], "a!");
        assert_eq!(copy.iter().count(), 2);
        assert_eq!(copy.insert(a, String::from("c")), Some(String::from("a!")));
        copy.freeze();
        assert_eq!(copy[b], "b");
        assert_eq!(base[a], "a");
    }

    #[test]
    fn freezing_a_suffix_shares_the_prefix_and_preserves_gaps_and_overrides() {
        let index = Idx::<String>::from_raw;
        let mut base = LayeredArenaMap::new();
        base.insert(index(50), "builtin".to_owned());
        base.freeze();

        let mut copy = base.clone();
        copy.insert(index(100), "dependency".to_owned());
        copy.insert(index(200), "last".to_owned());
        // The descending insert gives the tail spare space in the base's range.
        copy.insert(index(60), "first".to_owned());
        copy.freeze();
        assert!(std::ptr::eq(&base[index(50)], &copy[index(50)]));
        assert!(copy.get(index(59)).is_none());
        assert!(
            copy.iter()
                .map(|(id, _)| id.into_raw())
                .eq([50, 60, 100, 200])
        );

        let mut extended = copy.clone();
        extended.insert(index(202), "dependent".to_owned());
        extended.freeze();
        assert!(std::ptr::eq(&base[index(50)], &extended[index(50)]));
        assert!(copy.get(index(202)).is_none());
        assert!(
            extended
                .iter()
                .map(|(id, _)| id.into_raw())
                .eq([50, 60, 100, 200, 202])
        );

        let mut edited = copy.clone();
        edited.get_mut(index(100)).unwrap().push('!');
        assert_eq!(
            edited.insert(index(50), "local".to_owned()),
            Some("builtin".to_owned())
        );
        edited.insert(index(59), "gap".to_owned());
        edited.insert(index(201), "source".to_owned());
        edited.freeze();
        assert_eq!(copy[index(100)], "dependency");
        assert!(edited.iter().map(|(_, name)| name.as_str()).eq([
            "local",
            "gap",
            "first",
            "dependency!",
            "last",
            "source"
        ]));
    }

    #[test]
    fn map_equality_compares_entries() {
        struct Node;
        let idx = |raw| Idx::<Node>::from_raw(raw);
        let mut plain = ArenaMap::new();
        plain.insert(idx(5), 7);
        let mut holes = ArenaMap::new();
        for raw in [3, 5, 9] {
            holes.insert(idx(raw), 7);
        }
        assert!(plain != holes);
        holes.remove(idx(3));
        holes.remove(idx(9));
        assert!(plain == holes);
        holes.insert(idx(5), 8);
        assert!(plain != holes);
    }

    #[test]
    fn arena_maps_clone_and_freeze_without_key_clone() {
        struct NonCloneKey;
        let a = Idx::<NonCloneKey>::from_raw(0);
        let b = Idx::<NonCloneKey>::from_raw(1);

        let mut plain = ArenaMap::<NonCloneKey, String>::new();
        plain.insert(a, "one".into());
        let plain_copy = plain.clone();
        assert_eq!(plain_copy[a], "one");

        let mut layered = LayeredArenaMap::<NonCloneKey, String>::new();
        layered.insert(a, "base".into());
        layered.freeze();
        let mut copy = layered.clone();
        copy.get_mut(a).unwrap().push('!');
        copy.insert(b, "own".into());
        copy.freeze();
        assert_eq!(layered[a], "base");
        assert_eq!(copy[a], "base!");
        assert_eq!(copy[b], "own");
    }
}

impl<T, V: fmt::Debug> fmt::Debug for LayeredArenaMap<T, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.iter().map(|(i, v)| (i.raw, v)))
            .finish()
    }
}
