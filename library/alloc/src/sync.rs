//! Atomic shared ownership of values and slices. The weak count includes one
//! implicit owner until the last strong owner has finished destroying T.
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ops::Deref;
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use core::sync::atomic::{AtomicUsize, fence};

use crate::alloc::{Layout, alloc, alloc_zeroed, dealloc, handle_alloc_error};
use crate::vec::Vec;

struct Header {
    strong: AtomicUsize,
    weak: AtomicUsize,
    layout: Layout,
}

/// Shared ownership of a value or slice. Cloning shares the allocation.
#[lang = "arc"]
pub struct Arc<T: ?Sized> {
    data: NonNull<T>,
    owner: PhantomData<T>,
}

/// An allocation owner that does not keep its payload alive.
pub struct Weak<T: ?Sized> {
    ptr: Option<NonNull<Header>>,
    data: NonNull<T>,
    owner: PhantomData<T>,
}

// An aligned allocation cannot place its payload at the all-ones address.
const EMPTY_WEAK_ADDR: usize = usize::MAX;

// SAFETY: counters are atomic; accessing or transferring the shared payload
// requires both Send and Sync. Neither handle provides mutable payload access.
unsafe impl<T: ?Sized + Send + Sync> Send for Arc<T> {}
unsafe impl<T: ?Sized + Send + Sync> Sync for Arc<T> {}
// SAFETY: upgrading shares T and the last strong owner may destroy T on any
// thread. The same Send + Sync requirements apply even to a weak handle.
unsafe impl<T: ?Sized + Send + Sync> Send for Weak<T> {}
unsafe impl<T: ?Sized + Send + Sync> Sync for Weak<T> {}

// Check before CAS: even leaked or concurrently cloned handles cannot wrap.
fn increment(counter: &AtomicUsize) {
    let mut old = counter.load(Relaxed);
    loop {
        if old >= isize::MAX as usize {
            core::panicking::abort_now();
        }
        match counter.compare_exchange_weak(old, old + 1, Relaxed, Relaxed) {
            Ok(_) => return,
            Err(observed) => old = observed,
        }
    }
}

// get_mut briefly locks a weak count of one. A concurrent downgrade from
// another strong owner must wait for that probe, rather than overflow-abort.
fn increment_weak(counter: &AtomicUsize) {
    let mut old = counter.load(Relaxed);
    loop {
        if old == usize::MAX { old = counter.load(Relaxed); continue; }
        if old >= isize::MAX as usize { core::panicking::abort_now(); }
        match counter.compare_exchange_weak(old, old + 1, Acquire, Relaxed) {
            Ok(_) => return,
            Err(observed) => old = observed,
        }
    }
}

impl<T> Arc<T> {
    /// Allocates storage and gives `init` a weak handle before publishing T.
    /// Upgrading that handle during the initializer returns `None`.
    pub fn new_cyclic<F>(init: F) -> Self
    where F: FnOnce(&Weak<T>) -> T {
        let raw = allocate_with(Layout::new::<T>(), 0, false);
        // SAFETY: allocation returned an aligned, nonnull payload address and
        // initialized a header with one weak count.
        let (data, header) = unsafe {
            let data = NonNull::new_unchecked(raw as *mut T);
            (data, header_of(data.as_ptr()))
        };
        let weak = Weak { ptr: Some(header), data, owner: PhantomData };
        let value = init(&weak);
        // SAFETY: no upgrade can succeed until we publish the strong count.
        // On unwind from init the weak handle alone governs allocation cleanup.
        unsafe {
            ptr::write(data.as_ptr(), value);
            (*header.as_ptr()).strong.store(1, Release);
        }
        core::mem::forget(weak);
        Self { data, owner: PhantomData }
    }

    /// Allocates space for one value without initializing it.
    pub fn new_uninit() -> Arc<MaybeUninit<T>> {
        Self::allocate_uninit(false)
    }

    /// Allocates space for one value and fills it with zero bytes.
    pub fn new_zeroed() -> Arc<MaybeUninit<T>> {
        Self::allocate_uninit(true)
    }

