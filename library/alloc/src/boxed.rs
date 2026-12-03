//! `Box<T>`: a value on the heap, owned. It dereferences to the value
//! as a built-in pointer does (`#[lang = "owned_box"]`): `*b` may be
//! moved out of, and is mutable where `b` is. Dropping it drops the
//! value (its `Drop`), then frees its memory (its field's); a box whose
//! value was moved out of only frees it.

use core::cmp::Ordering;
use core::fmt;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ops::{Deref, DerefMut};
use core::ptr::{self, NonNull};

use crate::alloc::{Allocator, Global, Layout, handle_alloc_error};

#[lang = "owned_box"]
pub struct Box<T: ?Sized, A: Allocator = Global> {
    ptr: Unique<T, A>,
    marker: PhantomData<T>,
}

// SAFETY: Box uniquely owns its allocation; moving it transfers ownership of T.
unsafe impl<T: ?Sized + core::marker::Send, A: Allocator + Send> core::marker::Send for Box<T, A> {}
// SAFETY: sharing Box exposes only shared access to its owned T.
unsafe impl<T: ?Sized + core::marker::Sync, A: Allocator + Sync> core::marker::Sync for Box<T, A> {}

/// A box's memory, which dropping frees.
struct Unique<T: ?Sized, A: Allocator> {
    ptr: NonNull<T>,
    allocator: A,
}

// SAFETY: deallocation uses only pointer metadata, never the payload or
// its references. Box's own marker records ownership of the payload.
unsafe impl<#[may_dangle] T: ?Sized, A: Allocator> Drop for Unique<T, A> {
    fn drop(&mut self) {
        // SAFETY: the allocation's pointer and DST metadata retain its layout
        // after the payload was dropped or moved. No reference to T is made.
        let layout = unsafe { Layout::for_value_raw(self.ptr.as_ptr()) };
        if layout.size() != 0 {
            // SAFETY: this allocation belongs to allocator and is freed once.
            unsafe { self.allocator.deallocate(self.ptr.cast::<u8>(), layout) };
        }
    }
}

impl<T> Box<T> {
    /// `x`, moved to the heap; a value without size takes no memory.
    pub fn new(x: T) -> Box<T> {
        Self::new_in(x, Global)
    }

    /// Allocates space for a `T` without initializing it.
    pub fn new_uninit() -> Box<MaybeUninit<T>> {
        Self::allocate_uninit(Global)
    }

    /// Allocates space for a `T` and fills it with zero bytes.
    pub fn new_zeroed() -> Box<MaybeUninit<T>> {
        let mut boxed = Self::new_uninit();
        // SAFETY: the box owns storage for one T and is aligned even for a ZST.
        unsafe { boxed.as_mut_ptr().write_bytes(0, 1) };
        boxed
    }
}

impl<T, A: Allocator> Box<T, A> {
    /// Moves a value into a box backed by the given allocator.
    pub fn new_in(value: T, allocator: A) -> Self {
        Box::write(Self::allocate_uninit(allocator), value)
    }

    fn allocate_uninit(allocator: A) -> Box<MaybeUninit<T>, A> {
        let layout = Layout::new::<T>();
        let ptr = if layout.size() == 0 {
            NonNull::dangling()
        } else {
            match allocator.allocate(layout) {
                Ok(block) => block.cast::<MaybeUninit<T>>(),
                Err(_) => handle_alloc_error(layout),
            }
        };
        Box { ptr: Unique { ptr, allocator }, marker: PhantomData }
    }

    /// Takes the value and leaves its allocation available for reuse.
    pub fn take(boxed: Self) -> (T, Box<MaybeUninit<T>, A>) {
        let (raw, allocator) = Self::into_raw_with_allocator(boxed);
        // SAFETY: the initialized value is moved out exactly once. The box
        // reconstructed over the same allocation now owns uninitialized storage.
        unsafe { (raw.read(), Box::from_raw_in(raw.cast::<MaybeUninit<T>>(), allocator)) }
    }

