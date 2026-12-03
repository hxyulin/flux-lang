//! Functions on values in general.

use crate::convert::{AsMut, AsRef};

mod drop_guard;
pub use drop_guard::DropGuard;

/// Disposes of a value: moves it into a call that does nothing with it.
pub fn drop<T>(_x: T) {}

/// Takes ownership of `t` without dropping it: its `Drop` impl never
/// runs, and what it owns is leaked.
pub const fn forget<T>(t: T) {
    let _ = ManuallyDrop::new(t);
}

/// Whether dropping a `T` runs code: a `Drop` impl of it or of a part.
pub const fn needs_drop<T: ?Sized>() -> bool {
    crate::intrinsics::needs_drop::<T>()
}

/// An opaque identifier of an enum variant, independent of its fields.
pub struct Discriminant<T> {
    bits: u128,
    signed: bool,
    marker: crate::marker::PhantomData<fn() -> T>,
}

impl<T> crate::marker::Copy for Discriminant<T> {}
impl<T> crate::clone::Clone for Discriminant<T> {
    fn clone(&self) -> Self { *self }
}
impl<T> crate::cmp::PartialEq for Discriminant<T> {
    fn eq(&self, other: &Self) -> bool { self.bits == other.bits }
}
impl<T> crate::cmp::Eq for Discriminant<T> {}
impl<T> crate::hash::Hash for Discriminant<T> {
    fn hash<H: crate::hash::Hasher>(&self, state: &mut H) { crate::hash::Hash::hash(&self.bits, state); }
}
impl<T> crate::fmt::Debug for Discriminant<T> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        if self.signed {
            crate::write!(f, "Discriminant({})", self.bits as i128)
        } else {
            crate::write!(f, "Discriminant({})", self.bits)
        }
    }
}

/// Returns the variant identity without inspecting or moving its fields.
pub const fn discriminant<T>(value: &T) -> Discriminant<T> {
    Discriminant {
        bits: crate::intrinsics::discriminant_value(value),
        signed: crate::intrinsics::discriminant_is_signed::<T>(),
        marker: crate::marker::PhantomData,
    }
}

/// The size of a `T` in bytes, as rustc lays it out: its fields
/// reordered to leave little padding, an enum's discriminant in the
/// smallest integer that holds them or in an invalid value of a field
/// (`Option<&T>` is one pointer).
pub const fn size_of<T>() -> usize {
    crate::intrinsics::size_of::<T>()
}

/// The alignment of a `T` in bytes.
pub const fn align_of<T>() -> usize {
    crate::intrinsics::align_of::<T>()
}

/// The size of the value `val` refers to: of a slice's elements, or of
/// a trait object's type.
pub const fn size_of_val<T: ?Sized>(val: &T) -> usize {
    // SAFETY: the reference supplies valid metadata.
    unsafe { size_of_val_raw(val) }
}

/// The alignment of the value `val` refers to.
pub const fn align_of_val<T: ?Sized>(val: &T) -> usize {
    // SAFETY: the reference supplies valid metadata.
    unsafe { align_of_val_raw(val) }
}

/// The dynamic size described by the pointer's metadata.
///
/// # Safety
/// For unsized values, the pointer must carry valid metadata and the size
/// of the complete value must fit in `isize`. The address is not read.
pub const unsafe fn size_of_val_raw<T: ?Sized>(val: *const T) -> usize {
    unsafe { crate::intrinsics::size_of_val(val) }
}

/// The dynamic alignment described by the pointer's metadata.
///
/// # Safety
/// For unsized values, the pointer must carry valid metadata and the size
/// of the complete value must fit in `isize`. The address is not read.
pub const unsafe fn align_of_val_raw<T: ?Sized>(val: *const T) -> usize {
    unsafe { crate::intrinsics::align_of_val(val) }
}

#[deprecated(since = "1.2.0", note = "use `align_of` instead")]
pub fn min_align_of<T>() -> usize {
    align_of::<T>()
}

#[deprecated(since = "1.2.0", note = "use `align_of_val` instead")]
pub fn min_align_of_val<T: ?Sized>(val: &T) -> usize {
    align_of_val(val)
}