    fn allocate_uninit(zeroed: bool) -> Arc<MaybeUninit<T>> {
        let raw = allocate_with(Layout::new::<T>(), 1, zeroed);
        // SAFETY: MaybeUninit has the payload layout and permits uninitialized bytes.
        let data = unsafe { NonNull::new_unchecked(raw as *mut MaybeUninit<T>) };
        Arc { data, owner: PhantomData }
    }

    /// Maps the shared value and reuses the allocation when uniquely owned
    /// and the output layout matches.
    pub fn map<U>(mut this: Self, f: impl FnOnce(&T) -> U) -> Arc<U> {
        if Layout::new::<T>() == Layout::new::<U>() && Self::get_mut(&mut this).is_some() {
            let data = Self::into_raw(this);
            // SAFETY: the only strong owner transferred its count. No weak
            // handles can access the payload. An uninitialized output guard
            // keeps the allocation owned even if f unwinds.
            unsafe {
                let value = ptr::read(data);
                let mut output = Arc::from_raw(data.cast::<MaybeUninit<U>>());
                output.data.as_mut().write(f(&value));
                output.assume_init()
            }
        } else {
            let value = f(&*this);
            drop(this);
            Arc::new(value)
        }
    }

    /// Moves out the payload if this is the only strong owner.
    /// Outstanding weak owners retain the allocation but can no longer upgrade.
    pub fn try_unwrap(this: Self) -> Result<T, Self> {
        let header = this.header();
        // SAFETY: this owner retains the initialized header and implicit weak.
        let strong = unsafe { &(*header.as_ptr()).strong };
        if strong.compare_exchange(1, 0, Relaxed, Relaxed).is_err() {
            return Err(this);
        }
        fence(Acquire);
        let data = this.data;
        core::mem::forget(this);
        // SAFETY: the successful CAS excluded every other strong owner and
        // future upgrades. This call consumes the remaining implicit weak.
        Ok(unsafe { Self::take_value(header, data) })
    }

    /// Consumes this owner, returning the payload to the caller that releases the
    /// last strong count. If every clone calls this method, exactly one gets it.
    pub fn into_inner(this: Self) -> Option<T> {
        let header = this.header();
        let data = this.data;
        core::mem::forget(this);
        // SAFETY: the forgotten owner contributes one strong count, which keeps
        // the header allocated until this atomic decrement completes.
        if unsafe { (*header.as_ptr()).strong.fetch_sub(1, Release) } != 1 {
            return None;
        }
        fence(Acquire);
        // SAFETY: the decrement consumed the last strong count. This call
        // consumes the remaining implicit weak.
        Some(unsafe { Self::take_value(header, data) })
    }

    // The caller must have reduced the strong count to zero and own the
    // implicit weak count. The payload must still be initialized.
    unsafe fn take_value(header: NonNull<Header>, data: NonNull<T>) -> T {
        let weak = Weak { ptr: Some(header), data, owner: PhantomData };
        // SAFETY: the only remaining owners are weak and cannot access T.
        let value = unsafe { ptr::read(data.as_ptr()) };
        drop(weak);
        value
    }

    /// Moves out the value when uniquely owned, or clones the shared value.
    pub fn unwrap_or_clone(this: Self) -> T where T: Clone {
        match Self::try_unwrap(this) {
            Ok(value) => value,
            Err(shared) => (*shared).clone(),
        }
    }

    /// Allocates the value and pins it in place.
    pub fn pin(value: T) -> core::pin::Pin<Arc<T>> {
        // SAFETY: a fresh Arc keeps its value in one allocation and there
        // are no other owners that could move the value out.
        unsafe { core::pin::Pin::new_unchecked(Arc::new(value)) }
    }

    /// Moves a value into a new allocation, including for zero-sized T.
    pub fn new(value: T) -> Arc<T> {
        let raw = allocate(Layout::new::<T>());
        // SAFETY: aligned fresh payload storage, initialized before publication.
        unsafe {
            let data = raw as *mut T;
            ptr::write(data, value);
            Arc {
                data: NonNull::new_unchecked(data),
                owner: PhantomData,
            }
        }
    }
}

