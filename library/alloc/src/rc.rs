//! Non-atomic shared ownership with separately typed payload metadata.
use crate::alloc::{Layout, alloc, alloc_zeroed, dealloc, handle_alloc_error};
use crate::vec::Vec;
use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ops::Deref;
use core::ptr::{self, NonNull};

struct Header {
    strong: Cell<usize>,
    // Includes an implicit weak owner while the payload is alive or dropping.
    weak: Cell<usize>,
    layout: Layout,
}

/// Shared ownership confined to one thread. NonNull keeps Rc !Send and !Sync.
// `rc_ownership` compiles this file with rustc as a test, where `test` is set
// and `lang` items are unstable.
#[cfg_attr(not(test), lang = "rc")]
pub struct Rc<T: ?Sized> {
    data: NonNull<T>,
    owner: PhantomData<T>,
}

/// A single-threaded allocation owner that does not keep the payload alive.
pub struct Weak<T: ?Sized> {
    ptr: Option<NonNull<Header>>,
    data: NonNull<T>,
    owner: PhantomData<T>,
}

// The allocation and payload offset are both aligned to Header, so the
// all-ones address cannot be a payload address, even for zero-sized T.
const EMPTY_WEAK_ADDR: usize = usize::MAX;

impl Rc<dyn core::any::Any> {
    /// Retains the allocation and its counts when the payload has type `T`.
    pub fn downcast<T: core::any::Any>(self) -> Result<Rc<T>, Self> {
        if (*self).is::<T>() {
            let data = self.data.as_ptr() as *mut T;
            core::mem::forget(self);
            Ok(Rc {
                // SAFETY: the type check proves T and casting preserves the
                // nonnull data address. Forgetting self transfers its owner.
                data: unsafe { NonNull::new_unchecked(data) },
                owner: PhantomData,
            })
        } else {
            Err(self)
        }
    }
}

fn increment(counter: &Cell<usize>) {
    let value = counter.get();
    if value >= isize::MAX as usize {
        handle_alloc_error(Layout::new::<Header>());
    }
    counter.set(value + 1);
}

impl<T> Rc<T> {
    /// Allocates storage and gives `init` a weak handle before publishing T.
    /// Upgrading that handle during the initializer returns `None`.
    pub fn new_cyclic<F>(init: F) -> Self
    where
        F: FnOnce(&Weak<T>) -> T,
    {
        let raw = allocate_with(Layout::new::<T>(), 0, false);
        // SAFETY: allocation returned an aligned, nonnull payload address and
        // initialized a header with one weak count.
        let (data, header) = unsafe {
            let data = NonNull::new_unchecked(raw as *mut T);
            (data, header_of(data.as_ptr()))
        };
        let weak = Weak {
            ptr: Some(header),
            data,
            owner: PhantomData,
        };
        let value = init(&weak);
        // SAFETY: no upgrade can succeed until we publish the strong count.
        // On unwind from init the weak handle alone governs allocation cleanup.
        unsafe {
            ptr::write(data.as_ptr(), value);
            (*header.as_ptr()).strong.set(1);
        }
        core::mem::forget(weak);
        Self {
            data,
            owner: PhantomData,
        }
    }

    /// Allocates space for one value without initializing it.
    pub fn new_uninit() -> Rc<MaybeUninit<T>> {
        Self::allocate_uninit(false)
    }

    /// Allocates space for one value and fills it with zero bytes.
    pub fn new_zeroed() -> Rc<MaybeUninit<T>> {
        Self::allocate_uninit(true)
    }

    fn allocate_uninit(zeroed: bool) -> Rc<MaybeUninit<T>> {
        let raw = allocate_with(Layout::new::<T>(), 1, zeroed);
        // SAFETY: MaybeUninit has the payload layout and permits uninitialized bytes.
        let data = unsafe { NonNull::new_unchecked(raw as *mut MaybeUninit<T>) };
        Rc {
            data,
            owner: PhantomData,
        }
    }

