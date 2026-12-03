//! Optional values: `Option<T>` is `Some(T)` or `None`.

use crate::ops::FnOnce;
use crate::panicking::panic;

/// A value that may be absent. `?` returns `None` from a function
/// that returns an `Option` if it is `None`.
#[lang = "Option"]
#[derive(Debug, Hash, PartialEq)]
pub enum Option<T> {
    None,
    Some(T),
}

use Option::{None, Some};

impl<T> Option<T> {
    pub fn as_deref(&self) -> Option<&T::Target> where T: crate::ops::Deref {
        match self { Some(value) => Some(crate::ops::Deref::deref(value)), None => None }
    }

    pub fn as_deref_mut(&mut self) -> Option<&mut T::Target> where T: crate::ops::DerefMut {
        match self { Some(value) => Some(crate::ops::DerefMut::deref_mut(value)), None => None }
    }
    /// Whether it is `Some`.
    pub const fn is_some(&self) -> bool {
        match self {
            Some(_) => true,
            None => false,
        }
    }

    /// Whether it is `None`.
    pub const fn is_none(&self) -> bool {
        match self {
            Some(_) => false,
            None => true,
        }
    }

    /// Returns a slice containing the value if present, or an empty slice.
    pub const fn as_slice(&self) -> &[T] {
        match self {
            Some(value) => crate::slice::from_ref(value),
            None => &[],
        }
    }

    /// Returns a mutable slice of length one if the value is present.
    pub const fn as_mut_slice(&mut self) -> &mut [T] {
        match self {
            Some(value) => crate::slice::from_mut(value),
            None => &mut [],
        }
    }

    /// The value; panics on `None`.
    #[rustc_allow_const_fn_unstable(const_precise_live_drops)]
    #[track_caller]
    #[lang = "option_unwrap"]
    pub const fn unwrap(self) -> T {
        match self {
            Some(value) => value,
            None => panic("called `Option::unwrap()` on a `None` value"),
        }
    }

    /// # Safety
    /// `self` must be `Some`. Calling this on `None` is undefined behavior.
    #[rustc_allow_const_fn_unstable(const_precise_live_drops)]
    #[inline(always)]
    pub const unsafe fn unwrap_unchecked(self) -> T {
        match self {
            Some(value) => value,
            // SAFETY: the caller guarantees the option is present.
            None => unsafe { crate::hint::unreachable_unchecked() },
        }
    }

    /// The value; panics with `msg` on `None`.
    #[rustc_allow_const_fn_unstable(const_precise_live_drops)]
    #[track_caller]
    pub const fn expect(self, msg: &str) -> T {
        match self {
            Some(value) => value,
            None => crate::panicking::panic_str(msg),
        }
    }

    /// The value, or `default` on `None`.
    #[rustc_const_unstable]
    pub fn unwrap_or(self, default: T) -> T {
        match self {
            Some(value) => value,
            None => default,
        }
    }

    /// `Ok` with the value, or `Err(err)` on `None`.
    #[rustc_const_unstable]
    pub fn ok_or<E>(self, err: E) -> crate::result::Result<T, E> {
        match self {
            Some(value) => crate::result::Result::Ok(value),
            None => crate::result::Result::Err(err),
        }
    }

    /// `optb` if both are `Some`, else `None`.
    #[rustc_const_unstable]
    pub fn and<U>(self, optb: Option<U>) -> Option<U> {
        match self {
            Some(_) => optb,
            None => None,
        }
    }

    /// Itself if it is `Some`, else `optb`.
    #[rustc_const_unstable]
    pub fn or(self, optb: Option<T>) -> Option<T> {
        match self {
            Some(value) => Some(value),
            None => optb,
        }
    }

    /// `Some` if exactly one of the two is.
    #[rustc_const_unstable]
    pub fn xor(self, optb: Option<T>) -> Option<T> {
        match self {
            Some(a) => match optb {
                Some(_) => None,
                None => Some(a),
            },
            None => optb,
        }
    }

    /// Whether it is `Some` and `f` is `true` for the value.
    pub fn is_some_and<F: FnOnce(T) -> bool>(self, f: F) -> bool {
        match self {
            Some(value) => f(value),
            None => false,
        }
    }

    /// Whether it is `None`, or `f` is `true` for the value.
    pub fn is_none_or<F: FnOnce(T) -> bool>(self, f: F) -> bool {
        match self {
            Some(value) => f(value),
            None => true,
        }
    }

    /// `Some(f(value))`, or `None`.
    pub fn map<U, F: FnOnce(T) -> U>(self, f: F) -> Option<U> {
        match self {
            Some(value) => Some(f(value)),
            None => None,
        }
    }