    /// Transforms the value, reusing its allocation when the layouts match.
    pub fn map<U>(boxed: Self, f: impl FnOnce(T) -> U) -> Box<U, A> {
        let (value, storage) = Self::take(boxed);
        let (ptr, allocator) = Box::into_non_null_with_allocator(storage);
        let old = Layout::new::<T>();
        if old == Layout::new::<U>() {
            // SAFETY: the layout is identical. The new box owns the storage
            // before calling f, so a panic still releases the allocation.
            let storage = unsafe { Box::from_non_null_in(ptr.cast::<MaybeUninit<U>>(), allocator) };
            Box::write(storage, f(value))
        } else {
            if old.size() != 0 {
                // SAFETY: ptr owns the old nonempty block, with its original layout.
                unsafe { allocator.deallocate(ptr.cast::<u8>(), old) };
            }
            Box::new_in(f(value), allocator)
        }
    }
}

impl<T: ?Sized> Box<T> {
    /// The box's pointer, which the caller now owns.
    pub fn into_raw(b: Box<T>) -> *mut T {
        Self::into_non_null(b).as_ptr()
    }

    /// Gives the caller ownership of the non-null pointer and its value.
    pub fn into_non_null(b: Box<T>) -> NonNull<T> {
        let (ptr, _) = Self::into_non_null_with_allocator(b);
        ptr
    }

    /// The box that owns `raw`, which `into_raw` gave.
    pub unsafe fn from_raw(raw: *mut T) -> Box<T> {
        // SAFETY: from_raw requires the same allocation as from_non_null.
        unsafe { Self::from_non_null(NonNull::new_unchecked(raw)) }
    }

    /// Takes ownership of the value and storage addressed by `ptr`.
    ///
    /// # Safety
    ///
    /// `ptr` must address an initialized value with the layout and allocation
    /// required by this box. The caller transfers exclusive ownership.
    pub unsafe fn from_non_null(ptr: NonNull<T>) -> Box<T> {
        // SAFETY: the supplied allocation belongs to Global.
        unsafe { Self::from_non_null_in(ptr, Global) }
    }
}

impl<T: ?Sized, A: Allocator> Box<T, A> {
    /// Takes ownership of the value and storage allocated by `allocator`.
    ///
    /// # Safety
    ///
    /// The pointer must meet `Box::from_raw`'s validity and layout requirements
    /// and refer to a block owned by `allocator`.
    pub unsafe fn from_raw_in(raw: *mut T, allocator: A) -> Self {
        // SAFETY: the caller supplies a non-null pointer and allocator.
        unsafe { Self::from_non_null_in(NonNull::new_unchecked(raw), allocator) }
    }

    /// Takes ownership of the value and storage addressed by `ptr`.
    ///
    /// # Safety
    ///
    /// The arguments must satisfy `Box::from_raw_in`'s requirements.
    pub unsafe fn from_non_null_in(ptr: NonNull<T>, allocator: A) -> Self {
        Box { ptr: Unique { ptr, allocator }, marker: PhantomData }
    }

    /// Transfers ownership of the allocation and its allocator.
    pub fn into_raw_with_allocator(b: Self) -> (*mut T, A) {
        let (ptr, allocator) = Self::into_non_null_with_allocator(b);
        (ptr.as_ptr(), allocator)
    }

    /// Transfers ownership of the non-null allocation and its allocator.
    pub fn into_non_null_with_allocator(b: Self) -> (NonNull<T>, A) {
        let b = core::mem::ManuallyDrop::new(b);
        // SAFETY: the box will not drop its allocator. Ownership transfers
        // to the caller along with its block.
        let allocator = unsafe { ptr::read(&b.ptr.allocator) };
        (b.ptr.ptr, allocator)
    }

    /// Returns the allocator used by this box.
    pub fn allocator(b: &Self) -> &A {
        &b.ptr.allocator
    }

    /// Borrows the box's pointer without creating a reference to its value.
    pub fn as_ptr(b: &Self) -> *const T {
        b.ptr.ptr.as_ptr()
    }

