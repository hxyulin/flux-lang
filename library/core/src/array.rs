//! Arrays' traits and methods, and their iterator by value, written
//! with const generics as rustc's `core` writes them.

use crate::clone::Clone;
use crate::cmp::{Eq, Ord, Ordering, PartialEq, PartialOrd};
use crate::convert::TryFrom;
use crate::default::Default;
use crate::fmt::{Debug, Formatter, Result};
use crate::intrinsics::{is_copy, read, write};
use crate::iter::{DoubleEndedIterator, ExactSizeIterator, IntoIterator, Iterator};
use crate::marker::Copy;
use crate::mem::{ManuallyDrop, MaybeUninit, drop};
use crate::ops::{Drop, FnMut};
use crate::option::Option::{self, None, Some};
use crate::slice::{Iter, IterMut};

macro_rules! array_tuple {
    (@type $ty:ident $value:ident) => { $ty };
    ($size:literal; $($value:ident),+ $(,)?) => {
        impl<T> From<[T; $size]> for ($(array_tuple!(@type T $value),)+) {
            fn from(array: [T; $size]) -> Self {
                let [$($value,)+] = array;
                ($($value,)+)
            }
        }

        impl<T> From<($(array_tuple!(@type T $value),)+)> for [T; $size] {
            fn from(tuple: ($(array_tuple!(@type T $value),)+)) -> Self {
                let ($($value,)+) = tuple;
                [$($value,)+]
            }
        }
    };
}
array_tuple!(1; a);
array_tuple!(2; a, b);
array_tuple!(3; a, b, c);
array_tuple!(4; a, b, c, d);
array_tuple!(5; a, b, c, d, e);
array_tuple!(6; a, b, c, d, e, f);
array_tuple!(7; a, b, c, d, e, f, g);
array_tuple!(8; a, b, c, d, e, f, g, h);
array_tuple!(9; a, b, c, d, e, f, g, h, i);
array_tuple!(10; a, b, c, d, e, f, g, h, i, j);
array_tuple!(11; a, b, c, d, e, f, g, h, i, j, k);
array_tuple!(12; a, b, c, d, e, f, g, h, i, j, k, l);

/// The slice's length did not match the array's length.
#[derive(Clone, Copy, Debug)]
pub struct TryFromSliceError(());

impl crate::fmt::Display for TryFromSliceError {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.write_str("could not convert slice to array")
    }
}

impl crate::error::Error for TryFromSliceError {}

impl<T: Copy, const N: usize> TryFrom<&[T]> for [T; N] {
    type Error = TryFromSliceError;

    fn try_from(slice: &[T]) -> crate::result::Result<[T; N], TryFromSliceError> {
        if slice.len() == N {
            // SAFETY: the slice has exactly the array's elements, which are Copy.
            crate::result::Result::Ok(unsafe { *(slice.as_ptr() as *const [T; N]) })
        } else {
            crate::result::Result::Err(TryFromSliceError(()))
        }
    }
}

impl<T: Copy, const N: usize> TryFrom<&mut [T]> for [T; N] {
    type Error = TryFromSliceError;

    fn try_from(slice: &mut [T]) -> crate::result::Result<[T; N], TryFromSliceError> {
        <[T; N]>::try_from(&*slice)
    }
}

impl<'a, T, const N: usize> TryFrom<&'a [T]> for &'a [T; N] {
    type Error = TryFromSliceError;

    fn try_from(slice: &'a [T]) -> crate::result::Result<Self, TryFromSliceError> {
        if slice.len() != N {
            return crate::result::Result::Err(TryFromSliceError(()));
        }
        // SAFETY: the length check establishes exactly one initialized array.
        // Array layout preserves the slice's alignment and borrowed allocation.
        crate::result::Result::Ok(unsafe { &*(slice.as_ptr() as *const [T; N]) })
    }
}