/// Constructs a value of an inhabited zero-sized type.
///
/// # Safety
/// The caller must ensure `T` has size zero and can hold a value.
pub const unsafe fn conjure_zst<T>() -> T {
    assert!(size_of::<T>() == 0, "mem::conjure_zst invoked on a non-zero-sized type");
    // SAFETY: an inhabited zero-sized value has no bytes to initialize.
    unsafe { MaybeUninit::<T>::uninit().assume_init() }
}

/// A value that is not dropped: dropping a `ManuallyDrop<T>` does
/// nothing, whatever `T` is.
#[lang = "manually_drop"]
pub struct ManuallyDrop<T: ?Sized> {
    pub(crate) value: T,
}

impl<T: crate::clone::Clone> crate::clone::Clone for ManuallyDrop<T> {
    fn clone(&self) -> ManuallyDrop<T> {
        ManuallyDrop::new(self.value.clone())
    }
}

impl<T: crate::marker::Copy> crate::marker::Copy for ManuallyDrop<T> {}

impl<T: ?Sized> crate::ops::Deref for ManuallyDrop<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: ?Sized> crate::ops::DerefMut for ManuallyDrop<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}

impl<T> ManuallyDrop<T> {
    /// Wraps `value`, which will not be dropped.
    pub const fn new(value: T) -> ManuallyDrop<T> {
        ManuallyDrop { value }
    }

    /// The value, which will be dropped as usual again.
    pub const fn into_inner(slot: ManuallyDrop<T>) -> T {
        slot.value
    }

    /// Moves the value out, leaving the slot logically uninitialized.
    ///
    /// # Safety
    /// The slot must not be used again, except to be overwritten.
    pub unsafe fn take(slot: &mut ManuallyDrop<T>) -> T {
        // SAFETY: the caller guarantees the slot is not used afterwards.
        unsafe { crate::ptr::read(&slot.value) }
    }
}

impl<T: ?Sized> ManuallyDrop<T> {
    /// Drops the value in place.
    ///
    /// # Safety
    /// The value must not be used or dropped again afterwards.
    pub unsafe fn drop(slot: &mut ManuallyDrop<T>) {
        // SAFETY: the caller guarantees the value is not used again.
        unsafe { crate::ptr::drop_in_place(&mut slot.value) }
    }
}

impl<T: ?Sized + crate::fmt::Debug> crate::fmt::Debug for ManuallyDrop<T> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.debug_struct("ManuallyDrop").field("value", &&self.value).finish()
    }
}
impl<T: crate::default::Default> crate::default::Default for ManuallyDrop<T> {
    fn default() -> ManuallyDrop<T> { ManuallyDrop::new(T::default()) }
}
impl<T: ?Sized + crate::cmp::PartialEq> crate::cmp::PartialEq for ManuallyDrop<T> {
    fn eq(&self, other: &Self) -> bool { self.value == other.value }
}
impl<T: ?Sized + crate::cmp::Eq> crate::cmp::Eq for ManuallyDrop<T> {}
impl<T: ?Sized + crate::cmp::PartialOrd> crate::cmp::PartialOrd for ManuallyDrop<T> {
    fn partial_cmp(&self, other: &Self) -> crate::option::Option<crate::cmp::Ordering> { self.value.partial_cmp(&other.value) }
}
impl<T: ?Sized + crate::cmp::Ord> crate::cmp::Ord for ManuallyDrop<T> {
    fn cmp(&self, other: &Self) -> crate::cmp::Ordering { self.value.cmp(&other.value) }
}
impl<T: ?Sized + crate::hash::Hash> crate::hash::Hash for ManuallyDrop<T> {
    fn hash<H: crate::hash::Hasher>(&self, state: &mut H) { self.value.hash(state) }
}

/// A value whose bytes are all 0x01, as std fills them.
///
/// # Safety
/// Those bytes must form a valid `T`; use MaybeUninit instead.
#[deprecated(note = "use `mem::MaybeUninit` instead")]
pub unsafe fn uninitialized<T>() -> T {
    let mut value = MaybeUninit::<T>::uninit();
    // SAFETY: the caller guarantees that 0x01 bytes are a valid T.
    unsafe {
        crate::ptr::write_bytes(value.as_mut_ptr(), 0x01, 1);
        value.assume_init()
    }
}

