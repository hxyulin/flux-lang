//! Ordered set storage shares the map's balanced tree and key ownership.
use super::btree_map;
use super::BTreeMap;
use core::borrow::Borrow;
use core::hash::{Hash, Hasher};
use core::iter::Peekable;
use core::ops::RangeBounds;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SetValZST;

pub struct BTreeSet<T> {
    map: BTreeMap<T, SetValZST>,
}

impl<T> BTreeSet<T> {
    pub const fn new() -> Self { Self { map: BTreeMap::new() } }
    pub fn len(&self) -> usize { self.map.len() }
    pub fn is_empty(&self) -> bool { self.map.is_empty() }
    pub fn clear(&mut self) { self.map.clear(); }
    pub fn iter(&self) -> Iter<'_, T> { Iter { inner: self.map.iter() } }
    pub fn contains<Q: ?Sized>(&self, value: &Q) -> bool
    where T: Borrow<Q> + Ord, Q: Ord {
        self.map.contains_key(value)
    }
    /// Borrows the stored element equal to `value`.
    pub fn get<Q: ?Sized>(&self, value: &Q) -> Option<&T>
    where T: Borrow<Q> + Ord, Q: Ord {
        self.map.get_key_value(value).map(|(key, _)| key)
    }
}
impl<T: Ord> BTreeSet<T> {
    /// Borrows the elements within the given bounds in ascending order.
    pub fn range<Q: ?Sized, R>(&self, range: R) -> Range<'_, T>
    where T: Borrow<Q>, Q: Ord, R: RangeBounds<Q> {
        Range { iter: self.map.range::<Q, R>(range) }
    }

    /// Moves all elements from `other` into this set, leaving `other` empty.
    /// Equal elements already in this set keep their identity.
    pub fn append(&mut self, other: &mut Self) {
        self.map.append(&mut other.map);
    }

    /// Borrows the smallest element without removing it.
    pub fn first(&self) -> Option<&T> { self.map.first_key_value().map(|(key, _)| key) }
    /// Borrows the largest element without removing it.
    pub fn last(&self) -> Option<&T> { self.map.last_key_value().map(|(key, _)| key) }
    /// Whether the sets have no elements in common.
    pub fn is_disjoint(&self, other: &Self) -> bool { self.intersection(other).next().is_none() }
    /// Whether every element in this set is also in `other`.
    pub fn is_subset(&self, other: &Self) -> bool {
        self.len() <= other.len() && self.difference(other).next().is_none()
    }
    /// Whether this set contains every element in `other`.
    pub fn is_superset(&self, other: &Self) -> bool {
        other.is_subset(self)
    }
    /// Visits the elements of this set that are absent from `other` in order.
    pub fn difference<'a>(&'a self, other: &'a Self) -> Difference<'a, T> {
        let mut left = self.iter();
        Difference(match Overlap::new(self, other) {
            Overlap::None => DifferenceInner::Iterate(left),
            Overlap::First => {
                left.next();
                DifferenceInner::Iterate(left)
            }
            Overlap::Last => {
                left.next_back();
                DifferenceInner::Iterate(left)
            }
            Overlap::Many if self.len() <= other.len() / SEARCH_RATIO => {
                DifferenceInner::Search { self_iter: left, other_iter: other }
            }
            Overlap::Many => {
                DifferenceInner::Stitch { self_iter: left, other_iter: other.iter().peekable() }
            }
        })
    }
    /// Visits all elements in either set in ascending order, without duplicates.
    pub fn union<'a>(&'a self, other: &'a Self) -> Union<'a, T> {
        Union(Merge::new(self, other))
    }
    /// Visits the elements that are in both sets in ascending order.
    pub fn intersection<'a>(&'a self, other: &'a Self) -> Intersection<'a, T> {
        Intersection(match Overlap::new(self, other) {
            Overlap::None => IntersectionInner::Answer(None),
            Overlap::First => IntersectionInner::Answer(self.first()),
            Overlap::Last => IntersectionInner::Answer(self.last()),
            Overlap::Many if self.len() <= other.len() / SEARCH_RATIO => {
                IntersectionInner::Search { small_iter: self.iter(), large_set: other }
            }
            Overlap::Many if other.len() <= self.len() / SEARCH_RATIO => {
                IntersectionInner::Search { small_iter: other.iter(), large_set: self }
            }
            Overlap::Many => IntersectionInner::Stitch { a: self.iter(), b: other.iter() },
        })
    }
    /// Visits the elements that are in exactly one of the sets in ascending order.
    pub fn symmetric_difference<'a>(&'a self, other: &'a Self) -> SymmetricDifference<'a, T> {
        SymmetricDifference(Merge::new(self, other))
    }
    pub fn remove<Q: ?Sized>(&mut self, value: &Q) -> bool
    where T: Borrow<Q>, Q: Ord { self.map.remove(value).is_some() }
    pub fn pop_first(&mut self) -> Option<T> { self.map.pop_first().map(|(key, _)| key) }
    pub fn pop_last(&mut self) -> Option<T> { self.map.pop_last().map(|(key, _)| key) }
    pub fn retain<F: FnMut(&T) -> bool>(&mut self, mut f: F) { self.map.retain(|key, _| f(key)); }
    pub fn insert(&mut self, value: T) -> bool { self.map.insert(value, SetValZST).is_none() }
    /// Stores `value`, returning the previously stored equal element.
    pub fn replace(&mut self, value: T) -> Option<T> {
        self.map.replace_key(value, SetValZST)
    }
    /// Returns the stored element equal to `value`, removing it from the set.
    pub fn take<Q: ?Sized>(&mut self, value: &Q) -> Option<T>
    where T: Borrow<Q>, Q: Ord {
        self.map.remove_entry(value).map(|(key, _)| key)
    }
    /// Moves elements at or above `value` to a separate set.
    pub fn split_off<Q: ?Sized>(&mut self, value: &Q) -> Self
    where T: Borrow<Q>, Q: Ord {
        Self { map: self.map.split_off(value) }
    }