    /// Maps the shared value and reuses the allocation when uniquely owned
    /// and the output layout matches.
    pub fn map<U>(mut this: Self, f: impl FnOnce(&T) -> U) -> Rc<U> {
        if Layout::new::<T>() == Layout::new::<U>() && Self::get_mut(&mut this).is_some() {
            let data = Self::into_raw(this);
            // SAFETY: the only strong owner transferred its count. No weak
            // handles can access the payload. An uninitialized output guard
            // keeps the allocation owned even if f unwinds.
            unsafe {
                let value = ptr::read(data);
                let mut output = Rc::from_raw(data.cast::<MaybeUninit<U>>());
                output.data.as_mut().write(f(&value));
                output.assume_init()
            }
        } else {
            let value = f(&*this);
            drop(this);
            Rc::new(value)
        }
    }

    pub fn new(value: T) -> Rc<T> {
        let raw = allocate(Layout::new::<T>());
        // SAFETY: fresh aligned storage is initialized before publication.
        unsafe {
            let data = raw as *mut T;
            ptr::write(data, value);
            Rc {
                data: NonNull::new_unchecked(data),
                owner: PhantomData,
            }
        }
    }

    /// Allocates the value and pins it in place.
    pub fn pin(value: T) -> core::pin::Pin<Rc<T>> {
        // SAFETY: a fresh Rc keeps its value in one allocation and there
        // are no other owners that could move the value out.
        unsafe { core::pin::Pin::new_unchecked(Rc::new(value)) }
    }

    pub fn try_unwrap(this: Rc<T>) -> Result<T, Rc<T>> {
        if Rc::strong_count(&this) != 1 {
            return Err(this);
        }
        let header = this.header();
        let data = this.data;
        core::mem::forget(this);
        // SAFETY: the only owner was consumed without running Drop. Reading
        // transfers T before releasing the implicit weak, so T is not destroyed here.
        unsafe {
            (*header.as_ptr()).strong.set(0);
            let value = ptr::read(data.as_ptr());
            drop(Release { ptr: header });
            Ok(value)
        }
    }

    /// Consumes this owner, returning the payload if it was the last strong owner.
    pub fn into_inner(this: Self) -> Option<T> {
        Self::try_unwrap(this).ok()
    }
}

impl<T: ?Sized> Rc<T> {
    fn header(&self) -> NonNull<Header> {
        // SAFETY: this strong owner pins the payload and its allocation.
        unsafe { header_of(self.data.as_ptr()) }
    }

    pub fn strong_count(this: &Rc<T>) -> usize {
        // SAFETY: this handle keeps the header alive throughout the borrow.
        unsafe { (*this.header().as_ptr()).strong.get() }
    }

    pub fn weak_count(this: &Rc<T>) -> usize {
        // SAFETY: the borrowed strong owner retains the implicit weak count.
        unsafe { (*this.header().as_ptr()).weak.get() - 1 }
    }

    pub fn downgrade(this: &Rc<T>) -> Weak<T> {
        // SAFETY: this strong handle pins the header and its implicit weak.
        increment(unsafe { &(*this.header().as_ptr()).weak });
        Weak {
            ptr: Some(this.header()),
            data: this.data,
            owner: PhantomData,
        }
    }

    pub fn ptr_eq(this: &Rc<T>, other: &Rc<T>) -> bool {
        this.header().as_ptr() == other.header().as_ptr()
    }

    pub fn get_mut(this: &mut Rc<T>) -> Option<&mut T> {
        if Rc::strong_count(this) != 1 || Rc::weak_count(this) != 0 {
            return None;
        }
        // SAFETY: the only strong owner is exclusively borrowed. There are no
        // weak owners, so no other handle can acquire or access the payload.
        Some(unsafe { this.data.as_mut() })
    }
}