/// A value whose bytes are all zero.
///
/// # Safety
/// All-zero bytes must represent a valid initialized `T`. In particular,
/// references, function pointers and nonzero integers do not permit zero.
pub const unsafe fn zeroed<T>() -> T {
    // SAFETY: the caller guarantees the zeroed representation is valid.
    unsafe { MaybeUninit::<T>::zeroed().assume_init() }
}

/// Memory for a `T` that may not hold one yet.
#[lang = "maybe_uninit"]
#[repr(C)]
pub union MaybeUninit<T> {
    value: ManuallyDrop<T>,
    uninit: (),
}

impl<T: crate::marker::Copy> crate::clone::Clone for MaybeUninit<T> {
    fn clone(&self) -> MaybeUninit<T> {
        *self
    }
}

impl<T: crate::marker::Copy> crate::marker::Copy for MaybeUninit<T> {}

impl<T> MaybeUninit<T> {
    /// Holding `val`.
    pub const fn new(val: T) -> MaybeUninit<T> {
        MaybeUninit {
            value: ManuallyDrop::new(val),
        }
    }

    /// Holding nothing yet.
    #[inline(always)]
    pub const fn uninit() -> MaybeUninit<T> {
        unsafe { crate::intrinsics::uninit() }
    }

    /// Zero-filled storage for a `T`. The bytes need not represent a valid `T`.
    pub const fn zeroed() -> MaybeUninit<T> {
        crate::intrinsics::zeroed_maybe_uninit()
    }

    /// Puts `val` in, without dropping what was there, and gives a
    /// reference to it.
    pub const fn write(&mut self, val: T) -> &mut T {
        let pointer = self.as_mut_ptr();
        // SAFETY: the union has room and alignment for T. The write initializes
        // the payload before we create a reference to it.
        unsafe {
            crate::intrinsics::write(pointer, val);
            &mut *pointer
        }
    }

    /// A pointer to the value.
    pub const fn as_ptr(&self) -> *const T {
        self as *const Self as *const T
    }

    /// A mutable pointer to the value.
    pub const fn as_mut_ptr(&mut self) -> *mut T {
        self as *mut Self as *mut T
    }

    /// The value, which must have been written.
    pub const unsafe fn assume_init(self) -> T {
        // SAFETY: the caller guarantees the payload is initialized.
        unsafe { crate::intrinsics::read(self.as_ptr()) }
    }

    /// A copy of the value, which must have been written; the caller
    /// makes sure only one is dropped.
    pub const unsafe fn assume_init_read(&self) -> T {
        // SAFETY: the caller guarantees the payload is initialized.
        unsafe { crate::intrinsics::read(self.as_ptr()) }
    }

    /// A reference to the value, which must have been written.
    pub const unsafe fn assume_init_ref(&self) -> &T {
        // SAFETY: the caller guarantees the payload is initialized.
        unsafe { &*self.as_ptr() }
    }

    /// A mutable reference to the value, which must have been written.
    pub const unsafe fn assume_init_mut(&mut self) -> &mut T {
        // SAFETY: the caller guarantees the payload is initialized.
        unsafe { &mut *self.as_mut_ptr() }
    }

    /// Drops the value, which must have been written.
    pub unsafe fn assume_init_drop(&mut self) {
        unsafe { crate::ptr::drop_in_place(self.as_mut_ptr()) }
    }
}

impl<T, const N: usize> From<[MaybeUninit<T>; N]> for MaybeUninit<[T; N]> {
    fn from(values: [MaybeUninit<T>; N]) -> Self {
        let pointer = &values as *const [MaybeUninit<T>; N];
        // SAFETY: The arrays have identical layout. Neither type requires
        // initialized elements, and dropping `values` cannot drop a T.
        unsafe { crate::ptr::read(pointer.cast::<Self>()) }
    }
}

