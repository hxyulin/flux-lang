//! Linear probing with cached hashes, tombstones and keyed default hashing.
use crate::alloc_crate::vec::{IntoIter as VecIntoIter, Vec};
pub use crate::hash::{DefaultHasher, RandomState};
use core::borrow::Borrow;
use core::hash::{BuildHasher, Hash};
use core::iter::FusedIterator;
use core::mem::ManuallyDrop;
use core::ops::Index;
use core::slice;

#[derive(Clone)]
enum Bucket<K, V> {
    Empty,
    Deleted,
    Full(u64, K, V),
}

#[derive(Clone)]
pub struct HashMap<K, V, S = crate::hash::RandomState> {
    buckets: Vec<Bucket<K, V>>,
    len: usize,
    deleted: usize,
    hash_builder: S,
}

impl<K, V> HashMap<K, V, crate::hash::RandomState> {
    pub fn new() -> Self {
        Self::with_hasher(crate::hash::RandomState::new())
    }
    pub fn with_capacity(capacity: usize) -> Self {
        let mut map = Self::new();
        map.reserve(capacity);
        map
    }
}

/// Empties buckets, of which `left` are not empty. If an entry's destructor
/// unwinds, the entries after it are leaked, as rustc's `clear` does.
struct Clearing<'a, K, V> {
    buckets: slice::IterMut<'a, Bucket<K, V>>,
    left: usize,
}

impl<K, V> Clearing<'_, K, V> {
    fn take(&mut self) -> Option<Bucket<K, V>> {
        while self.left != 0 {
            match core::mem::replace(self.buckets.next()?, Bucket::Empty) {
                Bucket::Empty => {}
                bucket => {
                    self.left -= 1;
                    return Some(bucket);
                }
            }
        }
        None
    }
}

impl<K, V> Drop for Clearing<'_, K, V> {
    fn drop(&mut self) {
        while let Some(bucket) = self.take() {
            core::mem::forget(bucket);
        }
    }
}