    /// Borrows a mutable pointer without creating a reference to the value.
    pub fn as_mut_ptr(b: &mut Self) -> *mut T {
        b.ptr.ptr.as_ptr()
    }

    /// The value, never freed.
    pub fn leak<'a>(b: Self) -> &'a mut T
    where A: 'a {
        let (ptr, allocator) = Self::into_raw_with_allocator(b);
        core::mem::forget(allocator);
        // SAFETY: the box transfers exclusive ownership and the allocator is retained.
        unsafe { &mut *ptr }
    }
}

impl<T, A: Allocator> Box<MaybeUninit<T>, A> {
    /// Returns ownership of the initialized value.
    ///
    /// # Safety
    ///
    /// The boxed storage must contain a valid `T`.
    pub unsafe fn assume_init(self) -> Box<T, A> {
        let (raw, allocator) = Box::into_raw_with_allocator(self);
        // SAFETY: the caller initialized T and MaybeUninit<T> has T's layout.
        unsafe { Box::from_raw_in(raw.cast::<T>(), allocator) }
    }

    /// Initializes the boxed storage and returns ownership of the value.
    pub fn write(boxed: Self, value: T) -> Box<T, A> {
        let (raw, allocator) = Box::into_raw_with_allocator(boxed);
        let raw = raw.cast::<T>();
        // SAFETY: MaybeUninit<T> has T's layout. This writes into the owned
        // storage before reconstructing a box that will drop T.
        unsafe {
            raw.write(value);
            Box::from_raw_in(raw, allocator)
        }
    }
}

impl<T: ?Sized, A: Allocator> Deref for Box<T, A> {
    type Target = T;

    fn deref(&self) -> &T {
        &**self
    }
}

impl<T: ?Sized, A: Allocator> DerefMut for Box<T, A> {
    fn deref_mut(&mut self) -> &mut T {
        &mut **self
    }
}

#[rustc_intrinsic]
unsafe fn __box_call_once<Args, F: FnOnce<Args> + ?Sized>(f: *mut F, args: Args) -> F::Output { loop {} }

// The vtable's owning entry consumes the payload through a thin pointer.
#[lang = "box_call_once"]
unsafe fn __boxed_call_once<Args, F: FnOnce<Args>>(f: *mut F, args: Args) -> F::Output {
    // SAFETY: the caller transfers the owned, initialized payload exactly once.
    let value = unsafe { ptr::read(f) };
    F::call_once(value, args)
}

impl<Args, F: FnOnce<Args> + ?Sized, A: Allocator> FnOnce<Args> for Box<F, A> {
    type Output = F::Output;

    fn call_once(self, args: Args) -> F::Output {
        let boxed = core::mem::ManuallyDrop::new(self);
        // SAFETY: boxed will not drop its Unique. This local keeps the
        // allocation live during the call and frees it on return or unwind.
        let storage = unsafe { ptr::read(&boxed.ptr) };
        // SAFETY: the owning call consumes the initialized payload.
        unsafe { __box_call_once(storage.ptr.as_ptr(), args) }
    }
}

impl<Args, F: FnMut<Args> + ?Sized, A: Allocator> FnMut<Args> for Box<F, A> {
    fn call_mut(&mut self, args: Args) -> F::Output { F::call_mut(&mut **self, args) }
}

impl<Args, F: Fn<Args> + ?Sized, A: Allocator> Fn<Args> for Box<F, A> {
    fn call(&self, args: Args) -> F::Output { F::call(&**self, args) }
}

impl<T: ?Sized, A: Allocator> core::borrow::Borrow<T> for Box<T, A> {
    fn borrow(&self) -> &T { &**self }
}
impl<T: ?Sized, A: Allocator> core::borrow::BorrowMut<T> for Box<T, A> {
    fn borrow_mut(&mut self) -> &mut T { &mut **self }
}