impl<'a, T, const N: usize> TryFrom<&'a mut [T]> for &'a mut [T; N] {
    type Error = TryFromSliceError;

    fn try_from(slice: &'a mut [T]) -> crate::result::Result<Self, TryFromSliceError> {
        if slice.len() != N {
            return crate::result::Result::Err(TryFromSliceError(()));
        }
        // SAFETY: the length and alignment match the array, and its unique
        // borrow retains the input lifetime without moving any element.
        crate::result::Result::Ok(unsafe { &mut *(slice.as_mut_ptr() as *mut [T; N]) })
    }
}

impl<T, I: crate::slice::SliceIndex<[T]>, const N: usize> crate::ops::Index<I> for [T; N] {
    type Output = I::Output;

    #[track_caller]
    fn index(&self, index: I) -> &I::Output {
        let slice: &[T] = self;
        crate::slice::SliceIndex::index(index, slice)
    }
}

impl<T, I: crate::slice::SliceIndex<[T]>, const N: usize> crate::ops::IndexMut<I> for [T; N] {
    #[track_caller]
    fn index_mut(&mut self, index: I) -> &mut I::Output {
        let slice: &mut [T] = self;
        crate::slice::SliceIndex::index_mut(index, slice)
    }
}

impl<T, const N: usize> crate::borrow::Borrow<[T]> for [T; N] {
    fn borrow(&self) -> &[T] { self }
}

impl<T, const N: usize> crate::borrow::BorrowMut<[T]> for [T; N] {
    fn borrow_mut(&mut self) -> &mut [T] { self }
}

/// An array of `N` elements, each `cb(i)` for its index `i`, made in
/// order.
pub fn from_fn<T, const N: usize, F: FnMut(usize) -> T>(mut cb: F) -> [T; N] {
    if !crate::mem::needs_drop::<T>() {
        let mut array: MaybeUninit<[T; N]> = MaybeUninit::uninit();
        let mut i = 0;
        while i < N {
            let value = cb(i);
            // SAFETY: `i` is the next unwritten slot in the array.
            unsafe { write((array.as_mut_ptr() as *mut T).add(i), value) };
            i += 1;
        }
        // SAFETY: every element is initialized.
        return unsafe { array.assume_init() };
    }
    // This guard owns exactly the prefix that has been initialized so far.
    let mut array: IntoIter<T, N> = IntoIter {
        data: MaybeUninit::uninit(),
        owner: crate::marker::PhantomData,
        start: 0,
        end: 0,
    };
    while array.end < N {
        let value = cb(array.end);
        // SAFETY: end is the next unwritten slot in the array.
        unsafe { write((array.data.as_mut_ptr() as *mut T).add(array.end), value) };
        array.end += 1;
    }
    let array = ManuallyDrop::new(array);
    // SAFETY: every element is initialized. Suppressing the guard's drop
    // transfers ownership of the entire array to the caller.
    unsafe { read(array.value.data.as_ptr()) }
}

/// Builds an array from clones of `value`, moving the original into the last
/// slot. An empty array drops the value without cloning it.
pub fn repeat<T: Clone, const N: usize>(value: T) -> [T; N] {
    let mut repeated = crate::iter::repeat_n(value, N);
    from_fn(|_| repeated.next().unwrap())
}

impl<T, const N: usize> [T; N] {
    /// An array of `f` applied to each element, in order.
    pub fn map<U, F: FnMut(T) -> U>(self, mut f: F) -> [U; N] {
        let mut iter = self.into_iter();
        from_fn(|_| match iter.next() {
            Some(item) => f(item),
            None => loop {},
        })
    }

    /// The array as a slice: `&self[..]`.
    pub const fn as_slice(&self) -> &[T] {
        self
    }

    /// The array as a mutable slice.
    pub const fn as_mut_slice(&mut self) -> &mut [T] {
        self
    }

    /// An array of references to each element.
    pub const fn each_ref(&self) -> [&T; N] {
        let mut refs = MaybeUninit::<[&T; N]>::uninit();
        let output = refs.as_mut_ptr().cast::<&T>();
        let mut i = 0;
        while i < N {
            // SAFETY: output points to N reference slots, each written once.
            unsafe { output.add(i).write(&self[i]) };
            i += 1;
        }
        // SAFETY: the loop initialized every slot.
        unsafe { refs.assume_init() }
    }