impl<T: Default> Default for Arc<T> {
    fn default() -> Self { Arc::new(T::default()) }
}

impl<T: ?Sized> Default for core::pin::Pin<Arc<T>> where Arc<T>: Default {
    fn default() -> Self {
        // SAFETY: This pins the allocation created by Arc::default.
        unsafe { core::pin::Pin::new_unchecked(Arc::<T>::default()) }
    }
}
impl<T> Default for Arc<[T]> {
    fn default() -> Self { Arc::from(Vec::new()) }
}
impl<T: Clone> From<&[T]> for Arc<[T]> {
    fn from(values: &[T]) -> Self { Arc::from(values.to_vec()) }
}
impl<T: ?Sized> core::convert::AsRef<T> for Arc<T> {
    fn as_ref(&self) -> &T { &**self }
}

impl<T, const N: usize> TryFrom<Arc<[T]>> for Arc<[T; N]> {
    type Error = Arc<[T]>;

    fn try_from(value: Arc<[T]>) -> Result<Self, Self::Error> {
        if value.len() != N {
            return Err(value);
        }
        // The array has the same payload layout. Transfer the strong handle
        // without changing its allocation or reference count.
        let value = core::mem::ManuallyDrop::new(value);
        Ok(Self { data: value.data.cast(), owner: PhantomData })
    }
}

impl<T: ?Sized> Arc<T> {

    fn header(&self) -> NonNull<Header> {
        // SAFETY: this strong owner pins the payload and its allocation.
        unsafe { header_of(self.data.as_ptr()) }
    }

    /// Returns the payload pointer without changing the strong owner count.
    /// The pointer remains valid while a strong owner keeps the value alive.
    pub fn as_ptr(this: &Self) -> *const T {
        this.data.as_ptr()
    }

    /// Creates a weak owner without extending the payload's lifetime.
    pub fn downgrade(this: &Arc<T>) -> Weak<T> {
        // SAFETY: a strong owner pins the header and its implicit weak count.
        increment_weak(unsafe { &(*this.header().as_ptr()).weak });
        Weak {
            ptr: Some(this.header()),
            data: this.data,
            owner: PhantomData,
        }
    }

    /// A snapshot of the current number of strong owners.
    pub fn strong_count(this: &Arc<T>) -> usize {
        // SAFETY: a strong owner pins its allocation header.
        unsafe { (*this.header().as_ptr()).strong.load(Acquire) }
    }

    /// Whether two handles share an allocation.
    pub fn ptr_eq(this: &Arc<T>, other: &Arc<T>) -> bool {
        this.header().as_ptr() == other.header().as_ptr()
    }

    pub fn get_mut(this: &mut Arc<T>) -> Option<&mut T> {
        // SAFETY: this strong owner pins the initialized header.
        let header = unsafe { this.header().as_ref() };
        if header.weak.compare_exchange(1, usize::MAX, Acquire, Relaxed).is_err() { return None; }
        let unique = header.strong.load(Acquire) == 1;
        header.weak.store(1, Release);
        if unique {
            // SAFETY: no other strong or weak owner exists, and &mut this
            // prevents a new handle while the exclusive payload borrow lives.
            Some(unsafe { this.data.as_mut() })
        } else { None }
    }
}

struct RestoreStrong<'a> { counter: &'a AtomicUsize, armed: bool }
impl Drop for RestoreStrong<'_> {
    fn drop(&mut self) { if self.armed { self.counter.store(1, Release); } }
}