/// The value; the field frees the memory after.
// SAFETY: this destructor only drops the owned payload. PhantomData<T>
// retains its destructor's requirements; dangling references without a
// destructor are never inspected. Unique deallocates using metadata alone.
unsafe impl<#[may_dangle] T: ?Sized, A: Allocator> Drop for Box<T, A> {
    fn drop(&mut self) {
        unsafe { ptr::drop_in_place(self.ptr.ptr.as_ptr()) };
    }
}

impl<T: Clone, A: Allocator + Clone> Clone for Box<T, A> {
    fn clone(&self) -> Self {
        Box::new_in((**self).clone(), Self::allocator(self).clone())
    }
}

impl<T: Clone, A: Allocator + Clone> Clone for Box<[T], A> {
    fn clone(&self) -> Self {
        let mut values = crate::vec::Vec::with_capacity_in(self.len(), Self::allocator(self).clone());
        values.extend_from_slice(self);
        values.into_boxed_slice()
    }
}

impl Box<str> {
    /// Converts this box to a string without reallocating.
    pub fn into_string(self) -> crate::string::String {
        crate::string::String::from(self)
    }
}

impl<A: Allocator> Box<str, A> {
    /// Reuses the string allocation as its UTF-8 byte slice.
    pub fn into_boxed_bytes(self) -> Box<[u8], A> {
        let (raw, allocator) = Box::into_raw_with_allocator(self);
        // SAFETY: str and [u8] have identical size, alignment and length metadata.
        unsafe { Box::from_raw_in(raw as *mut [u8], allocator) }
    }
}

impl<A: Allocator> From<Box<str, A>> for Box<[u8], A> {
    fn from(value: Box<str, A>) -> Self {
        value.into_boxed_bytes()
    }
}

impl Clone for Box<str> {
    fn clone(&self) -> Box<str> {
        Box::from(&**self)
    }
}

impl From<&str> for Box<str> {
    fn from(s: &str) -> Box<str> {
        let bytes = s.as_bytes().to_vec().into_boxed_slice();
        // SAFETY: the bytes came from a string, so remain valid UTF-8. A boxed
        // byte slice and a boxed string have the same allocation layout.
        unsafe { Box::from_raw(Box::into_raw(bytes) as *mut str) }
    }
}

impl From<&mut str> for Box<str> {
    fn from(value: &mut str) -> Self { Self::from(&*value) }
}

macro_rules! collect_boxed_str {
    ($($element:ty),+) => { $(
        impl FromIterator<$element> for Box<str> {
            fn from_iter<I: IntoIterator<Item = $element>>(iter: I) -> Self {
                iter.into_iter().collect::<crate::string::String>().into_boxed_str()
            }
        }
    )+ };
}
collect_boxed_str!(char, crate::string::String, Box<str>);

macro_rules! collect_borrowed_boxed_str {
    ($($element:ty),+) => { $(
        impl<'a> FromIterator<$element> for Box<str> {
            fn from_iter<I: IntoIterator<Item = $element>>(iter: I) -> Self {
                iter.into_iter().collect::<crate::string::String>().into_boxed_str()
            }
        }
    )+ };
}
collect_borrowed_boxed_str!(&'a char, &'a str, crate::borrow::Cow<'a, str>);

impl<T> FromIterator<T> for Box<[T]> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Box<[T]> {
        crate::vec::Vec::from_iter(iter).into_boxed_slice()
    }
}

impl<T: Default> Default for Box<T> {
    fn default() -> Box<T> {
        Box::new(T::default())
    }
}

impl<T> Default for Box<[T]> {
    fn default() -> Self { crate::vec::Vec::new().into_boxed_slice() }
}

impl Default for Box<str> {
    fn default() -> Self { Box::from("") }
}

impl<T: Clone> From<&[T]> for Box<[T]> {
    fn from(value: &[T]) -> Self { value.to_vec().into_boxed_slice() }
}

impl<T: Clone> From<&mut [T]> for Box<[T]> {
    fn from(value: &mut [T]) -> Self { Self::from(&*value) }
}