    /// An array of exclusive references to each element.
    pub const fn each_mut(&mut self) -> [&mut T; N] {
        let mut refs = MaybeUninit::<[&mut T; N]>::uninit();
        let output = refs.as_mut_ptr().cast::<&mut T>();
        let input = self as *mut [T; N] as *mut T;
        let mut i = 0;
        while i < N {
            // SAFETY: both pointers address N elements, and each index is
            // borrowed and written exactly once under the exclusive input borrow.
            unsafe { output.add(i).write(&mut *input.add(i)) };
            i += 1;
        }
        // SAFETY: the loop initialized every slot with a disjoint reference.
        unsafe { refs.assume_init() }
    }
}

/// An iterator over an array's elements by value: what `for x in array`
/// and `array.into_iter()` give. Dropping it drops the elements it has
/// not given.
pub struct IntoIter<T, const N: usize> {
    data: MaybeUninit<[T; N]>,
    owner: crate::marker::PhantomData<T>,
    start: usize,
    end: usize,
}

impl<T, const N: usize> IntoIter<T, N> {
    /// Creates an iterator that owns the array's elements.
    #[deprecated(since = "1.59.0", note = "use `IntoIterator::into_iter` instead")]
    pub fn new(array: [T; N]) -> Self {
        IntoIterator::into_iter(array)
    }

    /// Exclusive access to elements not yielded by this iterator.
    pub fn as_mut_slice(&mut self)->&mut [T] {
        // SAFETY: exactly start..end remains initialized; the iterator is
        // exclusively borrowed, so these elements cannot also be yielded.
        unsafe {crate::slice::from_raw_parts_mut((self.data.as_mut_ptr() as *mut T).add(self.start),self.end-self.start)}
    }

    /// The elements not given yet.
    pub fn as_slice(&self) -> &[T] {
        // SAFETY: only start..end is initialized; all other slots may have
        // been moved out of or may never have been written by Clone.
        unsafe { crate::slice::from_raw_parts((self.data.as_ptr() as *const T).add(self.start), self.end - self.start) }
    }
}

impl<T: Debug, const N: usize> Debug for IntoIter<T, N> {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        f.debug_tuple("IntoIter").field(&self.as_slice()).finish()
    }
}

impl<T, const N: usize> IntoIterator for [T; N] {
    type Item = T;
    type IntoIter = IntoIter<T, N>;
    const __CONST_SIZE: Option<usize> = Some(N);

    fn into_iter(self) -> IntoIter<T, N> {
        IntoIter {
            data: MaybeUninit::new(self),
            owner: crate::marker::PhantomData,
            start: 0,
            end: N,
        }
    }
}

impl<'a, T, const N: usize> IntoIterator for &'a [T; N] {
    type Item = &'a T;
    type IntoIter = Iter<'a, T>;
    const __CONST_SIZE: Option<usize> = Some(N);

    fn into_iter(self) -> Iter<'a, T> {
        self.iter()
    }
}

impl<'a, T, const N: usize> IntoIterator for &'a mut [T; N] {
    type Item = &'a mut T;
    type IntoIter = IterMut<'a, T>;
    const __CONST_SIZE: Option<usize> = Some(N);

    fn into_iter(self) -> IterMut<'a, T> {
        self.iter_mut()
    }
}

impl<T: Clone, const N: usize> Clone for IntoIter<T, N> {
    fn clone(&self) -> IntoIter<T, N> {
        let mut cloned: IntoIter<T, N> = IntoIter { data: MaybeUninit::uninit(), owner: crate::marker::PhantomData, start: 0, end: 0 };
        for item in self.as_slice() {
            let item = item.clone();
            // SAFETY: end is below the array capacity. Publish the initialized
            // prefix only after writing; a Clone panic drops that prefix once.
            unsafe { write((cloned.data.as_mut_ptr() as *mut T).add(cloned.end), item); }
            cloned.end += 1;
        }
        cloned
    }
}