    /// Lazily removes and yields elements within `range` accepted by `pred`.
    pub fn extract_if<F, R>(&mut self, range: R, pred: F) -> ExtractIf<'_, T, R, F>
    where R: RangeBounds<T>, F: FnMut(&T) -> bool {
        ExtractIf { pred, inner: self.map.extract_if_inner(range) }
    }
}
impl<T> Default for BTreeSet<T> {
    fn default() -> Self { Self::new() }
}
impl<T: Clone> Clone for BTreeSet<T> {
    fn clone(&self) -> Self { Self { map: self.map.clone() } }
}
impl<T: PartialEq> PartialEq for BTreeSet<T> {
    fn eq(&self, other: &Self) -> bool { self.map == other.map }
}
impl<T: Eq> Eq for BTreeSet<T> {}
impl<T: PartialOrd> PartialOrd for BTreeSet<T> {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        self.iter().partial_cmp(other.iter())
    }
}
impl<T: Ord> Ord for BTreeSet<T> {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering { self.iter().cmp(other.iter()) }
}
macro_rules! set_operators {
    ($($trait:ident $operator:ident $method:ident)+) => {$(
        impl<T: Ord + Clone> core::ops::$trait<&BTreeSet<T>> for &BTreeSet<T> {
            type Output = BTreeSet<T>;
            fn $operator(self, other: &BTreeSet<T>) -> BTreeSet<T> {
                self.$method(other).cloned().collect()
            }
        }
    )+};
}
set_operators! {
    BitOr bitor union
    BitAnd bitand intersection
    BitXor bitxor symmetric_difference
    Sub sub difference
}
impl<T: Hash> Hash for BTreeSet<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_usize(self.len());
        for value in self {
            value.hash(state);
        }
    }
}
impl<T: core::fmt::Debug> core::fmt::Debug for BTreeSet<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}
impl<T: Ord> core::iter::Extend<T> for BTreeSet<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, values: I) {
        for value in values { self.insert(value); }
    }
}
impl<T: Ord> core::iter::FromIterator<T> for BTreeSet<T> {
    fn from_iter<I: IntoIterator<Item = T>>(values: I) -> Self {
        Self { map: values.into_iter().map(|value| (value, SetValZST)).collect() }
    }
}
impl<T: Ord, const N: usize> From<[T; N]> for BTreeSet<T> {
    fn from(values: [T; N]) -> Self { values.into_iter().collect() }
}
pub struct Iter<'a, T> { inner: btree_map::Iter<'a, T, SetValZST> }
impl<T> Default for Iter<'_, T> {
    fn default() -> Self { Self { inner: Default::default() } }
}
struct Remaining<'a, T>(Iter<'a, T>);
impl<T: core::fmt::Debug> core::fmt::Debug for Remaining<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.0.clone()).finish()
    }
}
impl<T: core::fmt::Debug> core::fmt::Debug for Iter<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Iter").field(&Remaining(self.clone())).finish()
    }
}
impl<'a, T> Iterator for Iter<'a, T> {
    type Item = &'a T;
    fn next(&mut self) -> Option<&'a T> { self.inner.next().map(|(key, _)| key) }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}
impl<'a, T> core::iter::DoubleEndedIterator for Iter<'a, T> {
    fn next_back(&mut self) -> Option<Self::Item> { self.inner.next_back().map(|(key, _)| key) }
}
impl<T> Clone for Iter<'_, T> { fn clone(&self) -> Self { Self { inner: self.inner.clone() } } }
impl<T> core::iter::ExactSizeIterator for Iter<'_, T> {}
impl<T> core::iter::FusedIterator for Iter<'_, T> {}

/// A borrowed, double-ended view over an ordered set interval.
#[derive(Debug)]
pub struct Range<'a, T> { iter: btree_map::Range<'a, T, SetValZST> }
impl<T> Clone for Range<'_, T> {
    fn clone(&self) -> Self { Self { iter: self.iter.clone() } }
}
impl<T> Default for Range<'_, T> {
    fn default() -> Self { Self { iter: btree_map::Range::default() } }
}
impl<'a, T> Iterator for Range<'a, T> {
    type Item = &'a T;
    fn next(&mut self) -> Option<Self::Item> { self.iter.next().map(|(key, _)| key) }
}
impl<'a, T> core::iter::DoubleEndedIterator for Range<'a, T> {
    fn next_back(&mut self) -> Option<Self::Item> { self.iter.next_back().map(|(key, _)| key) }
}
impl<T> core::iter::FusedIterator for Range<'_, T> {}