impl From<crate::string::String> for Box<str> {
    fn from(value: crate::string::String) -> Self { value.into_boxed_str() }
}

impl<T, A: Allocator> IntoIterator for Box<[T], A> {
    type Item = T;
    type IntoIter = crate::vec::IntoIter<T, A>;
    fn into_iter(self) -> Self::IntoIter { self.into_vec().into_iter() }
}

/// The remaining elements of an owned boxed array.
pub struct BoxedArrayIntoIter<T, const N: usize, A: Allocator = Global> {
    inner: crate::vec::IntoIter<T, A>,
}

impl<T, const N: usize, A: Allocator> BoxedArrayIntoIter<T, N, A> {
    pub fn as_slice(&self) -> &[T] { self.inner.as_slice() }
    pub fn as_mut_slice(&mut self) -> &mut [T] { self.inner.as_mut_slice() }
}

impl<T, const N: usize, A: Allocator> Iterator for BoxedArrayIntoIter<T, N, A> {
    type Item = T;
    const __TRUSTED_LEN: bool = true;

    fn next(&mut self) -> Option<T> { self.inner.next() }
    fn size_hint(&self) -> (usize, Option<usize>) { self.inner.size_hint() }
}

impl<T, const N: usize, A: Allocator> DoubleEndedIterator for BoxedArrayIntoIter<T, N, A> {
    fn next_back(&mut self) -> Option<T> { self.inner.next_back() }
}

impl<T, const N: usize, A: Allocator> ExactSizeIterator for BoxedArrayIntoIter<T, N, A> {}
impl<T, const N: usize, A: Allocator> core::iter::FusedIterator for BoxedArrayIntoIter<T, N, A> {}

impl<T: Clone, const N: usize, A: Allocator + Clone> Clone for BoxedArrayIntoIter<T, N, A> {
    fn clone(&self) -> Self { Self { inner: self.inner.clone() } }
}

impl<T: fmt::Debug, const N: usize, A: Allocator> fmt::Debug for BoxedArrayIntoIter<T, N, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("BoxedArrayIntoIter").field(&self.as_slice()).finish()
    }
}

impl<T, const N: usize, A: Allocator> IntoIterator for Box<[T; N], A> {
    type Item = T;
    type IntoIter = BoxedArrayIntoIter<T, N, A>;

    fn into_iter(self) -> Self::IntoIter {
        let slice: Box<[T], A> = self;
        BoxedArrayIntoIter { inner: slice.into_iter() }
    }
}

impl<'a, T, A: Allocator> IntoIterator for &'a Box<[T], A> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter { self.iter() }
}

impl<'a, T, A: Allocator> IntoIterator for &'a mut Box<[T], A> {
    type Item = &'a mut T;
    type IntoIter = core::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter { self.iter_mut() }
}

impl<'a, T, const N: usize, A: Allocator> IntoIterator for &'a Box<[T; N], A> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter { (**self).iter() }
}

impl<'a, T, const N: usize, A: Allocator> IntoIterator for &'a mut Box<[T; N], A> {
    type Item = &'a mut T;
    type IntoIter = core::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter { (**self).iter_mut() }
}

impl<T: ?Sized + PartialEq, A: Allocator> PartialEq for Box<T, A> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: ?Sized + Eq, A: Allocator> Eq for Box<T, A> {}

impl<T: ?Sized + PartialOrd, A: Allocator> PartialOrd for Box<T, A> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        (**self).partial_cmp(&**other)
    }
}

impl<T: ?Sized + Ord, A: Allocator> Ord for Box<T, A> {
    fn cmp(&self, other: &Self) -> Ordering {
        (**self).cmp(&**other)
    }
}

impl<T: ?Sized + fmt::Debug, A: Allocator> fmt::Debug for Box<T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl<T: ?Sized + fmt::Display, A: Allocator> fmt::Display for Box<T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&**self, f)
    }
}