impl<K, V, S> HashMap<K, V, S> {
    pub fn with_capacity_and_hasher(capacity: usize, hash_builder: S) -> Self {
        let mut map = Self::with_hasher(hash_builder);
        map.reserve(capacity);
        map
    }
    pub const fn with_hasher(hash_builder: S) -> Self {
        Self {
            buckets: Vec::new(),
            len: 0,
            deleted: 0,
            hash_builder,
        }
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn capacity(&self) -> usize {
        self.buckets.len() / 4 * 3
    }
    pub fn hasher(&self) -> &S {
        &self.hash_builder
    }
    pub fn clear(&mut self) {
        let left = core::mem::replace(&mut self.len, 0) + core::mem::replace(&mut self.deleted, 0);
        let mut clearing = Clearing {
            buckets: self.buckets.iter_mut(),
            left,
        };
        while let Some(bucket) = clearing.take() {
            drop(bucket);
        }
    }
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter {
            inner: self.buckets.iter(),
            remaining: self.len,
        }
    }
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        IterMut {
            inner: self.buckets.iter_mut(),
            remaining: self.len,
        }
    }
    pub fn keys(&self) -> Keys<'_, K, V> {
        Keys { inner: self.iter() }
    }
    pub fn values(&self) -> Values<'_, K, V> {
        Values { inner: self.iter() }
    }
    pub fn values_mut(&mut self) -> ValuesMut<'_, K, V> {
        ValuesMut {
            inner: self.iter_mut(),
        }
    }
    pub fn into_keys(self) -> IntoKeys<K, V> {
        IntoKeys {
            inner: self.into_iter(),
        }
    }
    pub fn into_values(self) -> IntoValues<K, V> {
        IntoValues {
            inner: self.into_iter(),
        }
    }
    /// Removes every entry, keeping the capacity, and yields them.
    pub fn drain(&mut self) -> Drain<'_, K, V> {
        Drain {
            buckets: ManuallyDrop::new(core::mem::take(&mut self.buckets)),
            cursor: 0,
            remaining: core::mem::replace(&mut self.len, 0),
            deleted: core::mem::replace(&mut self.deleted, 0),
            home: &mut self.buckets,
        }
    }
    pub fn retain<F: FnMut(&K, &mut V) -> bool>(&mut self, mut keep: F) {
        self.extract_if(|key, value| !keep(key, value))
            .for_each(drop);
    }
    /// Lazily removes entries accepted by the predicate.
    pub fn extract_if<F>(&mut self, pred: F) -> ExtractIf<'_, K, V, F>
    where
        F: FnMut(&K, &mut V) -> bool,
    {
        ExtractIf {
            state: self.extract_state(),
            pred,
        }
    }
    pub(super) fn extract_state(&mut self) -> ExtractState<'_, K, V> {
        let remaining = self.len;
        ExtractState {
            table: self.entry_table(),
            cursor: 0,
            remaining,
        }
    }
    fn entry_table(&mut self) -> EntryTable<'_, K, V> {
        EntryTable {
            buckets: &mut self.buckets,
            len: &mut self.len,
            deleted: &mut self.deleted,
        }
    }
    fn vacant(&self, hash: u64) -> usize {
        let mut index = hash as usize & (self.buckets.len() - 1);
        loop {
            if !matches!(self.buckets[index], Bucket::Full(..)) {
                return index;
            }
            index = (index + 1) & (self.buckets.len() - 1);
        }
    }
    fn rehash(&mut self, size: usize) {
        let mut next = Vec::with_capacity(size);
        next.resize_with(size, || Bucket::Empty);
        self.replace_buckets(next);
    }
    fn replace_buckets(&mut self, next: Vec<Bucket<K, V>>) {
        let old = core::mem::replace(&mut self.buckets, next);
        self.deleted = 0;
        for bucket in old {
            if let Bucket::Full(hash, key, value) = bucket {
                let index = self.vacant(hash);
                self.buckets[index] = Bucket::Full(hash, key, value);
            }
        }
    }
    pub fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), crate::alloc_crate::collections::TryReserveError> {
        fn overflow() -> crate::alloc_crate::collections::TryReserveError {
            // Obtain the standard capacity error without exposing alloc's private constructors.
            Vec::<u8>::new().try_reserve(usize::MAX).unwrap_err()
        }
        let required = self.len.checked_add(additional).ok_or_else(overflow)?;
        let mut size = self.buckets.len().max(8);
        while size / 4 * 3 < required {
            size = size.checked_mul(2).ok_or_else(overflow)?;
        }
        if size != self.buckets.len()
            || self
                .len
                .saturating_add(self.deleted)
                .saturating_add(additional)
                > size / 4 * 3
        {
            let mut next = Vec::new();
            next.try_reserve_exact(size)?;
            next.resize_with(size, || Bucket::Empty);
            self.replace_buckets(next);
        }
        Ok(())
    }
    pub fn reserve(&mut self, additional: usize) {
        let required = self.len.checked_add(additional).expect("capacity overflow");
        let mut size = self.buckets.len().max(8);
        while size / 4 * 3 < required {
            size = size.checked_mul(2).expect("capacity overflow");
        }
        if size != self.buckets.len() || self.len + self.deleted + additional > size / 4 * 3 {
            self.rehash(size);
        }
    }
    fn insert_vacant(&mut self, index: usize, hash: u64, key: K, value: V) -> &mut V {
        VacantEntry {
            table: self.entry_table(),
            index,
            hash,
            key,
        }
        .insert(value)
    }
}

impl<K, V, S: Default> Default for HashMap<K, V, S> {
    fn default() -> Self {
        Self::with_hasher(S::default())
    }
}

impl<K: Eq + Hash, V, S: BuildHasher> HashMap<K, V, S> {
    /// Shrinks the table as far as its current entries allow.
    pub fn shrink_to_fit(&mut self) {
        self.shrink_to(0);
    }

    /// Shrinks the table while retaining space for at least `min_capacity` entries.
    pub fn shrink_to(&mut self, min_capacity: usize) {
        let required = self.len.max(min_capacity);
        if required >= self.capacity() {
            return;
        }
        if required == 0 {
            self.buckets = Vec::new();
            self.deleted = 0;
            return;
        }
        let mut size = 8;
        while size / 4 * 3 < required {
            size *= 2;
        }
        if size < self.buckets.len() {
            self.rehash(size);
        }
    }