// The payloads `make_mut` copies, as `Arc`'s `ClonePayload`.
trait ClonePayload {
    fn clone_rc(&self) -> Rc<Self>;
    /// Moves the payload at `raw` to an allocation of its own.
    unsafe fn move_rc(raw: *const Self) -> Rc<Self>;
}
impl<T: Clone> ClonePayload for T {
    fn clone_rc(&self) -> Rc<T> {
        Rc::new(self.clone())
    }
    unsafe fn move_rc(raw: *const T) -> Rc<T> {
        let data = allocate(Layout::new::<T>()) as *mut T;
        // SAFETY: the fresh aligned storage receives the caller's payload.
        unsafe {
            ptr::copy_nonoverlapping(raw, data, 1);
            Rc {
                data: NonNull::new_unchecked(data),
                owner: PhantomData,
            }
        }
    }
}
impl<T: Clone> ClonePayload for [T] {
    fn clone_rc(&self) -> Rc<[T]> {
        Rc::from(self)
    }
    unsafe fn move_rc(raw: *const [T]) -> Rc<[T]> {
        let len = raw.len();
        // SAFETY: the existing payload shows that its layout is valid. The
        // fresh aligned storage receives its elements.
        unsafe {
            let data = allocate(Layout::for_value(&*raw)) as *mut T;
            ptr::copy_nonoverlapping(raw as *const T, data, len);
            let slice = ptr::slice_from_raw_parts_mut(data, len);
            Rc {
                data: NonNull::new_unchecked(slice),
                owner: PhantomData,
            }
        }
    }
}

#[allow(private_bounds)]
impl<T: ?Sized + ClonePayload> Rc<T> {
    pub fn make_mut(this: &mut Rc<T>) -> &mut T {
        if Rc::strong_count(this) != 1 {
            // Complete cloning/allocation before releasing this owner; a Clone
            // panic leaves the original handle and reference count intact.
            let replacement = (**this).clone_rc();
            *this = replacement;
        } else if Rc::weak_count(this) != 0 {
            // SAFETY: allocation succeeds before this handle changes. The sole
            // payload moves out; weak owners of the old header subsequently
            // observe strong == 0.
            unsafe {
                let replacement = <T as ClonePayload>::move_rc(this.data.as_ptr() as *const T);
                let old = this.header();
                (*old.as_ptr()).strong.set(0);
                ptr::write(this, replacement);
                drop(Release { ptr: old });
            }
        }
        Rc::get_mut(this).unwrap()
    }
}

impl<T: Clone> Rc<T> {
    pub fn unwrap_or_clone(this: Rc<T>) -> T {
        match Rc::try_unwrap(this) {
            Ok(value) => value,
            Err(shared) => (*shared).clone(),
        }
    }
}

impl<T: ?Sized> Clone for Rc<T> {
    fn clone(&self) -> Rc<T> {
        // SAFETY: self pins the header; this non-atomic owner cannot cross threads.
        increment(unsafe { &(*self.header().as_ptr()).strong });
        Rc {
            data: self.data,
            owner: PhantomData,
        }
    }
}

impl<T: ?Sized> Deref for Rc<T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: this owner keeps the initialized payload and its metadata live.
        unsafe { self.data.as_ref() }
    }
}
impl<T: ?Sized> AsRef<T> for Rc<T> {
    fn as_ref(&self) -> &T {
        self
    }
}

struct Release {
    ptr: NonNull<Header>,
}
impl Drop for Release {
    fn drop(&mut self) {
        // SAFETY: this guard owns one weak count, including the implicit
        // count held across payload destruction. Only the last weak owner
        // releases storage, even if the payload destructor unwinds.
        unsafe {
            let header = self.ptr.as_ref();
            let weak = header.weak.get();
            header.weak.set(weak - 1);
            if weak == 1 {
                let layout = header.layout;
                dealloc(self.ptr.as_ptr() as *mut u8, layout);
            }
        }
    }
}
impl<T: ?Sized> Rc<T> {
    fn release_strong(&mut self) {
        // SAFETY: self owns one count. Only its final owner destroys T; the
        // allocation stays live until the release guard is dropped afterward.
        unsafe {
            let count = &(*self.header().as_ptr()).strong;
            let strong = count.get();
            count.set(strong - 1);
            if strong == 1 {
                let _release = Release { ptr: self.header() };
                ptr::drop_in_place(self.data.as_ptr());
            }
        }
    }
}

// SAFETY: releasing the count only uses the header and runs T's destructor.
// The ownership marker preserves the lifetime obligations of that destructor.
#[cfg(not(test))]
unsafe impl<#[may_dangle] T: ?Sized> Drop for Rc<T> {
    fn drop(&mut self) {
        self.release_strong();
    }
}

#[cfg(test)]
impl<T: ?Sized> Drop for Rc<T> {
    fn drop(&mut self) {
        self.release_strong();
    }
}