// These are the represented CloneToUninit cases: sized Clone payloads and
// slices of Clone elements. Keeping the trait private exposes one make_mut
// method without adding unstable standard-library trait names to user code.
trait ClonePayload {
    fn clone_arc(&self) -> Arc<Self>;
    unsafe fn move_arc(raw: *const Self) -> Arc<Self>;
}
impl<T: Clone> ClonePayload for T {
    fn clone_arc(&self) -> Arc<T> { Arc::new(self.clone()) }
    unsafe fn move_arc(raw: *const T) -> Arc<T> {
        let storage = allocate(Layout::new::<T>());
        // SAFETY: allocate completed before the move. The fresh storage is
        // aligned, and make_mut suppresses destruction of the old payload.
        unsafe {
            let data = storage as *mut T;
            ptr::write(data, ptr::read(raw));
            Arc { data: NonNull::new_unchecked(data), owner: PhantomData }
        }
    }
}
impl<T: Clone> ClonePayload for [T] {
    fn clone_arc(&self) -> Arc<[T]> { Arc::from(self.to_vec()) }
    unsafe fn move_arc(raw: *const [T]) -> Arc<[T]> {
        let len = raw.len();
        let layout = match Layout::array::<T>(len) {
            Ok(layout) => layout,
            Err(_) => crate::raw_vec::capacity_overflow(),
        };
        let storage = allocate(layout);
        // SAFETY: allocation completed before transferring ownership. No
        // fallible operation remains after moving the initialized elements.
        unsafe {
            let data = storage as *mut T;
            ptr::copy_nonoverlapping(raw as *const T, data, len);
            let slice = ptr::slice_from_raw_parts_mut(data, len);
            Arc { data: NonNull::new_unchecked(slice), owner: PhantomData }
        }
    }
}
#[allow(private_bounds)]
impl<T: ?Sized + ClonePayload> Arc<T> {
    pub fn make_mut(this: &mut Self) -> &mut T {
        let header = this.header();
        // SAFETY: this owns a strong count and the associated implicit weak count.
        let counter = unsafe { &(*header.as_ptr()).strong };
        // SAFETY: the same strong owner pins the weak counter in this header.
        let weak_count = unsafe { &(*header.as_ptr()).weak };
        if counter.compare_exchange(1, 0, Acquire, Relaxed).is_err() {
            let replacement = <T as ClonePayload>::clone_arc(&**this);
            let old = core::mem::replace(this, replacement);
            drop(old);
        } else if weak_count.load(Acquire) != 1 {
            let mut restore = RestoreStrong { counter, armed: true };
            // SAFETY: the successful CAS reserved the last strong owner.
            let replacement = unsafe { <T as ClonePayload>::move_arc(this.data.as_ptr() as *const T) };
            restore.armed = false;
            drop(restore);
            let old = core::mem::replace(this, replacement);
            // The old payload moved; release only its implicit weak owner. Any
            // surviving weak handles now observe strong == 0 and cannot upgrade.
            let weak = Weak { ptr: Some(old.header()), data: old.data, owner: PhantomData };
            core::mem::forget(old);
            drop(weak);
        } else { counter.store(1, Release); }
        // SAFETY: the retained allocation was unique, or this now holds a fresh
        // allocation after cloning/moving. No weak handle can alias its payload.
        unsafe { this.data.as_mut() }
    }
}

impl<T: ?Sized> Clone for Arc<T> {
    fn clone(&self) -> Arc<T> {
        // SAFETY: self pins the header and keeps strong above zero.
        increment(unsafe { &(*self.header().as_ptr()).strong });
        Arc {
            data: self.data,
            owner: PhantomData,
        }
    }
}

impl<T: ?Sized> Deref for Arc<T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: this strong owner keeps initialized T alive for the borrow.
        unsafe { self.data.as_ref() }
    }
}

impl<T: ?Sized + core::fmt::Debug> core::fmt::Debug for Arc<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(&**self, f)
    }
}

// SAFETY: releasing the count only uses the header and runs T's destructor.
// The ownership marker preserves the lifetime obligations of that destructor.
unsafe impl<#[may_dangle] T: ?Sized> Drop for Arc<T> {
    fn drop(&mut self) {
        // SAFETY: self owns one strong count; only the last owner destroys T.
        unsafe {
            if (*self.header().as_ptr()).strong.fetch_sub(1, Release) != 1 {
                return;
            }
            fence(Acquire);
            self.drop_slow();
        }
    }
}