/// How many times smaller a set must be for looking its elements up in the
/// other to take less time than going through both: rustc's estimate.
const SEARCH_RATIO: usize = 16;

/// Which elements two sets can share, judging by their ends.
enum Overlap {
    None,
    /// Only the first set's first element, the other's last.
    First,
    /// Only the first set's last element, the other's first.
    Last,
    Many,
}

impl Overlap {
    fn new<T: Ord>(left: &BTreeSet<T>, right: &BTreeSet<T>) -> Overlap {
        use core::cmp::Ordering::{Equal, Greater, Less};

        let (Some(first), Some(last)) = (left.first(), left.last()) else { return Overlap::None };
        let (Some(other_first), Some(other_last)) = (right.first(), right.last()) else {
            return Overlap::None;
        };
        match (first.cmp(other_last), last.cmp(other_first)) {
            (Greater, _) | (_, Less) => Overlap::None,
            (Equal, _) => Overlap::First,
            (_, Equal) => Overlap::Last,
            _ => Overlap::Many,
        }
    }
}

/// A sorted iterator over elements present only in the first set.
pub struct Difference<'a, T: 'a>(DifferenceInner<'a, T>);

#[derive(Debug)]
enum DifferenceInner<'a, T> {
    /// Goes through both sets together.
    Stitch { self_iter: Iter<'a, T>, other_iter: Peekable<Iter<'a, T>> },
    /// Looks each element up in the other set, which `Debug` calls
    /// `other_iter` as rustc's does.
    Search { self_iter: Iter<'a, T>, other_iter: &'a BTreeSet<T> },
    Iterate(Iter<'a, T>),
}

impl<'a, T: Ord> Iterator for Difference<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        use core::cmp::Ordering::{Equal, Greater, Less};

        match &mut self.0 {
            DifferenceInner::Stitch { self_iter, other_iter } => {
                let mut value = self_iter.next()?;
                loop {
                    match other_iter.peek().map_or(Less, |other| value.cmp(*other)) {
                        Less => return Some(value),
                        Equal => {
                            value = self_iter.next()?;
                            other_iter.next();
                        }
                        Greater => {
                            other_iter.next();
                        }
                    }
                }
            }
            DifferenceInner::Search { self_iter, other_iter } => {
                self_iter.find(|value| !other_iter.contains(*value))
            }
            DifferenceInner::Iterate(iter) => iter.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let (len, other) = match &self.0 {
            DifferenceInner::Stitch { self_iter, other_iter } => (self_iter.len(), other_iter.len()),
            DifferenceInner::Search { self_iter, other_iter } => (self_iter.len(), other_iter.len()),
            DifferenceInner::Iterate(iter) => (iter.len(), 0),
        };
        (len.saturating_sub(other), Some(len))
    }

    fn min(mut self) -> Option<Self::Item> { self.next() }
}