    /// Calls `f` with a reference to the value, if any, and gives itself.
    pub fn inspect<F: FnOnce(&T)>(self, f: F) -> Self {
        if let Some(value) = &self {
            f(value);
        }
        self
    }

    /// `f(value)`, or `default` on `None`.
    pub fn map_or<U, F: FnOnce(T) -> U>(self, default: U, f: F) -> U {
        match self {
            Some(value) => f(value),
            None => default,
        }
    }

    /// `f(value)`, or `default()` on `None`.
    pub fn map_or_else<U, D: FnOnce() -> U, F: FnOnce(T) -> U>(self, default: D, f: F) -> U {
        match self {
            Some(value) => f(value),
            None => default(),
        }
    }

    /// Applies `f` to the value or constructs the output's default.
    pub fn map_or_default<U: crate::default::Default, F: FnOnce(T) -> U>(self, f: F) -> U {
        self.map_or_else(U::default, f)
    }

    /// `Ok` with the value, or `Err(err())` on `None`.
    pub fn ok_or_else<E, F: FnOnce() -> E>(self, err: F) -> crate::result::Result<T, E> {
        match self {
            Some(value) => crate::result::Result::Ok(value),
            None => crate::result::Result::Err(err()),
        }
    }

    /// `f(value)`, or `None`.
    pub fn and_then<U, F: FnOnce(T) -> Option<U>>(self, f: F) -> Option<U> {
        match self {
            Some(value) => f(value),
            None => None,
        }
    }

    /// Itself if it is `Some` and `predicate` is `true` for the value,
    /// else `None`.
    pub fn filter<P: FnOnce(&T) -> bool>(self, predicate: P) -> Self {
        if let Some(value) = self {
            if predicate(&value) {
                return Some(value);
            }
        }
        None
    }

    /// Itself if it is `Some`, else `f()`.
    pub fn or_else<F: FnOnce() -> Option<T>>(self, f: F) -> Option<T> {
        match self {
            Some(value) => Some(value),
            None => f(),
        }
    }

    /// The value, or `f()` on `None`.
    pub fn unwrap_or_else<F: FnOnce() -> T>(self, f: F) -> T {
        match self {
            Some(value) => value,
            None => f(),
        }
    }

    /// The value, or `T`'s default on `None`.
    #[rustc_const_unstable]
    pub fn unwrap_or_default(self) -> T
    where
        T: crate::default::Default,
    {
        match self {
            Some(value) => value,
            None => T::default(),
        }
    }

    /// The value, after putting `T`'s default in if it is `None`.
    #[rustc_const_unstable]
    pub fn get_or_insert_default(&mut self) -> &mut T
    where
        T: crate::default::Default,
    {
        self.get_or_insert_with(T::default)
    }

    /// A reference to the value, if any.
    #[inline(always)]
    pub const fn as_ref(&self) -> Option<&T> {
        match self {
            Some(value) => Some(value),
            None => None,
        }
    }

    /// A mutable reference to the value, if any.
    pub const fn as_mut(&mut self) -> Option<&mut T> {
        match self {
            Some(value) => Some(value),
            None => None,
        }
    }

    /// Takes the value out, leaving `None`.
    pub const fn take(&mut self) -> Option<T> {
        crate::mem::replace(self, None)
    }

    /// Takes the value out if `predicate` is `true` for it, leaving `None`.
    pub fn take_if<P: FnOnce(&mut T) -> bool>(&mut self, predicate: P) -> Option<T> {
        let taken = match self {
            Some(value) => predicate(value),
            None => false,
        };
        if taken { self.take() } else { None }
    }

    /// Puts `value` in, giving back what was there.
    pub const fn replace(&mut self, value: T) -> Option<T> {
        crate::mem::replace(self, Some(value))
    }

    /// Puts `value` in, and gives a reference to it.
    #[rustc_const_unstable]
    #[track_caller]
    pub fn insert(&mut self, value: T) -> &mut T {
        *self = Some(value);
        match self {
            Some(value) => value,
            None => crate::panicking::panic("internal error: entered unreachable code"),
        }
    }

    /// The value, after putting `value` in if it is `None`.
    #[rustc_const_unstable]
    #[track_caller]
    pub fn get_or_insert(&mut self, value: T) -> &mut T {
        if let None = self {
            *self = Some(value);
        }
        match self {
            Some(value) => value,
            None => crate::panicking::panic("internal error: entered unreachable code"),
        }
    }

    /// The value, after putting `f()` in if it is `None`.
    #[track_caller]
    pub fn get_or_insert_with<F: FnOnce() -> T>(&mut self, f: F) -> &mut T {
        if let None = self {
            *self = Some(f());
        }
        match self {
            Some(value) => value,
            None => crate::panicking::panic("internal error: entered unreachable code"),
        }
    }