fn allocate(payload: Layout) -> *mut u8 {
    allocate_with(payload, 1, false)
}

fn allocate_with(payload: Layout, strong: usize, zeroed: bool) -> *mut u8 {
    let header = Layout::new::<Header>();
    let align = header.align().max(payload.align());
    let padded = match header.size().checked_add(payload.align() - 1) {
        Some(size) => size,
        None => handle_alloc_error(payload),
    };
    let offset = padded & !(payload.align() - 1);
    let size = match offset.checked_add(payload.size()) {
        Some(size) => size,
        None => handle_alloc_error(payload),
    };
    let layout = match Layout::from_size_align(size, align) {
        Ok(layout) => layout,
        Err(_) => handle_alloc_error(payload),
    };
    // SAFETY: a nonempty header ensures nonzero allocation size. The checked
    // offset aligns the payload and the layout covers both header and payload.
    unsafe {
        let base = if zeroed {
            alloc_zeroed(layout)
        } else {
            alloc(layout)
        };
        if base.is_null() {
            handle_alloc_error(layout);
        }
        let ptr = base as *mut Header;
        ptr::write(
            ptr,
            Header {
                strong: Cell::new(strong),
                weak: Cell::new(1),
                layout,
            },
        );
        base.add(offset)
    }
}

impl<T> Rc<MaybeUninit<T>> {
    /// Reinterprets this allocation as one initialized value.
    ///
    /// # Safety
    /// The value must be initialized and valid for T.
    pub unsafe fn assume_init(self) -> Rc<T> {
        let data = self.data.cast::<T>();
        core::mem::forget(self);
        Rc {
            data,
            owner: PhantomData,
        }
    }
}

impl<T> Rc<[T]> {
    /// Allocates a slice of uninitialized elements.
    pub fn new_uninit_slice(len: usize) -> Rc<[MaybeUninit<T>]> {
        Self::allocate_uninit_slice(len, false)
    }

    /// Allocates a slice and fills its element storage with zero bytes.
    pub fn new_zeroed_slice(len: usize) -> Rc<[MaybeUninit<T>]> {
        Self::allocate_uninit_slice(len, true)
    }

    fn allocate_uninit_slice(len: usize, zeroed: bool) -> Rc<[MaybeUninit<T>]> {
        let layout = match Layout::array::<T>(len) {
            Ok(layout) => layout,
            Err(_) => handle_alloc_error(Layout::new::<Header>()),
        };
        let raw = allocate_with(layout, 1, zeroed);
        // SAFETY: we allocated aligned storage for len MaybeUninit elements.
        let data = unsafe { NonNull::new_unchecked(raw as *mut MaybeUninit<T>) };
        let data = NonNull::slice_from_raw_parts(data, len);
        Rc {
            data,
            owner: PhantomData,
        }
    }
}

impl<T> Rc<[MaybeUninit<T>]> {
    /// Reinterprets this allocation as a slice of initialized values.
    ///
    /// # Safety
    /// Each element must be initialized and valid for T.
    pub unsafe fn assume_init(self) -> Rc<[T]> {
        let data = NonNull::slice_from_raw_parts(self.data.cast::<T>(), self.data.len());
        core::mem::forget(self);
        Rc {
            data,
            owner: PhantomData,
        }
    }
}

impl<T> From<Vec<T>> for Rc<[T]> {
    fn from(mut values: Vec<T>) -> Rc<[T]> {
        let len = values.len();
        let layout = match Layout::array::<T>(len) {
            Ok(layout) => layout,
            Err(_) => handle_alloc_error(Layout::new::<Header>()),
        };
        let raw = allocate(layout);
        // SAFETY: the destination is separate aligned storage for len values.
        // Clearing the source length transfers ownership, including ZSTs.
        unsafe {
            let data = raw as *mut T;
            ptr::copy_nonoverlapping(values.as_ptr(), data, len);
            values.set_len(0);
            let slice = core::slice::from_raw_parts_mut(data, len);
            Rc {
                data: NonNull::new_unchecked(slice as *mut [T]),
                owner: PhantomData,
            }
        }
    }
}
impl<T> Default for Rc<[T]> {
    fn default() -> Self {
        Vec::new().into()
    }
}
impl<T: Clone> From<&[T]> for Rc<[T]> {
    fn from(values: &[T]) -> Self {
        values.to_vec().into()
    }
}