impl<T: ?Sized> Arc<T> {
    /// Destroys the value once the last strong owner has let go. Out of line,
    /// as in rustc's library: few drops are the last, and every drop would
    /// carry this code otherwise.
    ///
    /// # Safety
    ///
    /// The strong count has reached zero, and no caller runs this twice.
    #[inline(never)]
    unsafe fn drop_slow(&mut self) {
        // Retain the implicit weak through destruction, including reentrant
        // weak drops. The guard also releases it if destruction unwinds.
        let guard: Weak<T> = Weak {
            ptr: Some(self.header()),
            data: self.data,
            owner: PhantomData,
        };
        // SAFETY: the caller owned the last strong count, so the payload is
        // live and nothing else reads it. Dynamic drop uses payload metadata,
        // never a reference to the header.
        unsafe { ptr::drop_in_place(self.data.as_ptr()) };
        drop(guard);
    }
}

impl<T> Weak<T> {
    /// An empty weak handle: no allocation and no invalid payload value.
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
    /// Returns a snapshot of the allocation's strong count, or zero if empty.
    pub fn strong_count(&self) -> usize {
        match self.ptr {
            // SAFETY: this weak owner keeps the allocation header alive.
            Some(header) => unsafe { (*header.as_ptr()).strong.load(Relaxed) },
            None => 0,
        }
    }

    /// Returns the number of weak owners while there are still strong owners.
    pub fn weak_count(&self) -> usize {
        let Some(ptr) = self.ptr else {
            return 0;
        };
        // SAFETY: our weak count keeps the allocation header alive.
        let header = unsafe { ptr.as_ref() };
        let weak = header.weak.load(Acquire);
        if header.strong.load(Relaxed) == 0 { 0 } else { weak - 1 }
    }

    /// Returns the stored payload pointer without acquiring a strong count.
    /// Access through it requires a live strong owner of that payload.
    pub fn as_ptr(&self) -> *const T {
        self.data.as_ptr()
    }

    /// Consumes this handle, leaving its weak count with the returned pointer.
    pub fn into_raw(self) -> *const T {
        let data = self.as_ptr();
        core::mem::forget(self);
        data
    }

    /// Rebuilds a weak handle and takes over the count left by `into_raw`.
    ///
    /// # Safety
    /// The pointer must come from `Weak::into_raw` with compatible payload
    /// layout. The transferred count, if any, must still be outstanding.
    pub unsafe fn from_raw(ptr: *const T) -> Self {
        // SAFETY: the transferred count keeps the header live. The sentinel
        // is nonnull and represents an empty handle without an allocation.
        unsafe {
            let header = if ptr.addr() == EMPTY_WEAK_ADDR {
                None
            } else {
                Some(header_of(ptr))
            };
            Self {
                ptr: header,
                data: NonNull::new_unchecked(ptr as *mut T),
                owner: PhantomData,
            }
        }
    }

    /// Tests whether the handles refer to the same allocation. Two empty
    /// handles compare equal, and pointer metadata does not affect identity.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }

    /// Acquires a strong owner only while the payload is still alive.
    pub fn upgrade(&self) -> Option<Arc<T>> {
        let ptr = self.ptr?;
        // SAFETY: this weak owner pins the initialized header, even after T dies.
        let strong = unsafe { &(*ptr.as_ptr()).strong };
        let mut old = strong.load(Relaxed);
        loop {
            if old == 0 {
                return None;
            }
            if old >= isize::MAX as usize {
                core::panicking::abort_now();
            }
            match strong.compare_exchange_weak(old, old + 1, Acquire, Relaxed) {
                Ok(_) => {
                    return Some(Arc {
                        data: self.data,
                        owner: PhantomData,
                    });
                }
                Err(observed) => old = observed,
            }
        }
    }
}