    fn find<Q: ?Sized + Eq>(&self, hash: u64, key: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
    {
        if self.buckets.is_empty() {
            return None;
        }
        let mut index = hash as usize & (self.buckets.len() - 1);
        loop {
            match &self.buckets[index] {
                Bucket::Empty => return None,
                Bucket::Full(stored, k, _) if *stored == hash && k.borrow() == key => {
                    return Some(index);
                }
                _ => {}
            }
            index = (index + 1) & (self.buckets.len() - 1);
        }
    }
    pub fn get<Q: ?Sized + Hash + Eq>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.get_key_value(key).map(|(_, value)| value)
    }
    pub fn get_key_value<Q: ?Sized + Hash + Eq>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        let index = self.find(self.hash_builder.hash_one(key), key)?;
        match &self.buckets[index] {
            Bucket::Full(_, key, value) => Some((key, value)),
            _ => unreachable!(),
        }
    }
    pub fn get_mut<Q: ?Sized + Hash + Eq>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let index = self.find(self.hash_builder.hash_one(key), key)?;
        match &mut self.buckets[index] {
            Bucket::Full(_, _, value) => Some(value),
            _ => unreachable!(),
        }
    }
    /// Returns mutable references to distinct values in the requested order.
    ///
    /// Panics if two keys refer to the same entry.
    pub fn get_disjoint_mut<Q: ?Sized + Hash + Eq, const N: usize>(
        &mut self,
        keys: [&Q; N],
    ) -> [Option<&mut V>; N]
    where
        K: Borrow<Q>,
    {
        let indices = self.indices(keys);
        for (position, index) in indices.iter().enumerate() {
            if index.is_some() && indices[..position].contains(index) {
                panic!("duplicate keys found");
            }
        }
        // SAFETY: the indices come from this table and every occupied index is distinct.
        unsafe { self.values_at(indices) }
    }
    /// Returns mutable references to the requested values.
    ///
    /// # Safety
    ///
    /// No two keys may refer to the same entry.
    pub unsafe fn get_disjoint_unchecked_mut<Q: ?Sized + Hash + Eq, const N: usize>(
        &mut self,
        keys: [&Q; N],
    ) -> [Option<&mut V>; N]
    where
        K: Borrow<Q>,
    {
        let indices = self.indices(keys);
        // SAFETY: the indices come from this table and the caller ensures uniqueness.
        unsafe { self.values_at(indices) }
    }
    fn indices<Q: ?Sized + Hash + Eq, const N: usize>(&self, keys: [&Q; N]) -> [Option<usize>; N]
    where
        K: Borrow<Q>,
    {
        keys.map(|key| self.find(self.hash_builder.hash_one(key), key))
    }
    unsafe fn values_at<const N: usize>(
        &mut self,
        indices: [Option<usize>; N],
    ) -> [Option<&mut V>; N] {
        let buckets = self.buckets.as_mut_ptr();
        indices.map(|index| {
            let index = index?;
            // SAFETY: each supplied index is occupied, in bounds and unique.
            match unsafe { &mut *buckets.add(index) } {
                Bucket::Full(_, _, value) => Some(value),
                _ => unreachable!(),
            }
        })
    }
    pub fn contains_key<Q: ?Sized + Hash + Eq>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.get(key).is_some()
    }
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        let hash = self.hash_builder.hash_one(&key);
        if let Some(index) = self.find(hash, &key)
            && let Bucket::Full(_, _, old) = &mut self.buckets[index]
        {
            return Some(core::mem::replace(old, value));
        }
        self.reserve(1);
        let index = self.vacant(hash);
        self.insert_vacant(index, hash, key, value);
        None
    }
    pub(super) fn replace_key(&mut self, key: K, value: V) -> Option<K> {
        let hash = self.hash_builder.hash_one(&key);
        if let Some(index) = self.find(hash, &key)
            && let Bucket::Full(_, stored, _) = &mut self.buckets[index]
        {
            return Some(core::mem::replace(stored, key));
        }
        self.reserve(1);
        let index = self.vacant(hash);
        self.insert_vacant(index, hash, key, value);
        None
    }
    pub fn remove<Q: ?Sized + Hash + Eq>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        self.remove_entry(key).map(|(_, value)| value)
    }
    pub fn remove_entry<Q: ?Sized + Hash + Eq>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        let index = self.find(self.hash_builder.hash_one(key), key)?;
        Some(self.entry_table().remove(index))
    }
    pub fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        let hash = self.hash_builder.hash_one(&key);
        if let Some(index) = self.find(hash, &key) {
            Entry::Occupied(OccupiedEntry {
                table: self.entry_table(),
                index,
            })
        } else {
            self.reserve(1);
            let index = self.vacant(hash);
            Entry::Vacant(VacantEntry {
                table: self.entry_table(),
                index,
                hash,
                key,
            })
        }
    }
}