impl<T, const N: usize> TryFrom<Rc<[T]>> for Rc<[T; N]> {
    type Error = Rc<[T]>;

    fn try_from(value: Rc<[T]>) -> Result<Self, Self::Error> {
        if value.len() != N {
            return Err(value);
        }
        // The array has the same payload layout. Transfer the strong handle
        // without changing its allocation or reference count.
        let value = core::mem::ManuallyDrop::new(value);
        Ok(Self {
            data: value.data.cast(),
            owner: PhantomData,
        })
    }
}

// Moving the owner does not pin or move the separately allocated payload.
impl<T: ?Sized> core::marker::Unpin for Rc<T> {}

impl<T: ?Sized + core::panic::RefUnwindSafe> core::panic::UnwindSafe for Rc<T> {}
impl<T: ?Sized + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for Rc<T> {}

// The payload starts at the header size rounded up to its alignment, as
// allocate places it; the value's own metadata gives that alignment.
unsafe fn header_of<T: ?Sized>(data: *const T) -> NonNull<Header> {
    // SAFETY: the caller passes a payload pointer that allocate produced.
    unsafe {
        let align = Layout::for_value_raw(data).align();
        let offset = (core::mem::size_of::<Header>() + align - 1) & !(align - 1);
        NonNull::new_unchecked((data as *const u8).sub(offset) as *mut Header)
    }
}

impl<T: ?Sized> Rc<T> {
    /// Returns the payload pointer without changing the strong count.
    pub fn as_ptr(this: &Self) -> *const T {
        this.data.as_ptr()
    }
    /// Consumes the handle, keeping its strong count, and returns the payload pointer.
    pub fn into_raw(this: Self) -> *const T {
        let data = this.data.as_ptr() as *const T;
        core::mem::forget(this);
        data
    }
    /// Rebuilds a handle from `into_raw`'s pointer, taking over its strong count.
    ///
    /// # Safety
    /// `ptr` must come from `Rc::into_raw` for the same payload type, and its
    /// strong count must not have been reclaimed already.
    pub unsafe fn from_raw(ptr: *const T) -> Self {
        // SAFETY: forwarded from the caller's contract.
        unsafe {
            Rc {
                data: NonNull::new_unchecked(ptr as *mut T),
                owner: PhantomData,
            }
        }
    }
    /// # Safety
    /// `ptr` must come from `Rc::into_raw` and its allocation must be alive.
    pub unsafe fn increment_strong_count(ptr: *const T) {
        // SAFETY: forwarded from the caller's contract; forgetting the
        // clone's source keeps the borrowed count unchanged.
        unsafe {
            let this = core::mem::ManuallyDrop::new(Rc::from_raw(ptr));
            core::mem::forget(Rc::clone(&this));
        }
    }
    /// # Safety
    /// `ptr` must come from `Rc::into_raw`, and the call releases one strong count.
    pub unsafe fn decrement_strong_count(ptr: *const T) {
        // SAFETY: forwarded from the caller's contract.
        drop(unsafe { Rc::from_raw(ptr) });
    }
}