impl<T> Box<[T]> {
    /// Room for `len` elements, without initializing or dropping any `T`.
    /// Zero-sized elements require no allocation, but retain their length.
    pub fn new_uninit_slice(len: usize) -> Box<[core::mem::MaybeUninit<T>]> {
        let mut values = crate::vec::Vec::<core::mem::MaybeUninit<T>>::with_capacity(len);
        // SAFETY: the vector has room for `len` elements (including ZSTs), and
        // uninitialized storage is valid for MaybeUninit<T>. Its elements do
        // not drop T. The boxed slice retains the exact allocation layout.
        unsafe { values.set_len(len) };
        values.into_boxed_slice()
    }

    /// Allocates space for `len` elements and fills it with zero bytes.
    pub fn new_zeroed_slice(len: usize) -> Box<[MaybeUninit<T>]> {
        let mut boxed = Self::new_uninit_slice(len);
        // SAFETY: the slice owns storage for len elements of MaybeUninit<T>.
        unsafe { boxed.as_mut_ptr().write_bytes(0, len) };
        boxed
    }
}

impl<T, A: Allocator> Box<[T], A> {
    /// The elements, as a vector with room for them alone.
    pub fn into_vec(self) -> crate::vec::Vec<T, A> {
        let len = self.len();
        let (ptr, allocator) = Self::into_raw_with_allocator(self);
        // SAFETY: the slice's allocation matches exactly len elements.
        unsafe { crate::vec::Vec::from_raw_parts_in(ptr as *mut T, len, len, allocator) }
    }
}

impl<T, A: Allocator> Box<[MaybeUninit<T>], A> {
    /// Returns ownership of the initialized elements.
    ///
    /// # Safety
    ///
    /// Every element must contain a valid `T`.
    pub unsafe fn assume_init(self) -> Box<[T], A> {
        let (raw, allocator) = Self::into_raw_with_allocator(self);
        // SAFETY: the cast retains the slice length and element layout, and
        // the caller initialized every element.
        unsafe { Box::from_raw_in(raw as *mut [T], allocator) }
    }
}

impl<T, A: Allocator> From<crate::vec::Vec<T, A>> for Box<[T], A> {
    fn from(v: crate::vec::Vec<T, A>) -> Self {
        v.into_boxed_slice()
    }
}

impl<T, const N: usize> From<[T; N]> for Box<[T]> {
    fn from(values: [T; N]) -> Box<[T]> { crate::vec::Vec::from(values).into_boxed_slice() }
}

impl<T, const N: usize, A: Allocator> TryFrom<Box<[T], A>> for Box<[T; N], A> {
    type Error = Box<[T], A>;

    fn try_from(values: Box<[T], A>) -> Result<Self, Self::Error> {
        if values.len() != N {
            return Err(values);
        }
        // SAFETY: with N elements, the slice and array have the same layout.
        // The cast drops the slice metadata and transfers the same allocation.
        let (pointer, allocator) = Box::into_raw_with_allocator(values);
        Ok(unsafe { Box::from_raw_in(pointer as *mut [T; N], allocator) })
    }
}

impl<T, const N: usize, A: Allocator> TryFrom<crate::vec::Vec<T, A>> for Box<[T; N], A> {
    type Error = crate::vec::Vec<T, A>;

    fn try_from(values: crate::vec::Vec<T, A>) -> Result<Self, Self::Error> {
        if values.len() != N {
            return Err(values);
        }
        let (pointer, allocator) = Box::into_raw_with_allocator(values.into_boxed_slice());
        // SAFETY: the owned allocation now has the length and layout of [T; N].
        Ok(unsafe { Box::from_raw_in(pointer as *mut [T; N], allocator) })
    }
}

impl<T> From<T> for Box<T> {
    fn from(t: T) -> Box<T> {
        Box::new(t)
    }
}

impl<'a, E: core::error::Error + 'a> From<E> for Box<dyn core::error::Error + 'a> {
    fn from(error: E) -> Self { Box::new(error) }
}