impl<K: Eq + Hash, V, S: BuildHasher + Default> FromIterator<(K, V)> for HashMap<K, V, S> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut map = Self::default();
        map.extend(iter);
        map
    }
}
impl<K: Eq + Hash, V, const N: usize> From<[(K, V); N]> for HashMap<K, V, RandomState> {
    fn from(values: [(K, V); N]) -> Self {
        values.into_iter().collect()
    }
}
impl<K: Eq + Hash, V, S: BuildHasher> Extend<(K, V)> for HashMap<K, V, S> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        for (key, value) in iter {
            self.insert(key, value);
        }
    }
}
impl<K: Eq + Hash, V: PartialEq, S: BuildHasher> PartialEq for HashMap<K, V, S> {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len
            && self
                .iter()
                .all(|(key, value)| other.get(key) == Some(value))
    }
}
impl<K: Eq + Hash, V: Eq, S: BuildHasher> Eq for HashMap<K, V, S> {}
impl<K: core::fmt::Debug, V: core::fmt::Debug, S> core::fmt::Debug for HashMap<K, V, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}
impl<K: Eq + Hash + Borrow<Q>, V, S: BuildHasher, Q: ?Sized + Eq + Hash> Index<&Q>
    for HashMap<K, V, S>
{
    type Output = V;
    fn index(&self, key: &Q) -> &V {
        self.get(key).expect("no entry found for key")
    }
}

// Entry operations do not use the hasher. Borrow only table storage and
// counters so the public entry types are independent of HashMap's S.
struct EntryTable<'a, K, V> {
    buckets: &'a mut Vec<Bucket<K, V>>,
    len: &'a mut usize,
    deleted: &'a mut usize,
}
impl<'a, K, V> EntryTable<'a, K, V> {
    fn insert(&mut self, index: usize, hash: u64, key: K, value: V) {
        if matches!(self.buckets[index], Bucket::Deleted) {
            *self.deleted -= 1;
        }
        self.buckets[index] = Bucket::Full(hash, key, value);
        *self.len += 1;
    }
    fn remove(&mut self, index: usize) -> (K, V) {
        *self.len -= 1;
        *self.deleted += 1;
        match core::mem::replace(&mut self.buckets[index], Bucket::Deleted) {
            Bucket::Full(_, key, value) => (key, value),
            _ => unreachable!(),
        }
    }
}
pub enum Entry<'a, K, V> {
    Occupied(OccupiedEntry<'a, K, V>),
    Vacant(VacantEntry<'a, K, V>),
}
pub struct OccupiedEntry<'a, K, V> {
    table: EntryTable<'a, K, V>,
    index: usize,
}
pub struct VacantEntry<'a, K, V> {
    table: EntryTable<'a, K, V>,
    index: usize,
    hash: u64,
    key: K,
}
impl<'a, K, V> Entry<'a, K, V> {
    /// Sets the entry's value and returns the occupied entry.
    pub fn insert_entry(self, value: V) -> OccupiedEntry<'a, K, V> {
        match self {
            Self::Occupied(mut entry) => {
                entry.insert(value);
                entry
            }
            Self::Vacant(entry) => entry.insert_entry(value),
        }
    }

    pub fn or_insert(self, default: V) -> &'a mut V {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => entry.insert(default),
        }
    }
    pub fn or_insert_with<F: FnOnce() -> V>(self, default: F) -> &'a mut V {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => entry.insert(default()),
        }
    }
    /// Inserts a value computed from the key if the entry is vacant.
    pub fn or_insert_with_key<F: FnOnce(&K) -> V>(self, default: F) -> &'a mut V {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => {
                let value = default(entry.key());
                entry.insert(value)
            }
        }
    }
    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        self.or_insert_with(V::default)
    }
    pub fn and_modify<F: FnOnce(&mut V)>(mut self, f: F) -> Self {
        if let Self::Occupied(entry) = &mut self {
            f(entry.get_mut());
        }
        self
    }
    pub fn key(&self) -> &K {
        match self {
            Self::Occupied(entry) => entry.key(),
            Self::Vacant(entry) => &entry.key,
        }
    }
}
impl<'a, K, V> OccupiedEntry<'a, K, V> {
    pub fn key(&self) -> &K {
        match &self.table.buckets[self.index] {
            Bucket::Full(_, key, _) => key,
            _ => unreachable!(),
        }
    }
    pub fn get(&self) -> &V {
        match &self.table.buckets[self.index] {
            Bucket::Full(_, _, value) => value,
            _ => unreachable!(),
        }
    }
    pub fn get_mut(&mut self) -> &mut V {
        match &mut self.table.buckets[self.index] {
            Bucket::Full(_, _, value) => value,
            _ => unreachable!(),
        }
    }
    pub fn into_mut(self) -> &'a mut V {
        match &mut self.table.buckets[self.index] {
            Bucket::Full(_, _, value) => value,
            _ => unreachable!(),
        }
    }
    pub fn insert(&mut self, value: V) -> V {
        core::mem::replace(self.get_mut(), value)
    }
    pub fn remove_entry(mut self) -> (K, V) {
        self.table.remove(self.index)
    }
    pub fn remove(self) -> V {
        self.remove_entry().1
    }
}
impl<'a, K, V> VacantEntry<'a, K, V> {
    pub fn key(&self) -> &K {
        &self.key
    }
    pub fn into_key(self) -> K {
        self.key
    }
    pub fn insert(self, value: V) -> &'a mut V {
        self.insert_entry(value).into_mut()
    }

    /// Inserts a value and returns the newly occupied entry.
    pub fn insert_entry(mut self, value: V) -> OccupiedEntry<'a, K, V> {
        self.table.insert(self.index, self.hash, self.key, value);
        OccupiedEntry {
            table: self.table,
            index: self.index,
        }
    }
}