fn bytes_rc(bytes: &[u8]) -> Rc<[u8]> {
    Rc::from(bytes)
}
impl From<&str> for Rc<str> {
    fn from(value: &str) -> Rc<str> {
        let bytes = bytes_rc(value.as_bytes());
        // SAFETY: the bytes are valid UTF-8, and str has [u8]'s layout and metadata.
        unsafe { Rc::from_raw(Rc::into_raw(bytes) as *const str) }
    }
}
impl From<&mut str> for Rc<str> {
    fn from(value: &mut str) -> Rc<str> {
        Rc::from(&*value)
    }
}
impl From<crate::string::String> for Rc<str> {
    fn from(value: crate::string::String) -> Rc<str> {
        Rc::from(value.as_str())
    }
}
impl From<&crate::string::String> for Rc<str> {
    fn from(value: &crate::string::String) -> Rc<str> {
        Rc::from(value.as_str())
    }
}
impl<T: ?Sized> From<crate::boxed::Box<T>> for Rc<T> {
    fn from(value: crate::boxed::Box<T>) -> Rc<T> {
        let layout = Layout::for_value(&*value);
        let raw = allocate(layout);
        let source = crate::boxed::Box::into_raw(value);
        // SAFETY: allocate reserves aligned storage for the entire payload.
        // Moving bytes transfers ownership without cloning or dropping T. The
        // compiler's raw pointer representation stores its data pointer first;
        // replace that word while retaining slice length or vtable metadata.
        unsafe {
            ptr::copy_nonoverlapping(source as *const u8, raw, layout.size());
            let mut data = source;
            ptr::write(&raw mut data as *mut *mut u8, raw);
            if layout.size() != 0 {
                dealloc(source as *mut u8, layout);
            }
            Rc {
                data: NonNull::new_unchecked(data),
                owner: PhantomData,
            }
        }
    }
}
impl<'a, B: crate::borrow::ToOwned + ?Sized> From<crate::borrow::Cow<'a, B>> for Rc<B>
where
    Rc<B>: From<&'a B> + From<B::Owned>,
{
    fn from(value: crate::borrow::Cow<'a, B>) -> Rc<B> {
        match value {
            crate::borrow::Cow::Borrowed(value) => Rc::from(value),
            crate::borrow::Cow::Owned(value) => Rc::from(value),
        }
    }
}
impl From<Rc<str>> for Rc<[u8]> {
    fn from(value: Rc<str>) -> Rc<[u8]> {
        // SAFETY: str has [u8]'s layout and metadata, and any bytes are valid.
        unsafe { Rc::from_raw(Rc::into_raw(value) as *const [u8]) }
    }
}
impl<T> From<T> for Rc<T> {
    fn from(value: T) -> Rc<T> {
        Rc::new(value)
    }
}
impl<T: Clone> From<&mut [T]> for Rc<[T]> {
    fn from(values: &mut [T]) -> Self {
        Rc::from(values.to_vec())
    }
}
impl<T, const N: usize> From<[T; N]> for Rc<[T]> {
    fn from(values: [T; N]) -> Self {
        Rc::from(Vec::from(values))
    }
}
impl<T> FromIterator<T> for Rc<[T]> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Rc<[T]> {
        let values: Vec<T> = iter.into_iter().collect();
        values.into()
    }
}
impl<T: Default> Default for Rc<T> {
    fn default() -> Self {
        Rc::new(T::default())
    }
}

impl<T: ?Sized> Default for core::pin::Pin<Rc<T>>
where
    Rc<T>: Default,
{
    fn default() -> Self {
        // SAFETY: This pins the allocation created by Rc::default.
        unsafe { core::pin::Pin::new_unchecked(Rc::<T>::default()) }
    }
}
impl Default for Rc<str> {
    fn default() -> Self {
        Rc::from("")
    }
}
impl<T: ?Sized + core::fmt::Debug> core::fmt::Debug for Rc<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(&**self, f)
    }
}
impl<T: ?Sized + core::fmt::Display> core::fmt::Display for Rc<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&**self, f)
    }
}
impl<T: ?Sized> core::fmt::Pointer for Rc<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Pointer::fmt(&(self.data.as_ptr() as *const T), f)
    }
}
impl<T: ?Sized + PartialEq> PartialEq for Rc<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}
impl<T: ?Sized + Eq> Eq for Rc<T> {}
impl<T: ?Sized + PartialOrd> PartialOrd for Rc<T> {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        (**self).partial_cmp(&**other)
    }
}
impl<T: ?Sized + Ord> Ord for Rc<T> {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        (**self).cmp(&**other)
    }
}
impl<T: ?Sized + core::hash::Hash> core::hash::Hash for Rc<T> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        (**self).hash(state)
    }
}
impl<T: ?Sized> core::borrow::Borrow<T> for Rc<T> {
    fn borrow(&self) -> &T {
        self
    }
}
impl<T: ?Sized + core::error::Error> core::error::Error for Rc<T> {
    #[allow(deprecated)]
    fn description(&self) -> &str {
        core::error::Error::description(&**self)
    }
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        core::error::Error::source(&**self)
    }
}