impl<E: core::error::Error> core::error::Error for Box<E> {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> { (**self).source() }
}

// The carrier is authenticated by its intrinsic identity and resolved helper
// metadata. Monomorphization selects an ordinary body; no runtime test occurs.
#[rustc_intrinsic]
#[rustc_sized_dispatch(0, __boxed_last_sized, __boxed_last_fallback)]
fn __sized_dispatch<I: Iterator + ?Sized, A: Allocator>(iter: Box<I, A>) -> Option<I::Item> { loop {} }

fn __boxed_last_sized<I: Iterator, A: Allocator>(iter: Box<I, A>) -> Option<I::Item> { (*iter).last() }
fn __boxed_last_fallback<I: Iterator + ?Sized, A: Allocator>(mut iter: Box<I, A>) -> Option<I::Item> {
    let mut last = None;
    while let Some(value) = iter.next() { last = Some(value); }
    last
}

impl<I: Iterator + ?Sized, A: Allocator> Iterator for Box<I, A> {
    type Item = I::Item;
    fn next(&mut self) -> Option<I::Item> { (**self).next() }
    fn size_hint(&self) -> (usize, Option<usize>) { (**self).size_hint() }
    fn nth(&mut self, n: usize) -> Option<I::Item> { (**self).nth(n) }
    fn last(self) -> Option<I::Item> { __sized_dispatch(self) }
}
impl<I: core::iter::DoubleEndedIterator + ?Sized, A: Allocator> core::iter::DoubleEndedIterator for Box<I, A> {
    fn next_back(&mut self) -> Option<I::Item> { (**self).next_back() }
    fn nth_back(&mut self, n: usize) -> Option<I::Item> { (**self).nth_back(n) }
}
impl<I: core::iter::ExactSizeIterator + ?Sized, A: Allocator> core::iter::ExactSizeIterator for Box<I, A> {
    fn len(&self) -> usize { (**self).len() }
}
impl<I: core::iter::FusedIterator + ?Sized, A: Allocator> core::iter::FusedIterator for Box<I, A> {}

impl<'a, E: core::error::Error + Send + Sync + 'a> From<E> for Box<dyn core::error::Error + Send + Sync + 'a> {
    fn from(error: E) -> Self { Box::new(error) }
}

struct MessageError(crate::string::String);
impl core::fmt::Display for MessageError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { core::fmt::Display::fmt(&self.0, f) }
}
impl core::fmt::Debug for MessageError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { core::fmt::Debug::fmt(&self.0, f) }
}
impl core::error::Error for MessageError {}

impl<'a> From<crate::string::String> for Box<dyn core::error::Error + 'a> {
    fn from(message: crate::string::String) -> Self { Box::new(MessageError(message)) }
}
impl<'a> From<&str> for Box<dyn core::error::Error + 'a> {
    fn from(message: &str) -> Self { Box::new(MessageError(crate::string::String::from(message))) }
}
impl<'a> From<crate::borrow::Cow<'_, str>> for Box<dyn core::error::Error + 'a> {
    fn from(message: crate::borrow::Cow<'_, str>) -> Self { Self::from(message.into_owned()) }
}
impl<'a> From<crate::string::String> for Box<dyn core::error::Error + Send + Sync + 'a> {
    fn from(message: crate::string::String) -> Self { Box::new(MessageError(message)) }
}
impl<'a> From<&str> for Box<dyn core::error::Error + Send + Sync + 'a> {
    fn from(message: &str) -> Self { Box::new(MessageError(crate::string::String::from(message))) }
}
impl<'a> From<crate::borrow::Cow<'_, str>> for Box<dyn core::error::Error + Send + Sync + 'a> {
    fn from(message: crate::borrow::Cow<'_, str>) -> Self { Self::from(message.into_owned()) }
}

impl<T: ?Sized + core::hash::Hash, A: Allocator> core::hash::Hash for Box<T, A> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        (**self).hash(state);
    }
}