    /// `Some((a, b))` if both are `Some`.
    pub fn zip<U>(self, other: Option<U>) -> Option<(T, U)> {
        match self {
            Some(a) => match other {
                Some(b) => Some((a, b)),
                None => None,
            },
            None => None,
        }
    }
}

impl<T> Option<&T> {
    /// `Some` with a copy of the value it refers to, or `None`.
    #[inline(always)]
    pub const fn copied(self) -> Option<T>
    where
        T: crate::marker::Copy,
    {
        match self {
            Some(&value) => Some(value),
            None => None,
        }
    }

    /// `Some` with a clone of the value it refers to, or `None`.
    pub fn cloned(self) -> Option<T>
    where
        T: crate::clone::Clone,
    {
        match self {
            Some(value) => Some(value.clone()),
            None => None,
        }
    }
}

impl<T> Option<&mut T> {
    /// `Some` with a copy of the value it refers to, or `None`.
    #[inline(always)]
    pub const fn copied(self) -> Option<T>
    where
        T: crate::marker::Copy,
    {
        match self {
            Some(&mut value) => Some(value),
            None => None,
        }
    }

    /// `Some` with a clone of the value it refers to, or `None`.
    pub fn cloned(self) -> Option<T>
    where
        T: crate::clone::Clone,
    {
        match self {
            Some(value) => Some(value.clone()),
            None => None,
        }
    }
}

impl<T: crate::clone::Clone> crate::clone::Clone for Option<T> {
    fn clone(&self) -> Self {
        match self {
            Some(value) => Some(value.clone()),
            None => None,
        }
    }
}

impl<T: crate::marker::Copy> crate::marker::Copy for Option<T> {}


impl<T: crate::cmp::Eq> crate::cmp::Eq for Option<T> {}

// `None` is less than any `Some`, as rustc's derived impls order them.
impl<T: crate::cmp::PartialOrd> crate::cmp::PartialOrd for Option<T> {
    fn partial_cmp(&self, other: &Self) -> Option<crate::cmp::Ordering> {
        match self {
            Some(a) => match other {
                Some(b) => crate::cmp::PartialOrd::partial_cmp(a, b),
                None => Some(crate::cmp::Ordering::Greater),
            },
            None => match other {
                Some(_) => Some(crate::cmp::Ordering::Less),
                None => Some(crate::cmp::Ordering::Equal),
            },
        }
    }
}

impl<T: crate::cmp::Ord> crate::cmp::Ord for Option<T> {
    fn cmp(&self, other: &Self) -> crate::cmp::Ordering {
        match self {
            Some(a) => match other {
                Some(b) => crate::cmp::Ord::cmp(a, b),
                None => crate::cmp::Ordering::Greater,
            },
            None => match other {
                Some(_) => crate::cmp::Ordering::Less,
                None => crate::cmp::Ordering::Equal,
            },
        }
    }
}

impl<T> Option<T> {
    /// An iterator over a reference to the value, if any.
    pub fn iter(&self) -> Iter<'_, T> {
        Iter {
            inner: self.as_ref(),
        }
    }
}

/// An `Option` is an iterator of its value, if any.
impl<T> crate::iter::IntoIterator for Option<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;

    fn into_iter(self) -> IntoIter<T> {
        IntoIter { inner: Item { opt: self } }
    }
}

impl<'a, T> crate::iter::IntoIterator for &'a Option<T> {
    type Item = &'a T;
    type IntoIter = Iter<'a, T>;

    fn into_iter(self) -> Iter<'a, T> {
        self.iter()
    }
}

/// [`Option::into_iter`]'s.
#[derive(Clone, Debug)]
pub struct IntoIter<T> {
    inner: Item<T>,
}

#[derive(Clone, Debug)]
struct Item<T> {
    opt: Option<T>,
}

impl<T> crate::iter::Iterator for IntoIter<T> {
    type Item = T;
    const __TRUSTED_LEN: bool = true;

    fn next(&mut self) -> Option<T> {
        self.inner.opt.take()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = if self.inner.opt.is_some() { 1 } else { 0 };
        (n, Some(n))
    }
}

impl<T> crate::iter::DoubleEndedIterator for IntoIter<T> {
    fn next_back(&mut self) -> Option<T> {
        self.inner.opt.take()
    }
}

impl<T> crate::iter::ExactSizeIterator for IntoIter<T> {}

impl<'a, T> From<&'a Option<T>> for Option<&'a T> {
    fn from(value: &'a Option<T>) -> Self { value.as_ref() }
}

