//! Results of operations that may fail: `Result<T, E>` is `Ok(T)` or
//! `Err(E)`.

use crate::fmt::Debug;
use crate::ops::FnOnce;
use crate::option::Option::{self, None, Some};

/// A value, or an error. `?` returns the error from a function that
/// returns a `Result` if it is `Err`, converted with `From`.
#[lang = "Result"]
#[derive(Debug, Hash)]
pub enum Result<T, E> {
    Ok(T),
    Err(E),
}

use Result::{Err, Ok};

impl<T, E> Result<T, E> {
    /// Iterates over the success value by shared reference.
    pub fn iter(&self) -> Iter<'_, T> {
        Iter { inner: self.as_ref().ok() }
    }
    /// Iterates over the success value by exclusive reference.
    pub fn iter_mut(&mut self) -> IterMut<'_, T> {
        IterMut { inner: self.as_mut().ok() }
    }
    /// Borrows the payload of either variant.
    pub const fn as_ref(&self)->Result<&T,&E> {match self {Ok(value)=>Ok(value),Err(error)=>Err(error)}}
    /// Mutably borrows the payload of either variant.
    pub const fn as_mut(&mut self)->Result<&mut T,&mut E> {match self {Ok(value)=>Ok(value),Err(error)=>Err(error)}}

    /// Borrows the dereferenced success value or the original error.
    pub fn as_deref(&self) -> Result<&T::Target, &E>
    where
        T: crate::ops::Deref,
    {
        match self {
            Ok(value) => Ok(crate::ops::Deref::deref(value)),
            Err(error) => Err(error),
        }
    }

    /// Mutably borrows the dereferenced success value or the original error.
    pub fn as_deref_mut(&mut self) -> Result<&mut T::Target, &mut E>
    where
        T: crate::ops::DerefMut,
    {
        match self {
            Ok(value) => Ok(crate::ops::DerefMut::deref_mut(value)),
            Err(error) => Err(error),
        }
    }

    /// Whether it is `Ok`.
    pub const fn is_ok(&self) -> bool {
        match self {
            Ok(_) => true,
            Err(_) => false,
        }
    }

    /// Whether it is `Err`.
    pub const fn is_err(&self) -> bool {
        match self {
            Ok(_) => false,
            Err(_) => true,
        }
    }

    /// The value, if `Ok`.
    #[rustc_const_unstable]
    pub fn ok(self) -> Option<T> {
        match self {
            Ok(value) => Some(value),
            Err(_) => None,
        }
    }

    /// The error, if `Err`.
    #[rustc_const_unstable]
    pub fn err(self) -> Option<E> {
        match self {
            Ok(_) => None,
            Err(err) => Some(err),
        }
    }

    /// The value, or `default` on `Err`.
    #[rustc_const_unstable]
    pub fn unwrap_or(self, default: T) -> T {
        match self {
            Ok(value) => value,
            Err(_) => default,
        }
    }

    /// The value; panics on `Err`.
    #[track_caller]
    pub fn unwrap(self) -> T
    where
        E: Debug,
    {
        match self {
            Ok(value) => value,
            Err(e) => crate::panicking::unwrap_failed("called `Result::unwrap()` on an `Err` value", &e),
        }
    }

    /// The value, without checking that it is `Ok`.
    ///
    /// # Safety
    /// `self` must be `Ok`. Calling this on `Err` is undefined behavior.
    #[rustc_const_unstable]
    pub unsafe fn unwrap_unchecked(self) -> T {
        match self {
            Ok(value) => value,
            // SAFETY: the caller guarantees that `self` is `Ok`.
            Err(_) => unsafe { crate::hint::unreachable_unchecked() },
        }
    }

    /// The value; panics with `msg` on `Err`.
    #[track_caller]
    pub fn expect(self, msg: &str) -> T
    where
        E: Debug,
    {
        match self {
            Ok(value) => value,
            Err(e) => crate::panicking::unwrap_failed(msg, &e),
        }
    }

    /// The error; panics on `Ok`.
    #[track_caller]
    pub fn unwrap_err(self) -> E
    where
        T: Debug,
    {
        match self {
            Ok(t) => crate::panicking::unwrap_failed("called `Result::unwrap_err()` on an `Ok` value", &t),
            Err(e) => e,
        }
    }

    /// The error, without checking that it is `Err`.
    ///
    /// # Safety
    /// `self` must be `Err`. Calling this on `Ok` is undefined behavior.
    #[rustc_const_unstable]
    pub unsafe fn unwrap_err_unchecked(self) -> E {
        match self {
            // SAFETY: the caller guarantees that `self` is `Err`.
            Ok(_) => unsafe { crate::hint::unreachable_unchecked() },
            Err(err) => err,
        }
    }

    /// The error; panics with `msg` on `Ok`.
    #[track_caller]
    pub fn expect_err(self, msg: &str) -> E
    where
        T: Debug,
    {
        match self {
            Ok(t) => crate::panicking::unwrap_failed(msg, &t),
            Err(e) => e,
        }
    }

    /// The value, or `T`'s default on `Err`.
    pub fn unwrap_or_default(self) -> T
    where
        T: crate::default::Default,
    {
        match self {
            Ok(value) => value,
            Err(_) => T::default(),
        }
    }

    /// `res` if it is `Ok`, else its error.
    #[rustc_const_unstable]
    pub fn and<U>(self, res: Result<U, E>) -> Result<U, E> {
        match self {
            Ok(_) => res,
            Err(err) => Err(err),
        }
    }

    /// Itself if it is `Ok`, else `res`.
    #[rustc_const_unstable]
    pub fn or<F>(self, res: Result<T, F>) -> Result<T, F> {
        match self {
            Ok(value) => Ok(value),
            Err(_) => res,
        }
    }

    /// Whether it is `Ok` and `f` is `true` for the value.
    pub fn is_ok_and<F: FnOnce(T) -> bool>(self, f: F) -> bool {
        match self {
            Ok(value) => f(value),
            Err(_) => false,
        }
    }

    /// Observes a successful value by reference and returns the original result.
    pub fn inspect<F: FnOnce(&T)>(self, f: F) -> Self {
        if let Ok(value) = &self { f(value); }
        self
    }

    /// Observes an error by reference, returning the original result unchanged.
    pub fn inspect_err<F: FnOnce(&E)>(self, f: F) -> Self {
        if let Err(error) = &self { f(error); }
        self
    }

    /// Whether it is `Err` and `f` is `true` for the error.
    pub fn is_err_and<F: FnOnce(E) -> bool>(self, f: F) -> bool {
        match self {
            Ok(_) => false,
            Err(err) => f(err),
        }
    }

    /// `Ok(op(value))`, or the error.
    pub fn map<U, F: FnOnce(T) -> U>(self, op: F) -> Result<U, E> {
        match self {
            Ok(value) => Ok(op(value)),
            Err(err) => Err(err),
        }
    }

    /// `f(value)`, or `default` on an error.
    pub fn map_or<U, F: FnOnce(T) -> U>(self, default: U, f: F) -> U {
        match self {
            Ok(value) => f(value),
            Err(_) => default,
        }
    }

    /// `f(value)`, or `default(err)` on an error.
    pub fn map_or_else<U, D: FnOnce(E) -> U, F: FnOnce(T) -> U>(self, default: D, f: F) -> U {
        match self {
            Ok(value) => f(value),
            Err(err) => default(err),
        }
    }

    /// Applies `f` to the success value or constructs the output's default.
    pub fn map_or_default<U: crate::default::Default, F: FnOnce(T) -> U>(self, f: F) -> U {
        match self {
            Ok(value) => f(value),
            Err(_) => U::default(),
        }
    }

    /// The value, or `Err(op(err))`.
    pub fn map_err<F, O: FnOnce(E) -> F>(self, op: O) -> Result<T, F> {
        match self {
            Ok(value) => Ok(value),
            Err(err) => Err(op(err)),
        }
    }

    /// `op(value)`, or the error.
    pub fn and_then<U, F: FnOnce(T) -> Result<U, E>>(self, op: F) -> Result<U, E> {
        match self {
            Ok(value) => op(value),
            Err(err) => Err(err),
        }
    }

    /// Itself if it is `Ok`, else `op(err)`.
    pub fn or_else<F, O: FnOnce(E) -> Result<T, F>>(self, op: O) -> Result<T, F> {
        match self {
            Ok(value) => Ok(value),
            Err(err) => op(err),
        }
    }

    /// The value, or `op(err)` on an error.
    pub fn unwrap_or_else<F: FnOnce(E) -> T>(self, op: F) -> T {
        match self {
            Ok(value) => value,
            Err(err) => op(err),
        }
    }
}