impl<T: ?Sized, A: Allocator> core::convert::AsRef<T> for Box<T, A> {
    fn as_ref(&self) -> &T { self }
}
impl<T: ?Sized, A: Allocator> core::convert::AsMut<T> for Box<T, A> {
    fn as_mut(&mut self) -> &mut T { self }
}

// Moving the owner does not pin or move the separately allocated payload.
impl<T: ?Sized, A: Allocator> core::marker::Unpin for Box<T, A> {}

impl<T: ?Sized + core::panic::UnwindSafe, A: Allocator + core::panic::UnwindSafe> core::panic::UnwindSafe for Box<T, A> {}
impl<T: ?Sized + core::panic::RefUnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for Box<T, A> {}

impl<T> Box<T> {
    /// Moves `x` to the heap and pins it there.
    pub fn pin(x: T) -> core::pin::Pin<Box<T>> {
        Box::into_pin(Box::new(x))
    }
}
impl<T: ?Sized> Box<T> {
    /// Pins the boxed value, which the box keeps at one address.
    pub fn into_pin(boxed: Box<T>) -> core::pin::Pin<Box<T>> {
        // SAFETY: the value lives in its own allocation, which the pinned box
        // never moves or frees before dropping the value.
        unsafe { core::pin::Pin::new_unchecked(boxed) }
    }
}
impl<T: ?Sized> From<Box<T>> for core::pin::Pin<Box<T>> {
    fn from(boxed: Box<T>) -> core::pin::Pin<Box<T>> { Box::into_pin(boxed) }
}

impl<T: ?Sized> Default for core::pin::Pin<Box<T>> where Box<T>: Default {
    fn default() -> Self { Box::into_pin(Box::<T>::default()) }
}
impl<T: ?Sized, A: Allocator> fmt::Pointer for Box<T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ptr: *const T = &**self;
        fmt::Pointer::fmt(&ptr, f)
    }
}
impl<F: core::future::Future + core::marker::Unpin + ?Sized, A: Allocator> core::future::Future for Box<F, A> {
    type Output = F::Output;
    fn poll(mut self: core::pin::Pin<&mut Self>, context: &mut core::task::Context<'_>) -> core::task::Poll<F::Output> {
        F::poll(core::pin::Pin::new(&mut **self), context)
    }
}

impl<T, A: Allocator> From<Box<[T], A>> for crate::vec::Vec<T, A> {
    fn from(values: Box<[T], A>) -> Self { values.into_vec() }
}

macro_rules! any_downcast {
    ($object:ty) => {
        impl<A: Allocator> Box<$object, A> {
            /// Converts a matching owned dynamic value without changing its allocation.
            pub fn downcast<T: core::any::Any>(self) -> Result<Box<T, A>, Self> {
                if self.is::<T>() {
                    let (pointer, allocator) = Self::into_raw_with_allocator(self);
                    // SAFETY: Any's type identity proves the allocation contains T.
                    Ok(unsafe { Box::from_raw_in(pointer as *mut T, allocator) })
                } else { Err(self) }
            }
        }
    };
}
any_downcast!(dyn core::any::Any);
any_downcast!(dyn core::any::Any + core::marker::Send);
any_downcast!(dyn core::any::Any + core::marker::Send + core::marker::Sync);

macro_rules! error_downcast {
    ($object:ty $(, $bound:path)*) => {
        impl Box<$object> {
            /// Takes ownership of a matching error without reallocating it.
            pub fn downcast<T: core::error::Error + 'static $(+ $bound)*>(self) -> Result<Box<T>, Self> {
                if self.is::<T>() {
                    let pointer = Box::into_raw(self) as *mut T;
                    // SAFETY: Error's sealed type identity proves the payload is T.
                    Ok(unsafe { Box::from_raw(pointer) })
                } else { Err(self) }
            }
        }
    };
}
error_downcast!(dyn core::error::Error);
error_downcast!(dyn core::error::Error + Send, Send);
error_downcast!(dyn core::error::Error + Send + Sync, Send, Sync);