impl<'a, T> From<&'a mut Option<T>> for Option<&'a mut T> {
    fn from(value: &'a mut Option<T>) -> Self { value.as_mut() }
}

/// [`Option::iter`]'s.
pub struct Iter<'a, T> {
    inner: Option<&'a T>,
}

impl<T: crate::fmt::Debug> crate::fmt::Debug for Iter<'_, T> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_struct("Iter").field("inner", &Item { opt: self.inner }).finish()
    }
}

impl<'a, T> crate::clone::Clone for Iter<'a, T> {
    fn clone(&self) -> Self {
        Iter { inner: self.inner }
    }
}

impl<'a, T> crate::iter::Iterator for Iter<'a, T> {
    type Item = &'a T;
    const __TRUSTED_LEN: bool = true;

    fn next(&mut self) -> Option<&'a T> {
        self.inner.take()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = if self.inner.is_some() { 1 } else { 0 };
        (n, Some(n))
    }
}

impl<'a, T> crate::iter::DoubleEndedIterator for Iter<'a, T> {
    fn next_back(&mut self) -> Option<&'a T> {
        self.inner.take()
    }
}

impl<'a, T> crate::iter::ExactSizeIterator for Iter<'a, T> {}

impl<T> Option<Option<T>> {
    /// The inner option: `None` if either is.
    pub const fn flatten(self) -> Option<T> {
        let slot = crate::mem::ManuallyDrop::new(self);
        match slot.value {
            Some(inner) => inner,
            None => None,
        }
    }
}

impl<T, U> Option<(T, U)> {
    /// Splits a present pair into two present values.
    pub fn unzip(self) -> (Option<T>, Option<U>) {
        match self {
            Some((first, second)) => (Some(first), Some(second)),
            None => (None, None),
        }
    }
}

impl<T, E> Option<crate::result::Result<T, E>> {
    pub const fn transpose(self) -> crate::result::Result<Option<T>, E> {
        let slot = crate::mem::ManuallyDrop::new(self);
        match slot.value {
            Some(crate::result::Result::Ok(value)) => crate::result::Result::Ok(Some(value)),
            Some(crate::result::Result::Err(error)) => crate::result::Result::Err(error),
            None => crate::result::Result::Ok(None),
        }
    }
}

impl<T> Option<T> {
    pub fn iter_mut(&mut self) -> IterMut<'_, T> { IterMut { inner: self.as_mut() } }
}

impl<'a, T> crate::iter::IntoIterator for &'a mut Option<T> {
    type Item = &'a mut T;
    type IntoIter = IterMut<'a, T>;
    fn into_iter(self) -> IterMut<'a, T> { self.iter_mut() }
}

pub struct IterMut<'a, T> { inner: Option<&'a mut T> }

impl<T: crate::fmt::Debug> crate::fmt::Debug for IterMut<'_, T> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_struct("IterMut").field("inner", &Item { opt: self.inner.as_deref() }).finish()
    }
}
impl<'a, T> crate::iter::Iterator for IterMut<'a, T> {
    type Item = &'a mut T;
    const __TRUSTED_LEN: bool = true;
    fn next(&mut self) -> Option<&'a mut T> { self.inner.take() }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = if self.inner.is_some() { 1 } else { 0 };
        (n, Some(n))
    }
}
impl<'a, T> crate::iter::DoubleEndedIterator for IterMut<'a, T> {
    fn next_back(&mut self) -> Option<&'a mut T> { self.inner.take() }
}
impl<'a, T> crate::iter::ExactSizeIterator for IterMut<'a, T> {}

impl<T> crate::iter::FusedIterator for IntoIter<T> {}
impl<'a, T> crate::iter::FusedIterator for Iter<'a, T> {}
impl<'a, T> crate::iter::FusedIterator for IterMut<'a, T> {}

impl<T> Option<T> {
    /// Projects a pinned optional value without moving the contained value.
    pub const fn as_pin_ref(self: crate::pin::Pin<&Self>) -> Option<crate::pin::Pin<&T>> {
        match self.get_ref() {
            Some(value) => {
                // SAFETY: Option's contained value remains pinned with its owner.
                Some(unsafe { crate::pin::Pin::new_unchecked(value) })
            }
            None => None,
        }
    }
    /// Projects an exclusive pin without moving the contained value.
    pub const fn as_pin_mut(self: crate::pin::Pin<&mut Self>) -> Option<crate::pin::Pin<&mut T>> {
        // SAFETY: matching the reference never moves or replaces the option.
        match unsafe { self.get_unchecked_mut() } {
            Some(value) => {
                // SAFETY: the field remains in the original pinned option.
                Some(unsafe { crate::pin::Pin::new_unchecked(value) })
            }
            None => None,
        }
    }
}