impl<T> Clone for Difference<'_, T> {
    fn clone(&self) -> Self {
        Self(match &self.0 {
            DifferenceInner::Stitch { self_iter, other_iter } => DifferenceInner::Stitch {
                self_iter: self_iter.clone(), other_iter: other_iter.clone(),
            },
            DifferenceInner::Search { self_iter, other_iter } => {
                DifferenceInner::Search { self_iter: self_iter.clone(), other_iter: *other_iter }
            }
            DifferenceInner::Iterate(iter) => DifferenceInner::Iterate(iter.clone()),
        })
    }
}

impl<T: core::fmt::Debug> core::fmt::Debug for Difference<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Difference").field(&self.0).finish()
    }
}

impl<T: Ord> core::iter::FusedIterator for Difference<'_, T> {}

/// An iterator that removes elements accepted by the predicate as it advances.
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct ExtractIf<'a, T, R, F> {
    pred: F,
    inner: btree_map::ExtractIfInner<'a, T, SetValZST, R>,
}

impl<T, R, F> Iterator for ExtractIf<'_, T, R, F>
where T: PartialOrd, R: RangeBounds<T>, F: FnMut(&T) -> bool {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        let pred = &mut self.pred;
        self.inner.next(&mut |key, _| pred(key)).map(|(key, _)| key)
    }

    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}

impl<T, R, F> core::iter::FusedIterator for ExtractIf<'_, T, R, F>
where T: PartialOrd, R: RangeBounds<T>, F: FnMut(&T) -> bool {}

impl<T: core::fmt::Debug, R, F> core::fmt::Debug for ExtractIf<'_, T, R, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ExtractIf")
            .field("peek", &self.inner.peek().map(|(key, _)| key))
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
enum Peeked<'a, T> {
    A(&'a T),
    B(&'a T),
}

struct Merge<'a, T> {
    left: Iter<'a, T>,
    right: Iter<'a, T>,
    peeked: Option<Peeked<'a, T>>,
}

impl<'a, T> Merge<'a, T> {
    fn new(left: &'a BTreeSet<T>, right: &'a BTreeSet<T>) -> Self {
        Self { left: left.iter(), right: right.iter(), peeked: None }
    }

    fn lengths(&self) -> (usize, usize) {
        let left = self.left.len() + matches!(self.peeked, Some(Peeked::A(_))) as usize;
        let right = self.right.len() + matches!(self.peeked, Some(Peeked::B(_))) as usize;
        (left, right)
    }
}

impl<'a, T: Ord> Merge<'a, T> {
    fn next(&mut self) -> Option<(&'a T, bool)> {
        use core::cmp::Ordering::{Equal, Greater, Less};

        let (left, right) = match self.peeked.take() {
            Some(Peeked::A(value)) => (Some(value), self.right.next()),
            Some(Peeked::B(value)) => (self.left.next(), Some(value)),
            None => (self.left.next(), self.right.next()),
        };
        match (left, right) {
            (Some(left), Some(right)) => match left.cmp(right) {
                Less => {
                    self.peeked = Some(Peeked::B(right));
                    Some((left, false))
                }
                Greater => {
                    self.peeked = Some(Peeked::A(left));
                    Some((right, false))
                }
                Equal => Some((left, true)),
            },
            (Some(value), None) | (None, Some(value)) => Some((value, false)),
            (None, None) => None,
        }
    }
}

impl<T> Clone for Merge<'_, T> {
    fn clone(&self) -> Self {
        let peeked = match self.peeked {
            Some(Peeked::A(value)) => Some(Peeked::A(value)),
            Some(Peeked::B(value)) => Some(Peeked::B(value)),
            None => None,
        };
        Self { left: self.left.clone(), right: self.right.clone(), peeked }
    }
}

impl<T: core::fmt::Debug> core::fmt::Debug for Merge<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("MergeIterInner").field(&self.left).field(&self.right).field(&self.peeked).finish()
    }
}

/// A sorted iterator over the union of two sets.
pub struct Union<'a, T>(Merge<'a, T>);