impl<T: ?Sized> Clone for Weak<T> {
    fn clone(&self) -> Weak<T> {
        if let Some(ptr) = self.ptr {
            // SAFETY: self owns a weak count, pinning the header.
            increment_weak(unsafe { &(*ptr.as_ptr()).weak });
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
            // SAFETY: only the last weak owner frees the header. It does not
            // access dead T or run drop glue for the payload a second time.
            unsafe {
                if (*ptr.as_ptr()).weak.fetch_sub(1, Release) != 1 {
                    return;
                }
                fence(Acquire);
                let layout = (*ptr.as_ptr()).layout;
                dealloc(ptr.as_ptr() as *mut u8, layout);
            }
        }
    }
}

// Header layout is erased and stable under future array-to-slice owner unsizing.
// Keep the original allocation layout alive independently of payload metadata.
fn allocate(payload: Layout) -> *mut u8 {
    allocate_with(payload, 1, false)
}

fn allocate_with(payload: Layout, strong: usize, zeroed: bool) -> *mut u8 {
    let header = Layout::new::<Header>();
    let align = if header.align() > payload.align() {
        header.align()
    } else {
        payload.align()
    };
    let padded = match header.size().checked_add(payload.align() - 1) {
        Some(size) => size,
        None => crate::raw_vec::capacity_overflow(),
    };
    let offset = padded & !(payload.align() - 1);
    let size = match offset.checked_add(payload.size()) {
        Some(size) => size,
        None => crate::raw_vec::capacity_overflow(),
    };
    let layout = match Layout::from_size_align(size, align) {
        Ok(layout) => layout,
        Err(_) => crate::raw_vec::capacity_overflow(),
    };
    // SAFETY: the nonempty header guarantees a nonzero allocation size.
    unsafe {
        let base = if zeroed { alloc_zeroed(layout) } else { alloc(layout) };
        if base.is_null() {
            handle_alloc_error(layout);
        }
        let raw = base as *mut Header;
        ptr::write(
            raw,
            Header {
                strong: AtomicUsize::new(strong),
                weak: AtomicUsize::new(1),
                layout,
            },
        );
        base.add(offset)
    }
}

impl<T> Arc<MaybeUninit<T>> {
    /// Reinterprets this allocation as one initialized value.
    ///
    /// # Safety
    /// The value must be initialized and valid for T.
    pub unsafe fn assume_init(self) -> Arc<T> {
        let data = self.data.cast::<T>();
        core::mem::forget(self);
        Arc { data, owner: PhantomData }
    }
}

impl<T> Arc<[T]> {
    /// Allocates a slice of uninitialized elements.
    pub fn new_uninit_slice(len: usize) -> Arc<[MaybeUninit<T>]> {
        Self::allocate_uninit_slice(len, false)
    }

    /// Allocates a slice and fills its element storage with zero bytes.
    pub fn new_zeroed_slice(len: usize) -> Arc<[MaybeUninit<T>]> {
        Self::allocate_uninit_slice(len, true)
    }

    fn allocate_uninit_slice(len: usize, zeroed: bool) -> Arc<[MaybeUninit<T>]> {
        let layout = match Layout::array::<T>(len) {
            Ok(layout) => layout,
            Err(_) => crate::raw_vec::capacity_overflow(),
        };
        let raw = allocate_with(layout, 1, zeroed);
        // SAFETY: we allocated aligned storage for len MaybeUninit elements.
        let data = unsafe { NonNull::new_unchecked(raw as *mut MaybeUninit<T>) };
        let data = NonNull::slice_from_raw_parts(data, len);
        Arc { data, owner: PhantomData }
    }
}

impl<T> Arc<[MaybeUninit<T>]> {
    /// Reinterprets this allocation as a slice of initialized values.
    ///
    /// # Safety
    /// Each element must be initialized and valid for T.
    pub unsafe fn assume_init(self) -> Arc<[T]> {
        let data = NonNull::slice_from_raw_parts(self.data.cast::<T>(), self.data.len());
        core::mem::forget(self);
        Arc { data, owner: PhantomData }
    }
}

