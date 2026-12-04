//! Slices' methods that allocate: `to_vec`, `into_vec`, `repeat`,
//! string `join`.

use crate::string::String;
use crate::vec::Vec;
use core::borrow::Borrow;
use core::cmp::Ordering;

pub use core::slice::*;

/// Sorts `v` stably, through a buffer for its elements or, if that would take
/// more than 8 MB, for half of them.
fn stable_sort<T, F: FnMut(&T, &T) -> bool>(v: &mut [T], is_less: &mut F) {
    let mut buffer = Vec::new();
    if v.len() > 20 {
        let all = core::cmp::min(v.len(), 8_000_000 / core::cmp::max(size_of::<T>(), 1));
        buffer.reserve_exact(core::cmp::max(v.len() - v.len() / 2, all));
    }
    core::slice::__stable_sort(v, buffer.spare_capacity_mut(), is_less);
}

impl<T> [T] {
    /// Sorts the slice, keeping equal elements in order.
    pub fn sort(&mut self)
    where
        T: Ord,
    {
        if core::slice::__is_scalar::<T>() {
            // Equal numbers are the same, so their order doesn't matter.
            self.sort_unstable();
            return;
        }
        stable_sort(self, &mut |a: &T, b: &T| a.lt(b));
    }

    /// Sorts the slice by `compare`, keeping equal elements in order.
    pub fn sort_by<F: FnMut(&T, &T) -> Ordering>(&mut self, mut compare: F) {
        stable_sort(self, &mut |a: &T, b: &T| compare(a, b) == Ordering::Less);
    }

    /// Sorts the slice by the keys `f` gives, keeping equal elements in
    /// order.
    pub fn sort_by_key<K: Ord, F: FnMut(&T) -> K>(&mut self, mut f: F) {
        stable_sort(self, &mut |a: &T, b: &T| f(a).lt(&f(b)));
    }

    /// Sorts stably while evaluating each element's key at most once.
    pub fn sort_by_cached_key<K: Ord, F: FnMut(&T) -> K>(&mut self, mut f: F) {
        let mut indices = Vec::with_capacity(self.len());
        for (index, value) in self.iter().enumerate() { indices.push((f(value), index)); }
        indices.sort_unstable_by(|a: &(K, usize), b: &(K, usize)| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        for i in 0..indices.len() {
            let mut index = indices[i].1;
            while index < i { index = indices[index].1; }
            indices[i].1 = index;
            self.swap(i, index);
        }
    }

    /// Concatenates borrowed slices or strings into their owned representation.
    pub fn concat<Item: ?Sized>(&self) -> <Self as Concat<Item>>::Output
    where Self: Concat<Item> {
        <Self as Concat<Item>>::concat(self)
    }
    /// A `Vec` of clones of the elements, with as much room as they take.
    pub fn to_vec(&self) -> Vec<T>
    where
        T: Clone,
    {
        let mut v = Vec::with_capacity(self.len());
        v.extend_from_slice(self);
        v
    }

    /// The elements, `n` times over.
    pub fn repeat(&self, n: usize) -> Vec<T>
    where
        T: Copy,
    {
        let mut v = Vec::with_capacity(self.len().checked_mul(n).expect("capacity overflow"));
        for _ in 0..n {
            v.extend_from_slice(self);
        }
        v
    }
}

impl<T> [T] {
    /// Joins the borrowed elements with `separator` between them.
    pub fn join<Separator>(&self, separator: Separator) -> <Self as Join<Separator>>::Output
    where Self: Join<Separator> {
        <Self as Join<Separator>>::join(self, separator)
    }
}

/// The owned result of joining a slice of borrowed values with a separator.
#[doc(hidden)]
pub trait Join<Separator> {
    type Output;
    fn join(slice: &Self, separator: Separator) -> Self::Output;
}
impl<S: Borrow<str>> Join<&str> for [S] {
    type Output = String;
    fn join(slice: &Self, separator: &str) -> String {
        let mut result = String::new();
        let mut first = true;
        for value in slice {
            if !first { result.push_str(separator); }
            first = false;
            result.push_str(value.borrow());
        }
        result
    }
}
impl<T: Clone, V: Borrow<[T]>> Join<&T> for [V] {
    type Output = Vec<T>;
    fn join(slice: &Self, separator: &T) -> Vec<T> {
        let mut result = Vec::new();
        let mut first = true;
        for value in slice {
            if !first { result.push(separator.clone()); }
            first = false;
            result.extend_from_slice(value.borrow());
        }
        result
    }
}
impl<T: Clone, V: Borrow<[T]>> Join<&[T]> for [V] {
    type Output = Vec<T>;
    fn join(slice: &Self, separator: &[T]) -> Vec<T> {
        let mut result = Vec::new();
        let mut first = true;
        for value in slice {
            if !first { result.extend_from_slice(separator); }
            first = false;
            result.extend_from_slice(value.borrow());
        }
        result
    }
}

/// The owned result of concatenating a slice of borrowed values.
#[doc(hidden)]
pub(crate) trait Concat<Item: ?Sized> {
    type Output;
    fn concat(slice: &Self) -> Self::Output;
}
impl<T: Borrow<[U]>, U: Clone> Concat<[U]> for [T] {
    type Output = Vec<U>;
    fn concat(slice: &Self) -> Vec<U> {
        let mut result = Vec::new();
        for value in slice { result.extend_from_slice(value.borrow()); }
        result
    }
}
impl<T: Borrow<str>> Concat<str> for [T] {
    type Output = String;
    fn concat(slice: &Self) -> String {
        let mut result = String::new();
        for value in slice { result.push_str(value.borrow()); }
        result
    }
}
