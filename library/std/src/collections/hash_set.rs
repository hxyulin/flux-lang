//! Sets sharing the map's hashing, collision and ownership rules.
use super::hash_map::{self, HashMap};
use core::borrow::Borrow;
use core::hash::{BuildHasher, Hash};
use core::iter::{Chain, FusedIterator};

#[derive(Clone)]
pub struct HashSet<T, S = crate::hash::RandomState> { map: HashMap<T, (), S> }
impl<T> HashSet<T, crate::hash::RandomState> {
    pub fn new() -> Self { Self::with_hasher(crate::hash::RandomState::new()) }
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_capacity_and_hasher(capacity, crate::hash::RandomState::new())
    }
}
impl<T, S> HashSet<T, S> {
    pub fn with_capacity_and_hasher(capacity: usize, hasher: S) -> Self {
        Self { map: HashMap::with_capacity_and_hasher(capacity, hasher) }
    }
    pub const fn with_hasher(hasher: S) -> Self { Self { map: HashMap::with_hasher(hasher) } }
    pub fn len(&self) -> usize { self.map.len() }
    pub fn is_empty(&self) -> bool { self.map.is_empty() }
    pub fn capacity(&self) -> usize { self.map.capacity() }
    pub fn hasher(&self) -> &S { self.map.hasher() }
    pub fn clear(&mut self) { self.map.clear(); }
    pub fn iter(&self) -> Iter<'_, T> { Iter { inner: self.map.keys() } }
    pub fn retain<F: FnMut(&T) -> bool>(&mut self, mut f: F) { self.map.retain(|key, _| f(key)); }
    /// Lazily removes elements accepted by the predicate.
    pub fn extract_if<F: FnMut(&T) -> bool>(&mut self, pred: F) -> ExtractIf<'_, T, F> {
        ExtractIf { state: self.map.extract_state(), pred }
    }
    /// Removes every element, keeping the capacity, and yields them.
    pub fn drain(&mut self) -> Drain<'_, T> { Drain { inner: self.map.drain() } }
}
impl<T, S: Default> Default for HashSet<T, S> {
    fn default() -> Self { Self::with_hasher(S::default()) }
}
impl<T: Eq + Hash, S: BuildHasher> HashSet<T, S> {
    pub fn reserve(&mut self, additional: usize) { self.map.reserve(additional); }
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), super::TryReserveError> {
        self.map.try_reserve(additional)
    }
    pub fn shrink_to_fit(&mut self) { self.map.shrink_to_fit(); }
    pub fn shrink_to(&mut self, min_capacity: usize) { self.map.shrink_to(min_capacity); }
    pub fn insert(&mut self, value: T) -> bool { self.map.insert(value, ()).is_none() }
    /// Inserts a value and returns the previously stored equal value, if any.
    pub fn replace(&mut self, value: T) -> Option<T> {
        self.map.replace_key(value, ())
    }
    pub fn contains<Q: ?Sized + Eq + Hash>(&self, value: &Q) -> bool where T: Borrow<Q> {
        self.map.contains_key(value)
    }
    pub fn get<Q: ?Sized + Eq + Hash>(&self, value: &Q) -> Option<&T> where T: Borrow<Q> {
        self.map.get_key_value(value).map(|(key, _)| key)
    }
    pub fn remove<Q: ?Sized + Eq + Hash>(&mut self, value: &Q) -> bool where T: Borrow<Q> {
        self.map.remove(value).is_some()
    }
    pub fn take<Q: ?Sized + Eq + Hash>(&mut self, value: &Q) -> Option<T> where T: Borrow<Q> {
        self.map.remove_entry(value).map(|(key, _)| key)
    }
    pub fn is_subset(&self, other: &Self) -> bool { self.iter().all(|value| other.contains(value)) }
    pub fn is_superset(&self, other: &Self) -> bool { other.is_subset(self) }
    pub fn is_disjoint(&self, other: &Self) -> bool { self.iter().all(|value| !other.contains(value)) }

    /// Iterates over the values in this set that are absent from `other`.
    pub fn difference<'a>(&'a self, other: &'a Self) -> Difference<'a, T, S> {
        Difference { iter: self.iter(), other }
    }

    /// Iterates over the values present in both sets.
    pub fn intersection<'a>(&'a self, other: &'a Self) -> Intersection<'a, T, S> {
        let (smaller, larger) = if self.len() <= other.len() { (self, other) } else { (other, self) };
        Intersection { iter: smaller.iter(), other: larger }
    }

    /// Iterates over the values present in either set, yielding each value once.
    pub fn union<'a>(&'a self, other: &'a Self) -> Union<'a, T, S> {
        let (larger, smaller) = if self.len() >= other.len() { (self, other) } else { (other, self) };
        Union { iter: larger.iter().chain(smaller.difference(larger)) }
    }

    /// Iterates over the values present in exactly one of the sets.
    pub fn symmetric_difference<'a>(&'a self, other: &'a Self) -> SymmetricDifference<'a, T, S> {
        SymmetricDifference { iter: self.difference(other).chain(other.difference(self)) }
    }
}
impl<T: Eq + Hash, S: BuildHasher> PartialEq for HashSet<T, S> {
    fn eq(&self, other: &Self) -> bool { self.len() == other.len() && self.is_subset(other) }
}
impl<T: Eq + Hash, S: BuildHasher> Eq for HashSet<T, S> {}
impl<T: core::fmt::Debug, S> core::fmt::Debug for HashSet<T, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_set().entries(self.iter()).finish() }
}
impl<T: Eq + Hash, S: BuildHasher + Default> FromIterator<T> for HashSet<T, S> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self { let mut set = Self::default(); set.extend(iter); set }
}
impl<T: Eq + Hash, S: BuildHasher> Extend<T> for HashSet<T, S> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        self.map.extend(iter.into_iter().map(|value| (value, ())));
    }
}
pub struct Iter<'a, T> { inner: hash_map::Keys<'a, T, ()> }
impl<T> Default for Iter<'_, T> {
    fn default() -> Self { Self { inner: Default::default() } }
}
impl<T: core::fmt::Debug> core::fmt::Debug for Iter<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(&self.inner, f)
    }
}
impl<T> Clone for Iter<'_, T> {
    fn clone(&self) -> Self { Self { inner: self.inner.clone() } }
}
impl<'a, T> Iterator for Iter<'a, T> {
    type Item = &'a T;
    fn next(&mut self) -> Option<Self::Item> { self.inner.next() }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}