impl<T> Weak<T> {
    pub const fn new() -> Weak<T> {
        Weak {
            ptr: None,
            // SAFETY: the sentinel is nonnull and is never dereferenced.
            data: unsafe { NonNull::new_unchecked(EMPTY_WEAK_ADDR as *mut T) },
            owner: PhantomData,
        }
    }
}
impl<T: ?Sized> Weak<T> {
    /// Returns the payload pointer without changing the weak count.
    pub fn as_ptr(&self) -> *const T {
        self.data.as_ptr()
    }

    /// Consumes the handle while retaining its weak count, if any.
    pub fn into_raw(self) -> *const T {
        let data = self.as_ptr();
        core::mem::forget(self);
        data
    }

    /// Rebuilds a weak handle transferred by `into_raw`.
    ///
    /// # Safety
    /// `ptr` must come from `Weak::into_raw` for a layout-compatible payload.
    /// Its weak count, if any, must not have been reclaimed already.
    pub unsafe fn from_raw(ptr: *const T) -> Self {
        // SAFETY: the transferred weak count pins the nonempty allocation
        // header even after T drops. Empty handles carry a nonnull sentinel.
        unsafe {
            let header = if ptr.addr() == EMPTY_WEAK_ADDR {
                None
            } else {
                Some(header_of(ptr))
            };
            Weak {
                ptr: header,
                data: NonNull::new_unchecked(ptr as *mut T),
                owner: PhantomData,
            }
        }
    }

    pub fn upgrade(&self) -> Option<Rc<T>> {
        let header = self.ptr?;
        // SAFETY: this weak owner pins the header. Nonzero strong means T is
        // initialized; no other thread can change these non-atomic counters.
        unsafe {
            if header.as_ref().strong.get() == 0 {
                return None;
            }
            increment(&header.as_ref().strong);
            Some(Rc {
                data: self.data,
                owner: PhantomData,
            })
        }
    }
    pub fn strong_count(&self) -> usize {
        match self.ptr {
            // SAFETY: this weak handle retains the allocation header.
            Some(header) => unsafe { header.as_ref().strong.get() },
            None => 0,
        }
    }
    pub fn weak_count(&self) -> usize {
        if self.strong_count() == 0 {
            return 0;
        }
        // SAFETY: a live strong owner retains the implicit weak counted here.
        unsafe { self.ptr.unwrap().as_ref().weak.get() - 1 }
    }
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }
}
impl<T: ?Sized> Clone for Weak<T> {
    fn clone(&self) -> Self {
        if let Some(header) = self.ptr {
            // SAFETY: self keeps this header alive even after T is destroyed.
            increment(unsafe { &header.as_ref().weak });
        }
        Weak {
            ptr: self.ptr,
            data: self.data,
            owner: PhantomData,
        }
    }
}
impl<T: ?Sized> Drop for Weak<T> {
    fn drop(&mut self) {
        if let Some(ptr) = self.ptr {
            drop(Release { ptr });
        }
    }
}
impl<T> Default for Weak<T> {
    fn default() -> Self {
        Weak::new()
    }
}
impl<T: ?Sized> core::fmt::Debug for Weak<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("(Weak)")
    }
}
impl<T: ?Sized> core::marker::Unpin for Weak<T> {}
impl<T: ?Sized + core::panic::RefUnwindSafe> core::panic::UnwindSafe for Weak<T> {}
impl<T: ?Sized + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for Weak<T> {}

#[cfg(test)]
mod tests {
    use super::Rc;
    #[test]
    fn count_overflow_aborts() {
        if std::env::var_os("FLUX_RC_OVERFLOW_CHILD").is_some() {
            let owner = Rc::new(7u32);
            // SAFETY: the handle keeps this allocation live. Only its Cell
            // counter is changed, and this child must abort before destruction.
            unsafe {
                (*owner.header().as_ptr()).strong.set(isize::MAX as usize);
            }
            let _ = owner.clone();
            panic!("overflow clone returned");
        }
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "rc::tests::count_overflow_aborts"])
            .env("FLUX_RC_OVERFLOW_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            result.status.code().is_none(),
            "overflow must abort: {:?}",
            result.status
        );
    }
}