impl<T, const N: usize> Iterator for IntoIter<T, N> {
    type Item = T;
    const __TRUSTED_LEN: bool = true;

    fn next(&mut self) -> Option<T> {
        if self.start < self.end {
            // SAFETY: this is an initialized live slot; advancing start
            // transfers its ownership to the caller exactly once.
            let item = unsafe { read((self.data.as_ptr() as *const T).add(self.start)) };
            self.start += 1;
            Some(item)
        } else {
            None
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.end - self.start;
        (n, Some(n))
    }
}

impl<T, const N: usize> ExactSizeIterator for IntoIter<T, N> {}
impl<T, const N: usize> crate::iter::FusedIterator for IntoIter<T, N> {}

impl<T, const N: usize> Default for IntoIter<T, N> {
    fn default() -> Self {
        Self { data: MaybeUninit::uninit(), owner: crate::marker::PhantomData, start: 0, end: 0 }
    }
}

impl<T, const N: usize> DoubleEndedIterator for IntoIter<T, N> {
    fn next_back(&mut self) -> Option<T> {
        if self.start < self.end {
            self.end -= 1;
            // SAFETY: the old live range contained this slot; decrementing
            // end removes it before ownership passes to the caller.
            Some(unsafe { read((self.data.as_ptr() as *const T).add(self.end)) })
        } else {
            None
        }
    }

    /// As rustc's (through `advance_back_by`): the `n` elements skipped
    /// are dropped as one slice, front to back, before the one returned.
    fn nth_back(&mut self, n: usize) -> Option<T> {
        let left = self.end - self.start;
        let step = if n < left { n } else { left };
        let mut i = self.end - step;
        let end = self.end;
        self.end -= step;
        while i < end {
            // SAFETY: these initialized slots were removed from the live
            // interval before dropping, so the iterator cannot drop them again.
            drop(unsafe { read((self.data.as_ptr() as *const T).add(i)) });
            i += 1;
        }
        self.next_back()
    }
}

impl<T, const N: usize> Drop for IntoIter<T, N> {
    fn drop(&mut self) {
        while self.start < self.end {
            let index = self.start;
            self.start += 1;
            // SAFETY: index belonged to the live interval and was removed
            // before dropping its initialized payload.
            drop(unsafe { read((self.data.as_ptr() as *const T).add(index)) });
        }
    }
}

impl<T: Copy, const N: usize> Copy for [T; N] {}

/// A copy if `T` is `Copy`, as rustc's specialization makes it, else
/// each element's clone in turn.
impl<T: Clone, const N: usize> Clone for [T; N] {
    fn clone(&self) -> [T; N] {
        if is_copy::<T>() {
            unsafe { read(self) }
        } else {
            from_fn(|i| self[i].clone())
        }
    }
}

impl<A: PartialEq<B>, B, const N: usize> PartialEq<[B; N]> for [A; N] {
    fn eq(&self, other: &[B; N]) -> bool {
        self[..] == other[..]
    }

    fn ne(&self, other: &[B; N]) -> bool {
        self[..] != other[..]
    }
}

impl<A: PartialEq<B>, B, const N: usize> PartialEq<[B]> for [A; N] {
    fn eq(&self, other: &[B]) -> bool {
        self[..] == other[..]
    }

    fn ne(&self, other: &[B]) -> bool {
        self[..] != other[..]
    }
}

impl<A, B: PartialEq<A>, const N: usize> PartialEq<[A; N]> for [B] {
    fn eq(&self, other: &[A; N]) -> bool {
        self[..] == other[..]
    }

    fn ne(&self, other: &[A; N]) -> bool {
        self[..] != other[..]
    }
}

impl<A: PartialEq<B>, B, const N: usize> PartialEq<&[B]> for [A; N] {
    fn eq(&self, other: &&[B]) -> bool {
        self[..] == other[..]
    }