pub struct Iter<'a, K, V> {
    inner: slice::Iter<'a, Bucket<K, V>>,
    remaining: usize,
}
impl<K, V> Default for Iter<'_, K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
            remaining: 0,
        }
    }
}
impl<'a, K, V> Clone for Iter<'a, K, V> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            remaining: self.remaining,
        }
    }
}
impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);
    fn next(&mut self) -> Option<Self::Item> {
        for bucket in self.inner.by_ref() {
            if let Bucket::Full(_, key, value) = bucket {
                self.remaining -= 1;
                return Some((key, value));
            }
        }
        None
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}
impl<K, V> ExactSizeIterator for Iter<'_, K, V> {}
impl<K, V> FusedIterator for Iter<'_, K, V> {}
pub struct IterMut<'a, K, V> {
    inner: slice::IterMut<'a, Bucket<K, V>>,
    remaining: usize,
}
impl<K, V> Default for IterMut<'_, K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
            remaining: 0,
        }
    }
}
impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);
    fn next(&mut self) -> Option<Self::Item> {
        for bucket in self.inner.by_ref() {
            if let Bucket::Full(_, key, value) = bucket {
                self.remaining -= 1;
                return Some((key, value));
            }
        }
        None
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}
impl<K, V> ExactSizeIterator for IterMut<'_, K, V> {}
impl<K, V> FusedIterator for IterMut<'_, K, V> {}
pub struct IntoIter<K, V> {
    inner: VecIntoIter<Bucket<K, V>>,
    remaining: usize,
}
impl<K, V> IntoIter<K, V> {
    pub(super) fn remaining_entries(&self) -> impl Iterator<Item = (&K, &V)> {
        self.inner
            .as_slice()
            .iter()
            .filter_map(|bucket| match bucket {
                Bucket::Full(_, key, value) => Some((key, value)),
                _ => None,
            })
    }
}
impl<K, V> Default for IntoIter<K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
            remaining: 0,
        }
    }
}
impl<K, V> Iterator for IntoIter<K, V> {
    type Item = (K, V);
    fn next(&mut self) -> Option<Self::Item> {
        for bucket in self.inner.by_ref() {
            if let Bucket::Full(_, key, value) = bucket {
                self.remaining -= 1;
                return Some((key, value));
            }
        }
        None
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}
impl<K, V> ExactSizeIterator for IntoIter<K, V> {}
impl<K, V> FusedIterator for IntoIter<K, V> {}
impl<K, V, S> IntoIterator for HashMap<K, V, S> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V>;
    fn into_iter(self) -> Self::IntoIter {
        IntoIter {
            inner: self.buckets.into_iter(),
            remaining: self.len,
        }
    }
}
impl<'a, K, V, S> IntoIterator for &'a HashMap<K, V, S> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
impl<'a, K, V, S> IntoIterator for &'a mut HashMap<K, V, S> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = IterMut<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