impl<T: crate::clone::Clone, E: crate::clone::Clone> crate::clone::Clone for Result<T, E> {
    fn clone(&self) -> Self {
        match self {
            Ok(value) => Ok(value.clone()),
            Err(err) => Err(err.clone()),
        }
    }
}

impl<T: crate::marker::Copy, E: crate::marker::Copy> crate::marker::Copy for Result<T, E> {}

impl<T, E> Result<Result<T, E>, E> {
    /// Combines the outer and inner results, retaining either error.
    pub const fn flatten(self) -> Result<T, E> {
        let slot = crate::mem::ManuallyDrop::new(self);
        match slot.value {
            Ok(inner) => inner,
            Err(error) => Err(error),
        }
    }
}

impl<T, E> Result<crate::option::Option<T>, E> {
    /// Exchanges the Result and Option layers, retaining an error as Some(Err).
    pub const fn transpose(self) -> crate::option::Option<Result<T, E>> {
        let slot = crate::mem::ManuallyDrop::new(self);
        match slot.value {
            Ok(crate::option::Option::Some(value)) => crate::option::Option::Some(Ok(value)),
            Ok(crate::option::Option::None) => crate::option::Option::None,
            Err(error) => crate::option::Option::Some(Err(error)),
        }
    }
}

impl<T: Clone, E> Result<&T, E> {
    /// Clones a successful borrowed value, preserving the owned error.
    pub fn cloned(self) -> Result<T, E> {
        match self { Ok(value) => Ok(value.clone()), Err(error) => Err(error) }
    }
}