    fn ne(&self, other: &&[B]) -> bool {
        self[..] != other[..]
    }
}

impl<A, B: PartialEq<A>, const N: usize> PartialEq<[A; N]> for &[B] {
    fn eq(&self, other: &[A; N]) -> bool {
        self[..] == other[..]
    }

    fn ne(&self, other: &[A; N]) -> bool {
        self[..] != other[..]
    }
}

impl<A: PartialEq<B>, B, const N: usize> PartialEq<&mut [B]> for [A; N] {
    fn eq(&self, other: &&mut [B]) -> bool {
        self[..] == other[..]
    }

    fn ne(&self, other: &&mut [B]) -> bool {
        self[..] != other[..]
    }
}

impl<A, B: PartialEq<A>, const N: usize> PartialEq<[A; N]> for &mut [B] {
    fn eq(&self, other: &[A; N]) -> bool {
        self[..] == other[..]
    }

    fn ne(&self, other: &[A; N]) -> bool {
        self[..] != other[..]
    }
}

impl<T: Eq, const N: usize> Eq for [T; N] {}

/// Arrays compare as slices do.
impl<T: PartialOrd, const N: usize> PartialOrd for [T; N] {
    fn partial_cmp(&self, other: &[T; N]) -> Option<Ordering> {
        PartialOrd::partial_cmp(&&self[..], &&other[..])
    }
}

impl<T: Ord, const N: usize> Ord for [T; N] {
    fn cmp(&self, other: &[T; N]) -> Ordering {
        Ord::cmp(&&self[..], &&other[..])
    }
}

impl<T: Debug, const N: usize> Debug for [T; N] {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        Debug::fmt(&&self[..], f)
    }
}

// `Default` for arrays of up to 32 elements, as rustc's `core` has it:
// those of none for any element type.
impl<T> Default for [T; 0] {
    fn default() -> [T; 0] {
        []
    }
}
impl<T: Default> Default for [T; 1] { fn default() -> [T; 1] { [T::default()] } }
impl<T: Default> Default for [T; 2] { fn default() -> [T; 2] { [T::default(), T::default()] } }
impl<T: Default> Default for [T; 3] { fn default() -> [T; 3] { [T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 4] { fn default() -> [T; 4] { [T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 5] { fn default() -> [T; 5] { [T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 6] { fn default() -> [T; 6] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 7] { fn default() -> [T; 7] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 8] { fn default() -> [T; 8] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 9] { fn default() -> [T; 9] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 10] { fn default() -> [T; 10] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 11] { fn default() -> [T; 11] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 12] { fn default() -> [T; 12] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 13] { fn default() -> [T; 13] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 14] { fn default() -> [T; 14] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 15] { fn default() -> [T; 15] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 16] { fn default() -> [T; 16] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 17] { fn default() -> [T; 17] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 18] { fn default() -> [T; 18] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 19] { fn default() -> [T; 19] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 20] { fn default() -> [T; 20] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 21] { fn default() -> [T; 21] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 22] { fn default() -> [T; 22] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 23] { fn default() -> [T; 23] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 24] { fn default() -> [T; 24] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 25] { fn default() -> [T; 25] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 26] { fn default() -> [T; 26] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 27] { fn default() -> [T; 27] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 28] { fn default() -> [T; 28] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 29] { fn default() -> [T; 29] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 30] { fn default() -> [T; 30] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 31] { fn default() -> [T; 31] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }
impl<T: Default> Default for [T; 32] { fn default() -> [T; 32] { [T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default(), T::default()] } }

/// Views one shared value as an array of length one without copying it.
pub const fn from_ref<T>(value:&T)->&[T;1] {
    // SAFETY: a one-element array has the size and alignment of its element.
    unsafe {&*(value as *const T as *const [T;1])}
}
/// Views one exclusive value as an array of length one without copying it.
pub const fn from_mut<T>(value:&mut T)->&mut [T;1] {
    // SAFETY: the returned view preserves the input's exclusive loan and layout.
    unsafe {&mut *(value as *mut T as *mut [T;1])}
}