impl<T> ExactSizeIterator for Iter<'_, T> {}
impl<T> FusedIterator for Iter<'_, T> {}

/// Elements of one set that do not occur in the other.
pub struct Difference<'a, T, S> {
    iter: Iter<'a, T>,
    other: &'a HashSet<T, S>,
}

impl<T, S> Clone for Difference<'_, T, S> {
    fn clone(&self) -> Self {
        Self { iter: self.iter.clone(), other: self.other }
    }
}

impl<'a, T: Eq + Hash, S: BuildHasher> Iterator for Difference<'a, T, S> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(value) = self.iter.next() {
            if !self.other.contains(value) {
                return Some(value);
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.iter.len()))
    }
}

impl<T: Eq + Hash, S: BuildHasher> FusedIterator for Difference<'_, T, S> {}

impl<T: Eq + Hash + core::fmt::Debug, S: BuildHasher> core::fmt::Debug for Difference<'_, T, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}

/// The elements shared by two sets.
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct Intersection<'a, T, S> {
    iter: Iter<'a, T>,
    other: &'a HashSet<T, S>,
}

impl<T, S> Clone for Intersection<'_, T, S> {
    fn clone(&self) -> Self {
        Self { iter: self.iter.clone(), other: self.other }
    }
}

impl<'a, T: Eq + Hash, S: BuildHasher> Iterator for Intersection<'a, T, S> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        self.iter.find(|value| self.other.contains(*value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.iter.len()))
    }
}

impl<T: Eq + Hash, S: BuildHasher> FusedIterator for Intersection<'_, T, S> {}

impl<T: Eq + Hash + core::fmt::Debug, S: BuildHasher> core::fmt::Debug for Intersection<'_, T, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}

/// The elements present in either set.
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct Union<'a, T, S> {
    iter: Chain<Iter<'a, T>, Difference<'a, T, S>>,
}

impl<T, S> Clone for Union<'_, T, S> {
    fn clone(&self) -> Self {
        Self { iter: self.iter.clone() }
    }
}

impl<'a, T: Eq + Hash, S: BuildHasher> Iterator for Union<'a, T, S> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        self.iter.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}

impl<T: Eq + Hash, S: BuildHasher> FusedIterator for Union<'_, T, S> {}

impl<T: Eq + Hash + core::fmt::Debug, S: BuildHasher> core::fmt::Debug for Union<'_, T, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}

/// The elements present in exactly one of two sets.
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct SymmetricDifference<'a, T, S> {
    iter: Chain<Difference<'a, T, S>, Difference<'a, T, S>>,
}

impl<T, S> Clone for SymmetricDifference<'_, T, S> {
    fn clone(&self) -> Self {
        Self { iter: self.iter.clone() }
    }
}