impl<T: Clone, E> Result<&mut T, E> {
    /// Clones a successful borrowed value, preserving the owned error.
    pub fn cloned(self) -> Result<T, E> {
        match self { Ok(value) => Ok(value.clone()), Err(error) => Err(error) }
    }
}

impl<T: crate::cmp::PartialEq, E: crate::cmp::PartialEq> crate::cmp::PartialEq for Result<T, E> {
    fn eq(&self, other: &Self) -> bool {
        match self {
            Ok(a) => match other {
                Ok(b) => *a == *b,
                Err(_) => false,
            },
            Err(a) => match other {
                Ok(_) => false,
                Err(b) => *a == *b,
            },
        }
    }
}

impl<T: crate::cmp::Eq, E: crate::cmp::Eq> crate::cmp::Eq for Result<T, E> {}

// `Ok` is less than any `Err`, as rustc's derived impls order them.
impl<T: crate::cmp::PartialOrd, E: crate::cmp::PartialOrd> crate::cmp::PartialOrd for Result<T, E> {
    fn partial_cmp(&self, other: &Self) -> Option<crate::cmp::Ordering> {
        match self {
            Ok(a) => match other {
                Ok(b) => crate::cmp::PartialOrd::partial_cmp(a, b),
                Err(_) => Some(crate::cmp::Ordering::Less),
            },
            Err(a) => match other {
                Ok(_) => Some(crate::cmp::Ordering::Greater),
                Err(b) => crate::cmp::PartialOrd::partial_cmp(a, b),
            },
        }
    }
}

impl<T: crate::cmp::Ord, E: crate::cmp::Ord> crate::cmp::Ord for Result<T, E> {
    fn cmp(&self, other: &Self) -> crate::cmp::Ordering {
        match self {
            Ok(a) => match other {
                Ok(b) => crate::cmp::Ord::cmp(a, b),
                Err(_) => crate::cmp::Ordering::Less,
            },
            Err(a) => match other {
                Ok(_) => crate::cmp::Ordering::Greater,
                Err(b) => crate::cmp::Ord::cmp(a, b),
            },
        }
    }
}