impl<T> From<Vec<T>> for Arc<[T]> {
    fn from(mut values: Vec<T>) -> Arc<[T]> {
        let len = values.len();
        let layout = match Layout::array::<T>(len) {
            Ok(layout) => layout,
            Err(_) => crate::raw_vec::capacity_overflow(),
        };
        let raw = allocate(layout);
        // SAFETY: separate aligned storage for len elements; moving bytes then
        // clearing the source length transfers ownership without cloning. The
        // slice is formed only after all elements are initialized (also ZSTs).
        unsafe {
            let data = raw as *mut T;
            ptr::copy_nonoverlapping(values.as_ptr(), data, len);
            values.set_len(0);
            let slice = core::slice::from_raw_parts_mut(data, len);
            Arc {
                data: NonNull::new_unchecked(slice as *mut [T]),
                owner: PhantomData,
            }
        }
    }
}

impl<T> FromIterator<T> for Arc<[T]> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Arc<[T]> {
        let values: Vec<T> = iter.into_iter().collect();
        values.into()
    }
}

impl<T: ?Sized + core::cmp::PartialEq> core::cmp::PartialEq for Arc<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: ?Sized + core::cmp::Eq> core::cmp::Eq for Arc<T> {}

impl<T: ?Sized + core::hash::Hash> core::hash::Hash for Arc<T> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        (**self).hash(state);
    }
}

mod box_conversion;

// Moving the owner does not pin or move the separately allocated payload.
impl<T: ?Sized> core::marker::Unpin for Arc<T> {}
impl<T: ?Sized> core::marker::Unpin for Weak<T> {}

impl Arc<dyn core::any::Any + Send + Sync> {
    /// Retains the allocation and counts when its payload has the requested type.
    pub fn downcast<T: core::any::Any + Send + Sync>(self) -> Result<Arc<T>, Self> {
        if (*self).is::<T>() {
            let data = self.data.as_ptr() as *mut T;
            core::mem::forget(self);
            // SAFETY: dynamic identity proves T; forgetting the source transfers
            // exactly one strong owner and retains the original header/layout.
            Ok(Arc { data: unsafe { NonNull::new_unchecked(data) }, owner: PhantomData })
        } else {
            Err(self)
        }
    }
}

// Shared ownership follows the payload's unwind contracts, not its raw handle.
impl<T: ?Sized + core::panic::RefUnwindSafe> core::panic::UnwindSafe for Arc<T> {}
impl<T: ?Sized + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for Arc<T> {}
impl<T: ?Sized + core::panic::RefUnwindSafe> core::panic::UnwindSafe for Weak<T> {}
impl<T: ?Sized + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for Weak<T> {}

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

impl<T: ?Sized> Arc<T> {
    /// Consumes the handle, keeping its strong count, and returns the payload pointer.
    pub fn into_raw(this: Self) -> *const T {
        let data = this.data.as_ptr() as *const T;
        core::mem::forget(this);
        data
    }
    /// Rebuilds a handle from `into_raw`'s pointer, taking over its strong count.
    ///
    /// # Safety
    /// `ptr` must come from `Arc::into_raw` for the same payload type, and its
    /// strong count must not have been reclaimed already.
    pub unsafe fn from_raw(ptr: *const T) -> Self {
        // SAFETY: forwarded from the caller's contract.
        unsafe { Arc { data: NonNull::new_unchecked(ptr as *mut T), owner: PhantomData } }
    }
    /// # Safety
    /// `ptr` must come from `Arc::into_raw` and its allocation must be alive.
    pub unsafe fn increment_strong_count(ptr: *const T) {
        // SAFETY: forwarded from the caller's contract.
        increment(unsafe { &(*header_of(ptr).as_ptr()).strong });
    }
    /// # Safety
    /// `ptr` must come from `Arc::into_raw`, and the call releases one strong count.
    pub unsafe fn decrement_strong_count(ptr: *const T) {
        // SAFETY: forwarded from the caller's contract.
        drop(unsafe { Arc::from_raw(ptr) });
    }
    /// A snapshot of the current number of weak owners.
    pub fn weak_count(this: &Self) -> usize {
        // SAFETY: a strong owner pins its allocation header.
        let weak = unsafe { (*this.header().as_ptr()).weak.load(Acquire) };
        // The implicit weak owner is not counted; usize::MAX marks get_mut's probe.
        if weak == usize::MAX { 0 } else { weak - 1 }
    }
}

