//! Shareable mutable containers: values that may change behind a shared
//! reference. A `Cell` gives its value out by copy and takes new ones; a
//! `RefCell` lends it out, checking at run time that a mutable loan is
//! the only one, and panics otherwise, as rustc's does.
//!
//! Both write through a pointer made from a shared reference, which
//! rustc allows only through `UnsafeCell`; flux's code generation
//! assumes nothing of shared references that this breaks.

use crate::clone::Clone;
use crate::cmp::{Eq, Ord, Ordering, PartialEq, PartialOrd};
use crate::convert::From;
use crate::default::Default;
use crate::fmt::{self, Debug, Display, Formatter};
use crate::marker::Copy;
use crate::mem;
use crate::ops::{Deref, DerefMut, Drop, FnOnce};
use crate::option::Option::{self, None, Some};
use crate::panicking::panic;
use crate::result::Result::{self, Err, Ok};

/// A sized value that may be mutated through a shared reference.
/// The caller must uphold aliasing and data-race rules when using `get`.
/// This has `T`'s size and alignment, but hides its niches from enclosing enums.
#[lang = "unsafe_cell"]
pub struct UnsafeCell<T: ?Sized> {
    value: T,
}

impl<T> UnsafeCell<T> {
    /// A cell holding `value`.
    #[inline(always)]
    pub const fn new(value: T) -> UnsafeCell<T> {
        UnsafeCell { value }
    }

    /// Takes the value out of the cell.
    #[rustc_allow_const_fn_unstable(const_precise_live_drops)]
    pub const fn into_inner(self) -> T {
        self.value
    }

    /// Replaces the value, returning the old value without dropping it.
    /// # Safety
    /// The caller must have exclusive access to the wrapped value.
    pub const unsafe fn replace(&self, value: T) -> T {
        // SAFETY: the caller guarantees exclusive access for this operation.
        mem::replace(unsafe { self.as_mut_unchecked() }, value)
    }
}

impl<T: ?Sized> UnsafeCell<T> {
    /// A raw pointer to the value. Dereferencing it requires `unsafe`.
    #[inline(always)]
    pub const fn get(&self) -> *mut T {
        self as *const UnsafeCell<T> as *mut T
    }

    /// Exclusive access to the value.
    #[inline(always)]
    pub const fn get_mut(&mut self) -> &mut T {
        &mut self.value
    }

    /// Views an exclusively borrowed value through an `UnsafeCell`.
    pub const fn from_mut(value: &mut T) -> &mut Self {
        // SAFETY: UnsafeCell has the same layout and metadata as T.
        unsafe { &mut *(value as *mut T as *mut Self) }
    }

    /// Borrows the wrapped value for shared access.
    /// # Safety
    /// The caller must prevent mutation outside inner `UnsafeCell`s for the borrow.
    pub const unsafe fn as_ref_unchecked(&self) -> &T {
        // SAFETY: the caller guarantees shared reference validity.
        unsafe { self.get().as_ref_unchecked() }
    }

    /// Borrows the wrapped value for exclusive access.
    /// # Safety
    /// The caller must prevent all other accesses to the value for the borrow.
    pub const unsafe fn as_mut_unchecked(&self) -> &mut T {
        // SAFETY: the caller guarantees exclusive reference validity.
        unsafe { self.get().as_mut_unchecked() }
    }
}

impl<T: ?Sized> UnsafeCell<T> {
    /// A raw pointer to the value of the cell `this` points to.
    pub const fn raw_get(this: *const Self) -> *mut T {
        this as *const T as *mut T
    }
}
impl<T: Default> Default for UnsafeCell<T> {
    fn default() -> UnsafeCell<T> { UnsafeCell::new(T::default()) }
}
impl<T> From<T> for UnsafeCell<T> {
    fn from(t: T) -> UnsafeCell<T> { UnsafeCell::new(t) }
}
impl<T: ?Sized> Debug for UnsafeCell<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnsafeCell").finish_non_exhaustive()
    }
}