/// A sorted iterator over the intersection of two sets.
pub struct Intersection<'a, T>(IntersectionInner<'a, T>);

#[derive(Debug)]
enum IntersectionInner<'a, T> {
    /// Goes through both sets together.
    Stitch { a: Iter<'a, T>, b: Iter<'a, T> },
    /// Looks each element of the small set up in the large one.
    Search { small_iter: Iter<'a, T>, large_set: &'a BTreeSet<T> },
    Answer(Option<&'a T>),
}

impl<T> Clone for IntersectionInner<'_, T> {
    fn clone(&self) -> Self {
        match self {
            Self::Stitch { a, b } => Self::Stitch { a: a.clone(), b: b.clone() },
            Self::Search { small_iter, large_set } => {
                Self::Search { small_iter: small_iter.clone(), large_set: *large_set }
            }
            Self::Answer(value) => Self::Answer(*value),
        }
    }
}

/// A sorted iterator over the symmetric difference of two sets.
pub struct SymmetricDifference<'a, T>(Merge<'a, T>);

impl<'a, T: Ord> Iterator for Union<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> { self.0.next().map(|(value, _)| value) }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let (left, right) = self.0.lengths();
        (left.max(right), left.checked_add(right))
    }
}

impl<'a, T: Ord> Iterator for Intersection<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        use core::cmp::Ordering::{Equal, Greater, Less};

        match &mut self.0 {
            IntersectionInner::Stitch { a, b } => {
                let (mut left, mut right) = (a.next()?, b.next()?);
                loop {
                    match left.cmp(right) {
                        Less => left = a.next()?,
                        Greater => right = b.next()?,
                        Equal => return Some(left),
                    }
                }
            }
            IntersectionInner::Search { small_iter, large_set } => {
                small_iter.find(|value| large_set.contains(*value))
            }
            IntersectionInner::Answer(value) => value.take(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.0 {
            IntersectionInner::Stitch { a, b } => (0, Some(a.len().min(b.len()))),
            IntersectionInner::Search { small_iter, .. } => (0, Some(small_iter.len())),
            IntersectionInner::Answer(value) => {
                let len = value.is_some() as usize;
                (len, Some(len))
            }
        }
    }

    fn min(mut self) -> Option<Self::Item> { self.next() }
}

impl<'a, T: Ord> Iterator for SymmetricDifference<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some((value, shared)) = self.0.next() {
            if !shared { return Some(value); }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let (left, right) = self.0.lengths();
        (left.abs_diff(right), left.checked_add(right))
    }
}

macro_rules! set_iterator_traits {
    ($($name:ident),+ $(,)?) => {$(
        impl<T> Clone for $name<'_, T> {
            fn clone(&self) -> Self { Self(self.0.clone()) }
        }
        impl<T: Ord> core::iter::FusedIterator for $name<'_, T> {}
    )+};
}
set_iterator_traits!(Union, Intersection, SymmetricDifference);

impl<T: core::fmt::Debug> core::fmt::Debug for Union<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Union").field(&self.0).finish()
    }
}

impl<T: core::fmt::Debug> core::fmt::Debug for Intersection<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Intersection").field(&self.0).finish()
    }
}

impl<T: core::fmt::Debug> core::fmt::Debug for SymmetricDifference<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("SymmetricDifference").field(&self.0).finish()
    }
}


impl<'a, T> IntoIterator for &'a BTreeSet<T> {
    type Item = &'a T;
    type IntoIter = Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter { self.iter() }
}
pub struct IntoIter<T> { inner: btree_map::IntoIter<T, SetValZST> }
impl<T> Iterator for IntoIter<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> { self.inner.next().map(|(key, _)| key) }
}
impl<T> core::iter::FusedIterator for IntoIter<T> {}
impl<T: core::fmt::Debug> core::fmt::Debug for IntoIter<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("IntoIter").field("iter", &self.inner).finish()
    }
}
impl<T> IntoIterator for BTreeSet<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;
    fn into_iter(self) -> IntoIter<T> { IntoIter { inner: self.map.into_iter() } }
}

impl<'a, T: 'a + Copy + Ord> core::iter::Extend<&'a T> for BTreeSet<T> {
    fn extend<I: IntoIterator<Item = &'a T>>(&mut self, iter: I) {
        for &value in iter { self.insert(value); }
    }
}