// Moves the bytes into an Arc<[u8]> and reinterprets them as the target
// payload, which must have the same layout and metadata as [u8].
fn bytes_arc(bytes: &[u8]) -> Arc<[u8]> { Arc::from(bytes) }
impl From<&str> for Arc<str> {
    fn from(value: &str) -> Arc<str> {
        let bytes = bytes_arc(value.as_bytes());
        // SAFETY: the bytes are valid UTF-8, and str has [u8]'s layout and metadata.
        unsafe { Arc::from_raw(Arc::into_raw(bytes) as *const str) }
    }
}
impl From<&mut str> for Arc<str> {
    fn from(value: &mut str) -> Arc<str> { Arc::from(&*value) }
}
impl From<crate::string::String> for Arc<str> {
    fn from(value: crate::string::String) -> Arc<str> { Arc::from(value.as_str()) }
}
impl From<&crate::string::String> for Arc<str> {
    fn from(value: &crate::string::String) -> Arc<str> { Arc::from(value.as_str()) }
}
impl<'a, B: crate::borrow::ToOwned + ?Sized> From<crate::borrow::Cow<'a, B>> for Arc<B>
where Arc<B>: From<&'a B> + From<B::Owned> {
    fn from(value: crate::borrow::Cow<'a, B>) -> Arc<B> {
        match value {
            crate::borrow::Cow::Borrowed(value) => Arc::from(value),
            crate::borrow::Cow::Owned(value) => Arc::from(value),
        }
    }
}
impl From<Arc<str>> for Arc<[u8]> {
    fn from(value: Arc<str>) -> Arc<[u8]> {
        // SAFETY: str has [u8]'s layout and metadata, and any bytes are valid.
        unsafe { Arc::from_raw(Arc::into_raw(value) as *const [u8]) }
    }
}
impl<T> From<T> for Arc<T> {
    fn from(value: T) -> Arc<T> { Arc::new(value) }
}
impl<T: Clone> From<&mut [T]> for Arc<[T]> {
    fn from(values: &mut [T]) -> Self { Arc::from(values.to_vec()) }
}
impl<T, const N: usize> From<[T; N]> for Arc<[T]> {
    fn from(values: [T; N]) -> Self { Arc::from(Vec::from(values)) }
}
impl Default for Arc<str> {
    fn default() -> Self { Arc::from("") }
}
impl<T: ?Sized + core::fmt::Display> core::fmt::Display for Arc<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { core::fmt::Display::fmt(&**self, f) }
}
impl<T: ?Sized> core::fmt::Pointer for Arc<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Pointer::fmt(&(self.data.as_ptr() as *const T), f)
    }
}
impl<T: ?Sized + core::cmp::PartialOrd> core::cmp::PartialOrd for Arc<T> {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> { (**self).partial_cmp(&**other) }
}
impl<T: ?Sized + core::cmp::Ord> core::cmp::Ord for Arc<T> {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering { (**self).cmp(&**other) }
}
impl<T: ?Sized> core::borrow::Borrow<T> for Arc<T> {
    fn borrow(&self) -> &T { &**self }
}
impl<T: ?Sized + core::error::Error> core::error::Error for Arc<T> {
    #[allow(deprecated)]
    fn description(&self) -> &str { core::error::Error::description(&**self) }
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> { core::error::Error::source(&**self) }
}
impl<T: ?Sized> core::fmt::Debug for Weak<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.write_str("(Weak)") }
}
impl<T> Default for Weak<T> {
    fn default() -> Self { Weak::new() }
}