/// A mutable place behind `value`, which a shared reference reaches.
fn as_mut<T: ?Sized>(value: &T) -> &mut T {
    unsafe { &mut *(value as *const T as *mut T) }
}

/// A value that may be replaced through a shared reference. Its value
/// is rustc's `UnsafeCell`, which hides its invalid values from enums
/// around it (the `lang` name says so to layouts).
#[lang = "cell"]
pub struct Cell<T: ?Sized> {
    value: T,
}

impl<T> Cell<T> {
    /// A cell holding `value`.
    pub const fn new(value: T) -> Cell<T> {
        Cell { value }
    }

    /// Stores `val`, dropping the old value.
    pub fn set(&self, val: T) {
        mem::drop(self.replace(val));
    }

    /// Stores `val`, returning the old value.
    pub const fn replace(&self, val: T) -> T {
        // SAFETY: Cell provides exclusive access to its payload for this swap.
        unsafe { crate::ptr::replace(self.as_ptr(), val) }
    }

    /// Swaps the values of two cells.
    pub fn swap(&self, other: &Cell<T>) {
        if self as *const Cell<T> as usize == other as *const Cell<T> as usize {
            return;
        }
        mem::swap(as_mut(&self.value), as_mut(&other.value));
    }

    /// The value, taking the cell.
    #[rustc_allow_const_fn_unstable(const_precise_live_drops)]
    pub const fn into_inner(self) -> T {
        self.value
    }
}

impl<T: ?Sized> Cell<T> {
    /// The value, mutably: the cell is borrowed mutably, so no one else
    /// sees it.
    pub const fn get_mut(&mut self) -> &mut T {
        &mut self.value
    }

    /// A pointer to the value.
    pub const fn as_ptr(&self) -> *mut T {
        self as *const Self as *mut T
    }

    /// The exclusively borrowed value, viewed as a cell.
    pub const fn from_mut(t: &mut T) -> &Cell<T> {
        // SAFETY: a cell has its value's layout, and the exclusive borrow
        // prevents other access for the returned lifetime.
        unsafe { &*(t as *mut T as *const Cell<T>) }
    }
}

impl<T> Cell<[T]> {
    /// Views the slice as individually mutable cells.
    pub const fn as_slice_of_cells(&self) -> &[Cell<T>] {
        // SAFETY: Cell<T> has T's layout, and the cast preserves the slice length.
        unsafe { &*(self as *const Cell<[T]> as *const [Cell<T>]) }
    }
}

impl<T, const N: usize> Cell<[T; N]> {
    /// Views the array as individually mutable cells.
    pub const fn as_array_of_cells(&self) -> &[Cell<T>; N] {
        // SAFETY: Cell<T> has T's layout and preserves the array alignment.
        unsafe { &*(self as *const Self as *const [Cell<T>; N]) }
    }
}

impl<T> AsRef<[Cell<T>]> for Cell<[T]> {
    fn as_ref(&self) -> &[Cell<T>] { self.as_slice_of_cells() }
}

impl<T, const N: usize> AsRef<[Cell<T>; N]> for Cell<[T; N]> {
    fn as_ref(&self) -> &[Cell<T>; N] { self.as_array_of_cells() }
}

impl<T, const N: usize> AsRef<[Cell<T>]> for Cell<[T; N]> {
    fn as_ref(&self) -> &[Cell<T>] { self.as_array_of_cells() }
}

impl<T: Copy> Cell<T> {
    /// A copy of the value.
    pub const fn get(&self) -> T {
        self.value
    }

    /// Replaces the value with `f` of it.
    pub fn update<F: FnOnce(T) -> T>(&self, f: F) {
        let old = self.get();
        self.set(f(old));
    }
}

impl<T: Default> Cell<T> {
    /// The value, leaving the default in its place.
    pub fn take(&self) -> T {
        self.replace(T::default())
    }
}