impl<T: crate::marker::Copy, E> Result<&T, E> {
    /// Copies a successful borrowed value, preserving an owned error.
    pub const fn copied(self) -> Result<T, E> {
        let slot = crate::mem::ManuallyDrop::new(self);
        match slot.value { Ok(value) => Ok(*value), Err(error) => Err(error) }
    }
}
impl<T: crate::marker::Copy, E> Result<&mut T, E> {
    /// Copies a successful exclusively borrowed value.
    pub const fn copied(self) -> Result<T, E> {
        let slot = crate::mem::ManuallyDrop::new(self);
        match slot.value { Ok(value) => Ok(*value), Err(error) => Err(error) }
    }
}

/// An iterator over a Result success value.
#[derive(Debug)]
pub struct Iter<'a, T> { inner: Option<&'a T> }
impl<'a, T> crate::clone::Clone for Iter<'a, T> {
    fn clone(&self) -> Self { Self { inner: self.inner.clone() } }
}
impl<'a, T> crate::iter::Iterator for Iter<'a, T> {
    type Item = &'a T;
    fn next(&mut self) -> Option<Self::Item> { self.inner.take() }
    fn size_hint(&self) -> (usize, Option<usize>) { let len = self.inner.is_some() as usize; (len, Some(len)) }
}
impl<'a, T> crate::iter::DoubleEndedIterator for Iter<'a, T> {
    fn next_back(&mut self) -> Option<Self::Item> { self.inner.take() }
}
impl<'a, T> crate::iter::ExactSizeIterator for Iter<'a, T> {}
impl<'a, T> crate::iter::FusedIterator for Iter<'a, T> {}

/// An iterator over a Result success value.
#[derive(Debug)]
pub struct IterMut<'a, T> { inner: Option<&'a mut T> }
impl<'a, T> crate::iter::Iterator for IterMut<'a, T> {
    type Item = &'a mut T;
    fn next(&mut self) -> Option<Self::Item> { self.inner.take() }
    fn size_hint(&self) -> (usize, Option<usize>) { let len = self.inner.is_some() as usize; (len, Some(len)) }
}
impl<'a, T> crate::iter::DoubleEndedIterator for IterMut<'a, T> {
    fn next_back(&mut self) -> Option<Self::Item> { self.inner.take() }
}
impl<'a, T> crate::iter::ExactSizeIterator for IterMut<'a, T> {}
impl<'a, T> crate::iter::FusedIterator for IterMut<'a, T> {}

/// An iterator over a Result success value.
#[derive(Debug)]
pub struct IntoIter<T> { inner: Option<T> }
impl<T: crate::clone::Clone> crate::clone::Clone for IntoIter<T> {
    fn clone(&self) -> Self { Self { inner: self.inner.clone() } }
}
impl<T> crate::iter::Iterator for IntoIter<T> {
    type Item = T;
    fn next(&mut self) -> Option<Self::Item> { self.inner.take() }
    fn size_hint(&self) -> (usize, Option<usize>) { let len = self.inner.is_some() as usize; (len, Some(len)) }
}
impl<T> crate::iter::DoubleEndedIterator for IntoIter<T> {
    fn next_back(&mut self) -> Option<Self::Item> { self.inner.take() }
}
impl<T> crate::iter::ExactSizeIterator for IntoIter<T> {}
impl<T> crate::iter::FusedIterator for IntoIter<T> {}
impl<T, E> crate::iter::IntoIterator for Result<T, E> {
    type Item = T;
    type IntoIter = IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter { IntoIter { inner: self.ok() } }
}
impl<'a, T, E> crate::iter::IntoIterator for &'a Result<T, E> {
    type Item = &'a T;
    type IntoIter = Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter { self.iter() }
}
impl<'a, T, E> crate::iter::IntoIterator for &'a mut Result<T, E> {
    type Item = &'a mut T;
    type IntoIter = IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter { self.iter_mut() }
}