pub struct Keys<'a, K, V> {
    inner: Iter<'a, K, V>,
}
impl<K, V> Default for Keys<'_, K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
        }
    }
}
impl<K, V> Clone for Keys<'_, K, V> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}
impl<K: core::fmt::Debug, V> core::fmt::Debug for Keys<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}
impl<'a, K, V> Iterator for Keys<'a, K, V> {
    type Item = &'a K;
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(key, _)| key)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<K, V> ExactSizeIterator for Keys<'_, K, V> {}
impl<K, V> FusedIterator for Keys<'_, K, V> {}
pub struct Values<'a, K, V> {
    inner: Iter<'a, K, V>,
}
impl<K, V> Default for Values<'_, K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
        }
    }
}
impl<K, V> Clone for Values<'_, K, V> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}
impl<'a, K, V> Iterator for Values<'a, K, V> {
    type Item = &'a V;
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(_, value)| value)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<K, V> ExactSizeIterator for Values<'_, K, V> {}
impl<K, V> FusedIterator for Values<'_, K, V> {}
impl<K, V: core::fmt::Debug> core::fmt::Debug for Values<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}
pub struct ValuesMut<'a, K, V> {
    inner: IterMut<'a, K, V>,
}
impl<K, V> Default for ValuesMut<'_, K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
        }
    }
}
impl<'a, K, V> Iterator for ValuesMut<'a, K, V> {
    type Item = &'a mut V;
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(_, value)| value)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<K, V> ExactSizeIterator for ValuesMut<'_, K, V> {}
impl<K, V> FusedIterator for ValuesMut<'_, K, V> {}
impl<K, V: core::fmt::Debug> core::fmt::Debug for ValuesMut<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list()
            .entries(
                self.inner
                    .inner
                    .as_slice()
                    .iter()
                    .filter_map(|bucket| match bucket {
                        Bucket::Full(_, _, value) => Some(value),
                        _ => None,
                    }),
            )
            .finish()
    }
}
pub struct Drain<'a, K, V> {
    /// The map's table, whose buckets are emptied up to `cursor`. The map has
    /// none meanwhile, so that it stays valid if this is leaked.
    buckets: ManuallyDrop<Vec<Bucket<K, V>>>,
    cursor: usize,
    remaining: usize,
    deleted: usize,
    /// Where the empty table goes back to.
    home: &'a mut Vec<Bucket<K, V>>,
}
impl<K, V> Drain<'_, K, V> {
    pub(super) fn remaining_entries(&self) -> impl Iterator<Item = (&K, &V)> {
        self.buckets[self.cursor..]
            .iter()
            .filter_map(|bucket| match bucket {
                Bucket::Full(_, key, value) => Some((key, value)),
                _ => None,
            })
    }
}
impl<K, V> Iterator for Drain<'_, K, V> {
    type Item = (K, V);
    fn next(&mut self) -> Option<(K, V)> {
        while self.remaining + self.deleted != 0 {
            let bucket = &mut self.buckets[self.cursor];
            self.cursor += 1;
            match bucket {
                Bucket::Empty => {}
                Bucket::Deleted => {
                    *bucket = Bucket::Empty;
                    self.deleted -= 1;
                }
                Bucket::Full(..) => {
                    self.remaining -= 1;
                    if let Bucket::Full(_, key, value) = core::mem::replace(bucket, Bucket::Empty) {
                        return Some((key, value));
                    }
                }
            }
        }
        None
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}
impl<K, V> Drop for Drain<'_, K, V> {
    fn drop(&mut self) {
        // If an entry's destructor unwinds, the table and the entries after
        // it are leaked, as rustc's are.
        self.for_each(drop);
        *self.home = core::mem::take(&mut *self.buckets);
    }
}
impl<K, V> ExactSizeIterator for Drain<'_, K, V> {}
impl<K, V> FusedIterator for Drain<'_, K, V> {}