impl<T: Copy> Clone for Cell<T> {
    fn clone(&self) -> Cell<T> {
        Cell::new(self.get())
    }
}

impl<T: Default> Default for Cell<T> {
    fn default() -> Cell<T> {
        Cell::new(T::default())
    }
}

impl<T: PartialEq + Copy> PartialEq for Cell<T> {
    fn eq(&self, other: &Cell<T>) -> bool {
        self.get() == other.get()
    }
}

impl<T: Eq + Copy> Eq for Cell<T> {}

impl<T: PartialOrd + Copy> PartialOrd for Cell<T> {
    fn partial_cmp(&self, other: &Cell<T>) -> Option<Ordering> {
        self.get().partial_cmp(&other.get())
    }
}

impl<T: Ord + Copy> Ord for Cell<T> {
    fn cmp(&self, other: &Cell<T>) -> Ordering {
        self.get().cmp(&other.get())
    }
}

impl<T> From<T> for Cell<T> {
    fn from(t: T) -> Cell<T> {
        Cell::new(t)
    }
}

/// What `RefCell::try_borrow` gives where the value is lent mutably.
pub struct BorrowError {
    _private: (),
}

impl Debug for BorrowError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("BorrowError")
    }
}

impl Display for BorrowError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.pad("RefCell already mutably borrowed")
    }
}

impl crate::error::Error for BorrowError {}

/// What `RefCell::try_borrow_mut` gives where the value is lent.
pub struct BorrowMutError {
    _private: (),
}

impl Debug for BorrowMutError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("BorrowMutError")
    }
}

impl Display for BorrowMutError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.pad("RefCell already borrowed")
    }
}

impl crate::error::Error for BorrowMutError {}

/// `Cell { value: 5 }`, as rustc's.
impl<T: Copy + Debug> Debug for Cell<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cell").field("value", &self.get()).finish()
    }
}

/// What a `RefCell` lent mutably shows for its value.
struct BorrowedPlaceholder;

impl Debug for BorrowedPlaceholder {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("<borrowed>")
    }
}

/// `RefCell { value: 7 }`, or `RefCell { value: <borrowed> }` while it
/// is lent mutably, as rustc's.
impl<T: Debug> Debug for RefCell<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("RefCell");
        match self.try_borrow() {
            Ok(borrow) => d.field("value", borrow.value),
            Err(_) => d.field("value", &BorrowedPlaceholder),
        };
        d.finish()
    }
}

/// A value lent out through shared references, checked at run time:
/// any number of `Ref`s, or one `RefMut`. Like `Cell`, it hides its
/// value's invalid values.
#[lang = "ref_cell"]
pub struct RefCell<T: ?Sized> {
    /// How many `Ref`s there are, or -1 for a `RefMut`.
    borrow: Cell<isize>,
    value: T,
}

impl<T> RefCell<T> {
    /// A cell holding `value`.
    pub const fn new(value: T) -> RefCell<T> {
        RefCell { borrow: Cell::new(0), value }
    }

    /// The value, taking the cell.
    #[rustc_allow_const_fn_unstable(const_precise_live_drops)]
    pub const fn into_inner(self) -> T {
        self.value
    }

    /// Stores `t`, returning the old value; panics if it is lent.
    #[track_caller]
    pub fn replace(&self, t: T) -> T {
        let mut r = self.borrow_mut();
        mem::replace(r.value_mut(), t)
    }

    /// Replaces the value with `f` of it, returning the old one; panics
    /// if it is lent.
    #[track_caller]
    pub fn replace_with<F: FnOnce(&mut T) -> T>(&self, f: F) -> T {
        let mut r = self.borrow_mut();
        let new = f(r.value_mut());
        mem::replace(r.value_mut(), new)
    }

    /// Swaps the values of two cells; panics if either is lent.
    #[track_caller]
    pub fn swap(&self, other: &RefCell<T>) {
        let mut a = self.borrow_mut();
        let mut b = other.borrow_mut();
        mem::swap(a.value_mut(), b.value_mut());
    }
}