impl<'a, T: Eq + Hash, S: BuildHasher> Iterator for SymmetricDifference<'a, T, S> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        self.iter.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}

impl<T: Eq + Hash, S: BuildHasher> FusedIterator for SymmetricDifference<'_, T, S> {}

impl<T: Eq + Hash + core::fmt::Debug, S: BuildHasher> core::fmt::Debug for SymmetricDifference<'_, T, S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}

/// A lazy iterator removing selected elements of a hash set.
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct ExtractIf<'a, T, F> {
    state: hash_map::ExtractState<'a, T, ()>,
    pred: F,
}

impl<T, F: FnMut(&T) -> bool> Iterator for ExtractIf<'_, T, F> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        let pred = &mut self.pred;
        self.state.next(|value, _| pred(value)).map(|(value, _)| value)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.state.size_hint()
    }
}

impl<T, F: FnMut(&T) -> bool> FusedIterator for ExtractIf<'_, T, F> {}

impl<T: core::fmt::Debug, F> core::fmt::Debug for ExtractIf<'_, T, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ExtractIf").finish_non_exhaustive()
    }
}

pub struct Drain<'a, T> { inner: hash_map::Drain<'a, T, ()> }
impl<T: core::fmt::Debug> core::fmt::Debug for Drain<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.inner.remaining_entries().map(|(key, _)| key)).finish()
    }
}
impl<T> Iterator for Drain<'_, T> {
    type Item = T;
    fn next(&mut self) -> Option<T> { self.inner.next().map(|(key, _)| key) }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}
impl<T> ExactSizeIterator for Drain<'_, T> {}
impl<T> FusedIterator for Drain<'_, T> {}
pub struct IntoIter<T> { inner: hash_map::IntoIter<T, ()> }
impl<T> Default for IntoIter<T> {
    fn default() -> Self { Self { inner: Default::default() } }
}
impl<T: core::fmt::Debug> core::fmt::Debug for IntoIter<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.inner.remaining_entries().map(|(key, _)| key)).finish()
    }
}
impl<T> Iterator for IntoIter<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> { self.inner.next().map(|(key, _)| key) }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}
impl<T> ExactSizeIterator for IntoIter<T> {}
impl<T> FusedIterator for IntoIter<T> {}
impl<T, S> IntoIterator for HashSet<T, S> {
    type Item = T; type IntoIter = IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter { IntoIter { inner: self.map.into_iter() } }
}
impl<'a, T, S> IntoIterator for &'a HashSet<T, S> {
    type Item = &'a T; type IntoIter = Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter { self.iter() }
}

impl<'a,T: 'a+Copy+Eq+Hash,S:BuildHasher> Extend<&'a T> for HashSet<T,S> {
    fn extend<I:IntoIterator<Item=&'a T>>(&mut self,iter:I) {self.extend(iter.into_iter().copied());}
}

impl<T:Eq+Hash,const N:usize> From<[T;N]> for HashSet<T> {
    fn from(values:[T;N])->Self {values.into_iter().collect()}
}

impl<T:Eq+Hash+Clone,S:BuildHasher+Default> core::ops::BitOr<&HashSet<T,S>> for &HashSet<T,S>{
 type Output=HashSet<T,S>;
 fn bitor(self,other:&HashSet<T,S>)->Self::Output{let mut result=HashSet::default();for value in self{if true{result.insert(value.clone());}}for value in other {result.insert(value.clone());}result}
}

impl<T:Eq+Hash+Clone,S:BuildHasher+Default> core::ops::BitAnd<&HashSet<T,S>> for &HashSet<T,S>{
 type Output=HashSet<T,S>;
 fn bitand(self,other:&HashSet<T,S>)->Self::Output{let mut result=HashSet::default();for value in self{if other.contains(value){result.insert(value.clone());}}result}
}

impl<T:Eq+Hash+Clone,S:BuildHasher+Default> core::ops::Sub<&HashSet<T,S>> for &HashSet<T,S>{
 type Output=HashSet<T,S>;
 fn sub(self,other:&HashSet<T,S>)->Self::Output{self.difference(other).cloned().collect()}
}

impl<T:Eq+Hash+Clone,S:BuildHasher+Default> core::ops::BitXor<&HashSet<T,S>> for &HashSet<T,S>{
 type Output=HashSet<T,S>;
 fn bitxor(self,other:&HashSet<T,S>)->Self::Output{let mut result=HashSet::default();for value in self{if !other.contains(value){result.insert(value.clone());}}for value in other {if !self.contains(value){result.insert(value.clone());}}result}
}