pub(super) struct ExtractState<'a, K, V> {
    table: EntryTable<'a, K, V>,
    cursor: usize,
    remaining: usize,
}

impl<K, V> ExtractState<'_, K, V> {
    pub(super) fn next(&mut self, mut pred: impl FnMut(&K, &mut V) -> bool) -> Option<(K, V)> {
        while self.remaining != 0 {
            let index = self.cursor;
            self.cursor += 1;
            if let Bucket::Full(_, key, value) = &mut self.table.buckets[index] {
                self.remaining -= 1;
                if pred(key, value) {
                    return Some(self.table.remove(index));
                }
            }
        }
        None
    }

    pub(super) fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.remaining))
    }
}

/// A lazy iterator removing selected entries of a hash map.
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct ExtractIf<'a, K, V, F> {
    state: ExtractState<'a, K, V>,
    pred: F,
}

impl<K, V, F: FnMut(&K, &mut V) -> bool> Iterator for ExtractIf<'_, K, V, F> {
    type Item = (K, V);

    fn next(&mut self) -> Option<Self::Item> {
        self.state.next(&mut self.pred)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.state.size_hint()
    }
}

impl<K, V, F: FnMut(&K, &mut V) -> bool> FusedIterator for ExtractIf<'_, K, V, F> {}

impl<K: core::fmt::Debug, V: core::fmt::Debug, F> core::fmt::Debug for ExtractIf<'_, K, V, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ExtractIf").finish_non_exhaustive()
    }
}

pub struct IntoKeys<K, V> {
    inner: IntoIter<K, V>,
}
impl<K, V> Default for IntoKeys<K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
        }
    }
}
impl<K: core::fmt::Debug, V> core::fmt::Debug for IntoKeys<K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list()
            .entries(self.inner.remaining_entries().map(|(key, _)| key))
            .finish()
    }
}
impl<K, V> Iterator for IntoKeys<K, V> {
    type Item = K;
    fn next(&mut self) -> Option<K> {
        self.inner.next().map(|(key, _)| key)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<K, V> ExactSizeIterator for IntoKeys<K, V> {}
impl<K, V> FusedIterator for IntoKeys<K, V> {}
pub struct IntoValues<K, V> {
    inner: IntoIter<K, V>,
}
impl<K, V> Default for IntoValues<K, V> {
    fn default() -> Self {
        Self {
            inner: Default::default(),
        }
    }
}
impl<K, V: core::fmt::Debug> core::fmt::Debug for IntoValues<K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list()
            .entries(self.inner.remaining_entries().map(|(_, value)| value))
            .finish()
    }
}
impl<K, V> Iterator for IntoValues<K, V> {
    type Item = V;
    fn next(&mut self) -> Option<V> {
        self.inner.next().map(|(_, value)| value)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}
impl<K, V> ExactSizeIterator for IntoValues<K, V> {}
impl<K, V> FusedIterator for IntoValues<K, V> {}

impl<'a, K: 'a + Copy + Eq + Hash, V: 'a + Copy, S: BuildHasher> Extend<(&'a K, &'a V)>
    for HashMap<K, V, S>
{
    fn extend<I: IntoIterator<Item = (&'a K, &'a V)>>(&mut self, iter: I) {
        for (&key, &value) in iter {
            self.insert(key, value);
        }
    }
}

impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for Entry<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Occupied(entry) => f.debug_tuple("Entry").field(entry).finish(),
            Self::Vacant(entry) => f.debug_tuple("Entry").field(entry).finish(),
        }
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for OccupiedEntry<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("OccupiedEntry")
            .field("key", self.key())
            .field("value", self.get())
            .finish_non_exhaustive()
    }
}
impl<K: core::fmt::Debug, V> core::fmt::Debug for VacantEntry<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("VacantEntry").field(self.key()).finish()
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for Iter<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for IterMut<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list()
            .entries(self.inner.as_slice().iter().filter_map(|b| match b {
                Bucket::Full(_, k, v) => Some((k, v)),
                _ => None,
            }))
            .finish()
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for IntoIter<K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.remaining_entries()).finish()
    }
}
impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for Drain<'_, K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.remaining_entries()).finish()
    }
}