impl<T: ?Sized> RefCell<T> {
    /// A shared loan of the value; panics if it is lent mutably.
    #[track_caller]
    pub fn borrow(&self) -> Ref<'_, T> {
        match self.try_borrow() {
            Ok(r) => r,
            Err(_) => panic("RefCell already mutably borrowed"),
        }
    }

    /// A shared loan of the value, unless it is lent mutably.
    pub fn try_borrow(&self) -> Result<Ref<'_, T>, BorrowError> {
        let b = self.borrow.get();
        if b < 0 {
            return Err(BorrowError { _private: () });
        }
        self.borrow.set(b + 1);
        Ok(Ref { value: &self.value, borrow: &self.borrow })
    }

    /// Borrows the value without incrementing the shared borrow count.
    /// # Safety
    /// The caller must prevent mutable borrowing while the returned reference lives.
    pub unsafe fn try_borrow_unguarded(&self) -> Result<&T, BorrowError> {
        if self.borrow.get() < 0 {
            Err(BorrowError { _private: () })
        } else {
            Ok(&self.value)
        }
    }

    /// A mutable loan of the value; panics if it is lent.
    #[track_caller]
    pub fn borrow_mut(&self) -> RefMut<'_, T> {
        match self.try_borrow_mut() {
            Ok(r) => r,
            Err(_) => panic("RefCell already borrowed"),
        }
    }

    /// A mutable loan of the value, unless it is lent.
    pub fn try_borrow_mut(&self) -> Result<RefMut<'_, T>, BorrowMutError> {
        if self.borrow.get() != 0 {
            return Err(BorrowMutError { _private: () });
        }
        self.borrow.set(-1);
        Ok(RefMut { value: as_mut(&self.value), borrow: &self.borrow })
    }

    /// The value, mutably: the cell is borrowed mutably, so no one else
    /// sees it.
    pub fn get_mut(&mut self) -> &mut T {
        &mut self.value
    }

    /// A pointer to the value.
    pub fn as_ptr(&self) -> *mut T {
        &self.value as *const T as *mut T
    }
}

impl<T: Default> RefCell<T> {
    /// The value, leaving the default in its place; panics if it is
    /// lent.
    #[track_caller]
    pub fn take(&self) -> T {
        self.replace(T::default())
    }
}

impl<T: Clone> Clone for RefCell<T> {
    /// Panics if the value is lent mutably.
    #[track_caller]
    fn clone(&self) -> RefCell<T> {
        let r = self.borrow();
        RefCell::new(r.value.clone())
    }
}

impl<T: Default> Default for RefCell<T> {
    fn default() -> RefCell<T> {
        RefCell::new(T::default())
    }
}

impl<T: ?Sized + PartialEq> PartialEq for RefCell<T> {
    /// Panics if either value is lent mutably.
    #[track_caller]
    fn eq(&self, other: &RefCell<T>) -> bool {
        let (a, b) = (self.borrow(), other.borrow());
        *a.value == *b.value
    }
}

impl<T: ?Sized + Eq> Eq for RefCell<T> {}

impl<T> From<T> for RefCell<T> {
    fn from(t: T) -> RefCell<T> {
        RefCell::new(t)
    }
}

impl<T:?Sized+PartialOrd> PartialOrd for RefCell<T>{
 #[track_caller]
 fn partial_cmp(&self,other:&Self)->Option<crate::cmp::Ordering>{let a=self.borrow();let b=other.borrow();(*a).partial_cmp(&*b)}
}
impl<T:?Sized+Ord> Ord for RefCell<T>{
 #[track_caller]
 fn cmp(&self,other:&Self)->crate::cmp::Ordering{let a=self.borrow();let b=other.borrow();(*a).cmp(&*b)}
}