impl<T, const N: usize> From<MaybeUninit<[T; N]>> for [MaybeUninit<T>; N] {
    fn from(values: MaybeUninit<[T; N]>) -> Self {
        // SAFETY: the arrays have identical layout. Both representations
        // allow uninitialized elements, and neither drops a T.
        unsafe { crate::ptr::read(values.as_ptr().cast::<Self>()) }
    }
}

impl<T, const N: usize> AsRef<[MaybeUninit<T>; N]> for MaybeUninit<[T; N]> {
    fn as_ref(&self) -> &[MaybeUninit<T>; N] {
        // SAFETY: each slot has T's layout and permits uninitialized bytes.
        unsafe { &*self.as_ptr().cast::<[MaybeUninit<T>; N]>() }
    }
}

impl<T, const N: usize> AsRef<[MaybeUninit<T>]> for MaybeUninit<[T; N]> {
    fn as_ref(&self) -> &[MaybeUninit<T>] {
        <Self as AsRef<[MaybeUninit<T>; N]>>::as_ref(self)
    }
}

impl<T, const N: usize> AsMut<[MaybeUninit<T>; N]> for MaybeUninit<[T; N]> {
    fn as_mut(&mut self) -> &mut [MaybeUninit<T>; N] {
        // SAFETY: each slot has T's layout and permits uninitialized bytes.
        unsafe { &mut *self.as_mut_ptr().cast::<[MaybeUninit<T>; N]>() }
    }
}

impl<T, const N: usize> AsMut<[MaybeUninit<T>]> for MaybeUninit<[T; N]> {
    fn as_mut(&mut self) -> &mut [MaybeUninit<T>] {
        <Self as AsMut<[MaybeUninit<T>; N]>>::as_mut(self)
    }
}

/// Shows the type's name, as std's does, since the value may be uninitialized.
impl<T> crate::fmt::Debug for MaybeUninit<T> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        f.pad(crate::any::type_name::<Self>())
    }
}

/// Swaps the values `x` and `y` refer to.
pub const fn swap<T>(x: &mut T, y: &mut T) {
    let x = &raw mut *x;
    let y = &raw mut *y;
    // SAFETY: these disjoint mutable references give access to two initialized
    // values, each moved exactly once into the other's storage.
    unsafe {
        let a = crate::intrinsics::read(x);
        let b = crate::intrinsics::read(y);
        crate::intrinsics::write(x, b);
        crate::intrinsics::write(y, a);
    }
}

/// Puts `src` where `dest` refers, and gives back what was there.
pub const fn replace<T>(dest: &mut T, src: T) -> T {
    let dest = dest as *mut T;
    // SAFETY: dest is initialized and uniquely borrowed. Writing src after
    // reading the old value leaves it initialized without dropping that value.
    unsafe {
        let previous = crate::ptr::read(dest);
        crate::ptr::write(dest, src);
        previous
    }
}

/// Takes the value `dest` refers to, leaving its type's default.
#[rustc_const_unstable]
pub fn take<T: crate::default::Default>(dest: &mut T) -> T {
    replace(dest, T::default())
}

/// Reinterprets the bits of a value of the same size. The caller must ensure
/// that the input bits form a valid value of U. Neither value is dropped here.
#[rustc_intrinsic]
pub const unsafe fn transmute<T, U>(value: T) -> U {
    loop {}
}

/// Copies the first size_of::<Dst>() bytes, without consuming the source.
///
/// # Safety
/// The source bytes must form a valid Dst. The caller must prevent duplicate
/// use or destruction when the copy transfers ownership. Panics if Dst is larger.
pub const unsafe fn transmute_copy<Src,Dst>(source:&Src)->Dst {
    assert!(size_of::<Src>()>=size_of::<Dst>(),"cannot transmute_copy if Dst is larger than Src");
    // SAFETY: the size check bounds the read. The caller guarantees that the
    // bytes represent a valid Dst, and read_unaligned needs no Dst alignment.
    unsafe { crate::ptr::read_unaligned(source as *const Src as *const Dst) }
}

/// The byte offset of a field path within a type.
#[macro_export]
#[rustc_builtin_macro]
macro_rules! offset_of { ($($tokens:tt)*) => {} }
pub use offset_of;