impl<T:?Sized+crate::fmt::Display> crate::fmt::Display for Ref<'_,T>{
   fn fmt(&self,f:&mut crate::fmt::Formatter<'_>)->crate::fmt::Result{crate::fmt::Display::fmt(&**self,f)}
  }


impl<T:?Sized+crate::fmt::Display> crate::fmt::Display for RefMut<'_,T>{
   fn fmt(&self,f:&mut crate::fmt::Formatter<'_>)->crate::fmt::Result{crate::fmt::Display::fmt(&**self,f)}
  }

/// A shared loan of a `RefCell`'s value, given back when dropped.
pub struct Ref<'b, T: ?Sized> {
    value: &'b T,
    borrow: &'b Cell<isize>,
}

impl<'b, T: ?Sized> Ref<'b, T> {
    /// Another loan of the same value.
    pub fn clone(orig: &Ref<'b, T>) -> Ref<'b, T> {
        orig.borrow.set(orig.borrow.get() + 1);
        Ref { value: orig.value, borrow: orig.borrow }
    }

    /// Projects a shared loan without releasing the RefCell borrow.
    pub fn map<U: ?Sized, F>(orig: Self, f: F) -> Ref<'b, U>
    where F: FnOnce(&T) -> &U,
    {
        let value = f(orig.value);
        let borrow = orig.borrow;
        mem::forget(orig);
        Ref { value, borrow }
    }

    /// Projects a shared loan, or returns it if the projection is absent.
    pub fn filter_map<U: ?Sized, F>(orig: Self, f: F) -> Result<Ref<'b, U>, Self>
    where
        F: FnOnce(&T) -> Option<&U>,
    {
        let Some(value) = f(orig.value) else {
            return Err(orig);
        };
        let borrow = orig.borrow;
        mem::forget(orig);
        Ok(Ref { value, borrow })
    }

    /// Splits one shared loan into two projected loans.
    pub fn map_split<U: ?Sized, V: ?Sized, F>(orig: Self, f: F) -> (Ref<'b, U>, Ref<'b, V>)
    where F: FnOnce(&T) -> (&U, &V),
    {
        let (left, right) = f(orig.value);
        let borrow = orig.borrow;
        borrow.set(borrow.get().checked_add(1).expect("too many shared borrows"));
        mem::forget(orig);
        (Ref { value: left, borrow }, Ref { value: right, borrow })
    }
}

impl<'b, T: ?Sized> Deref for Ref<'b, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.value
    }
}

/// The value's.
impl<'b, T: ?Sized + Debug> Debug for Ref<'b, T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.value.fmt(f)
    }
}

impl<'b, T: ?Sized> Drop for Ref<'b, T> {
    fn drop(&mut self) {
        self.borrow.set(self.borrow.get() - 1);
    }
}

/// A mutable loan of a `RefCell`'s value, given back when dropped.
pub struct RefMut<'b, T: ?Sized> {
    value: &'b mut T,
    borrow: &'b Cell<isize>,
}

impl<'b, T: ?Sized> RefMut<'b, T> {
    fn value_mut(&mut self) -> &mut T {
        &mut *self.value
    }

    /// Projects an exclusive loan without releasing the RefCell borrow.
    pub fn map<U: ?Sized, F>(orig: Self, f: F) -> RefMut<'b, U>
    where F: FnOnce(&mut T) -> &mut U,
    {
        let borrow = orig.borrow;
        // SAFETY: the original guard never uses its reference again. Its
        // destructor still releases the borrow if the projection unwinds.
        let value = unsafe { crate::ptr::read(&orig.value) };
        let value = f(value);
        mem::forget(orig);
        RefMut { value, borrow }
    }

    /// Projects an exclusive loan, or returns it if the projection is absent.
    pub fn filter_map<U: ?Sized, F>(mut orig: Self, f: F) -> Result<RefMut<'b, U>, Self>
    where
        F: FnOnce(&mut T) -> Option<&mut U>,
    {
        let pointer = orig.value_mut() as *mut T;
        // SAFETY: orig retains the loan until a successful projection takes
        // its place. On failure or unwind no projected reference survives.
        let Some(value) = f(unsafe { &mut *pointer }) else {
            return Err(orig);
        };
        let borrow = orig.borrow;
        mem::forget(orig);
        Ok(RefMut { value, borrow })
    }

    /// Splits one exclusive loan into two disjoint projected loans.
    pub fn map_split<U: ?Sized, V: ?Sized, F>(orig: Self, f: F) -> (RefMut<'b, U>, RefMut<'b, V>)
    where F: FnOnce(&mut T) -> (&mut U, &mut V),
    {
        let borrow = orig.borrow;
        // SAFETY: transfer the exclusive reference out of the guard without
        // dropping it. The callback guarantees the returned loans are disjoint.
        let value = unsafe { crate::ptr::read(&orig.value) };
        let (left, right) = f(value);
        borrow.set(borrow.get().checked_sub(1).expect("too many mutable borrows"));
        mem::forget(orig);
        (RefMut { value: left, borrow }, RefMut { value: right, borrow })
    }
}

impl<'b, T: ?Sized> Deref for RefMut<'b, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &*self.value
    }
}

impl<'b, T: ?Sized> DerefMut for RefMut<'b, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.value_mut()
    }
}

/// The value's.
impl<'b, T: ?Sized + Debug> Debug for RefMut<'b, T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        (*self.value).fmt(f)
    }
}

impl<'b, T: ?Sized> Drop for RefMut<'b, T> {
    fn drop(&mut self) {
        self.borrow.set(self.borrow.get() + 1);
    }
}


/// A value initialized at most once through a shared reference.
/// Unlike a synchronized once cell, this cell cannot be shared between threads.
pub struct OnceCell<T> {
    value: UnsafeCell<Option<T>>,
}

impl<T> OnceCell<T> {
    /// Creates an empty cell.
    pub const fn new() -> OnceCell<T> {
        OnceCell { value: UnsafeCell::new(None) }
    }

    /// Returns the initialized value, if any.
    pub fn get(&self) -> Option<&T> {
        // SAFETY: initialized values are never replaced through a shared
        // reference. UnsafeCell prevents Sync, so no concurrent writer exists.
        unsafe { (*self.value.get()).as_ref() }
    }

    /// Returns mutable access through an exclusive cell borrow.
    pub fn get_mut(&mut self) -> Option<&mut T> {
        self.value.get_mut().as_mut()
    }

    /// Initializes the cell, returning the supplied value if already filled.
    pub fn set(&self, value: T) -> Result<(), T> {
        if self.get().is_some() { return Err(value); }
        // SAFETY: the cell is empty, so no payload reference exists. There is
        // no user code between the check and write and the cell is not Sync.
        unsafe { *self.value.get() = Some(value); }
        Ok(())
    }

    /// Returns the value, initializing it on demand.
    /// Panics if the initializer recursively initializes the same cell.
    pub fn get_or_init<F: FnOnce() -> T>(&self, f: F) -> &T {
        if let Some(value) = self.get() { return value; }
        let value = f();
        if self.set(value).is_err() { panic("reentrant init"); }
        self.get().unwrap()
    }

    /// Removes the value through an exclusive borrow, leaving an empty cell.
    pub fn take(&mut self) -> Option<T> { self.value.get_mut().take() }

    /// Consumes the cell, returning its value.
    #[rustc_allow_const_fn_unstable(const_precise_live_drops)]
    pub const fn into_inner(self) -> Option<T> { self.value.into_inner() }
}

impl<T> Default for OnceCell<T> {
    fn default() -> OnceCell<T> { OnceCell::new() }
}

impl<T: PartialEq> PartialEq for OnceCell<T> {
    fn eq(&self, other: &Self) -> bool { self.get() == other.get() }
}

impl<T: Eq> Eq for OnceCell<T> {}
impl<T> From<T> for OnceCell<T> {
    fn from(value: T) -> OnceCell<T> {
        OnceCell { value: UnsafeCell::new(Some(value)) }
    }
}
impl<T: Clone> Clone for OnceCell<T> {
    fn clone(&self) -> OnceCell<T> {
        match self.get() { Some(value) => OnceCell::from(value.clone()), None => OnceCell::new() }
    }
}
impl<T: Debug> Debug for OnceCell<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut tuple = f.debug_tuple("OnceCell");
        match self.get() {
            Some(value) => { tuple.field(value); }
            None => { tuple.field(&format_args!("<uninit>")); }
        }
        tuple.finish()
    }
}

enum LazyState<T, F> {
    Uninit(F),
    Init(T),
    Poisoned,
}

/// A value initialized on its first access. A panicking initializer poisons the cell.
pub struct LazyCell<T, F = fn() -> T> {
    state: UnsafeCell<LazyState<T, F>>,
}

impl<T, F: FnOnce() -> T> LazyCell<T, F> {
    /// Creates a cell that runs its initializer on demand.
    pub const fn new(init: F) -> Self {
        Self { state: UnsafeCell::new(LazyState::Uninit(init)) }
    }

    /// Returns the value, running the initializer at most once.
    pub fn force(this: &Self) -> &T {
        if let Some(value) = Self::get(this) {
            return value;
        }
        Self::initialize(this);
        Self::get(this).unwrap()
    }

    /// Initializes the cell if needed and returns exclusive access to its value.
    pub fn force_mut(this: &mut Self) -> &mut T {
        if Self::get(this).is_none() {
            Self::initialize(this);
        }
        Self::get_mut(this).unwrap()
    }

    fn initialize(this: &Self) {
        let state = this.state.get();
        // SAFETY: force and force_mut call this before a value exists.
        // There are no payload references or concurrent users.
        let init = match unsafe { mem::replace(&mut *state, LazyState::Poisoned) } {
            LazyState::Uninit(init) => init,
            LazyState::Poisoned => panic("LazyCell instance has previously been poisoned"),
            LazyState::Init(_) => unreachable!(),
        };
        let value = init();
        // SAFETY: the initializer ran without a borrow of the state. Reentrant
        // access sees Poisoned and cannot publish or borrow a value.
        unsafe { state.write(LazyState::Init(value)) };
    }
}

impl<T, F> LazyCell<T, F> {
    /// Returns the initialized value, if any, without running the initializer.
    pub fn get(this: &Self) -> Option<&T> {
        // SAFETY: after initialization, a shared borrow can only read the state.
        match unsafe { &*this.state.get() } {
            LazyState::Init(value) => Some(value),
            LazyState::Uninit(_) | LazyState::Poisoned => None,
        }
    }

    /// Returns exclusive access to an initialized value, if any.
    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        match this.state.get_mut() {
            LazyState::Init(value) => Some(value),
            LazyState::Uninit(_) | LazyState::Poisoned => None,
        }
    }
}

impl<T, F: FnOnce() -> T> Deref for LazyCell<T, F> {
    type Target = T;

    fn deref(&self) -> &T {
        Self::force(self)
    }
}

impl<T, F: FnOnce() -> T> DerefMut for LazyCell<T, F> {
    fn deref_mut(&mut self) -> &mut T {
        Self::force_mut(self)
    }
}

impl<T: Default> Default for LazyCell<T> {
    fn default() -> Self {
        Self::new(T::default)
    }
}

impl<T, F> From<T> for LazyCell<T, F> {
    fn from(value: T) -> Self {
        Self { state: UnsafeCell::new(LazyState::Init(value)) }
    }
}

impl<T: Debug, F> Debug for LazyCell<T, F> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let mut tuple = formatter.debug_tuple("LazyCell");
        match Self::get(self) {
            Some(value) => { tuple.field(value); }
            None => { tuple.field(&format_args!("<uninit>")); }
        }
        tuple.finish()
    }
}
