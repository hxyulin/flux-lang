//! Bounded atomic storage, backed by native atomic instructions.
use crate::intrinsics;
use crate::marker::{Send, Sync};
use crate::panicking::panic;
use crate::result::Result::{self, Err, Ok};

mod storage {
    use crate::cell::UnsafeCell;

    pub trait AtomicValue {}

    macro_rules! atomic_values {
        ($($ty:ty),+ $(,)?) => {
            $(impl AtomicValue for $ty {})+
        };
    }
    atomic_values!(bool, i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);
    impl<T> AtomicValue for *mut T {}

    #[lang = "atomic"]
    #[repr(transparent)]
    pub struct Atomic<T: AtomicValue> {
        pub(super) value: UnsafeCell<T>,
    }

    impl<T: AtomicValue> Atomic<T> {
        /// Initializes the atomic value.
        pub const fn new(value: T) -> Self {
            Self { value: UnsafeCell::new(value) }
        }

        /// Borrows the underlying value under exclusive access.
        pub fn get_mut(&mut self) -> &mut T {
            self.value.get_mut()
        }

        /// Consumes the atomic and returns its value.
        pub fn into_inner(self) -> T {
            self.value.into_inner()
        }

        /// Returns a pointer to the atomic's storage.
        pub const fn as_ptr(&self) -> *mut T {
            self.value.get()
        }

        /// Views a pointer as atomic storage.
        ///
        /// # Safety
        ///
        /// The pointer must be aligned and valid as an initialized value for the
        /// returned lifetime. Accesses must follow the atomic memory model.
        pub const unsafe fn from_ptr<'a>(pointer: *mut T) -> &'a Self {
            // SAFETY: the caller provides storage and the access guarantees.
            unsafe { &*(pointer as *const Self) }
        }
    }
}
use self::storage::Atomic;

/// Memory ordering for atomic operations and fences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Ordering {
    /// No ordering of other memory accesses.
    Relaxed,
    /// Publishes prior accesses to an acquiring observer.
    Release,
    /// Observes accesses published by a releasing operation.
    Acquire,
    /// Both acquire and release ordering.
    AcqRel,
    /// Acquire/release ordering plus the sequentially consistent total order.
    SeqCst,
}
use self::Ordering::{AcqRel, Acquire, Relaxed, Release, SeqCst};

// Join the two Rust CAS orders without weakening either on Keel's
// single-order instruction. All fifteen valid pairs are accepted.
#[inline]
#[track_caller]
fn cas_order(success:Ordering,failure:Ordering)->Ordering {
    match failure {
        Release=>panic("there is no such thing as a release failure ordering"),
        AcqRel=>panic("there is no such thing as an acquire-release failure ordering"),
        SeqCst=>SeqCst,
        Relaxed=>success,
        Acquire=>match success {Relaxed|Acquire=>Acquire,Release|AcqRel=>AcqRel,SeqCst=>SeqCst},
    }
}
macro_rules! native_cas {
    ($scalar:ty,$relaxed:ident,$acquire:ident,$release:ident,$acqrel:ident,$seqcst:ident)=>{
        #[inline]
        #[track_caller]
        pub fn compare_exchange(&self,current:$scalar,new:$scalar,success:Ordering,failure:Ordering)->Result<$scalar,$scalar> {
            // SAFETY: this type owns initialized and naturally aligned storage;
            // the intrinsic accesses exactly that width and returns the old value.
            let old=unsafe {match cas_order(success,failure) {
                Relaxed=>intrinsics::$relaxed(self.value.get(),current,new),
                Acquire=>intrinsics::$acquire(self.value.get(),current,new),
                Release=>intrinsics::$release(self.value.get(),current,new),
                AcqRel=>intrinsics::$acqrel(self.value.get(),current,new),
                SeqCst=>intrinsics::$seqcst(self.value.get(),current,new),
            }};
            if old==current {Ok(old)} else {Err(old)}
        }
        #[inline]
        #[track_caller]
        pub fn compare_exchange_weak(&self,current:$scalar,new:$scalar,success:Ordering,failure:Ordering)->Result<$scalar,$scalar> {
            self.compare_exchange(current,new,success,failure)
        }
    };
}
macro_rules! atomic_updates {
    ($scalar:ty)=>{
        /// Stores `new` when the current value equals `current` and returns the observed value.
        #[deprecated(since = "1.50.0", note = "Use `compare_exchange` or `compare_exchange_weak` instead")]
        #[inline]
        #[track_caller]
        pub fn compare_and_swap(&self, current: $scalar, new: $scalar, order: Ordering) -> $scalar {
            let failure = match order {
                Relaxed | Release => Relaxed,
                Acquire | AcqRel => Acquire,
                SeqCst => SeqCst,
            };
            match self.compare_exchange(current, new, order, failure) {
                Ok(previous) | Err(previous) => previous,
            }
        }
        #[inline]
        #[track_caller]
        pub fn fetch_update<F>(&self,set_order:Ordering,fetch_order:Ordering,update:F)->Result<$scalar,$scalar>
        where F:FnMut($scalar)->Option<$scalar> {
            self.try_update(set_order, fetch_order, update)
        }
        /// Updates the value when the closure returns `Some`, and returns the previous value.
        #[inline]
        #[track_caller]
        pub fn try_update(&self,set_order:Ordering,fetch_order:Ordering,mut update:impl FnMut($scalar)->Option<$scalar>)->Result<$scalar,$scalar> {
            let mut old=self.load(fetch_order);
            loop {
                let Some(new)=update(old) else {return Err(old);};
                match self.compare_exchange_weak(old,new,set_order,fetch_order) {
                    Ok(previous)=>return Ok(previous),Err(observed)=>old=observed,
                }
            }
        }
        /// Updates the value and returns the value before the successful update.
        #[inline]
        #[track_caller]
        pub fn update(&self,set_order:Ordering,fetch_order:Ordering,mut update:impl FnMut($scalar)->$scalar)->$scalar {
            match self.try_update(set_order, fetch_order, |old| Some(update(old))) {
                Ok(previous) | Err(previous) => previous,
            }
        }
        #[inline]
        #[track_caller]
        pub fn swap(&self,value:$scalar,order:Ordering)->$scalar {
            match self.fetch_update(order,Relaxed,|_|Some(value)) {Ok(old)|Err(old)=>old}
        }
    };
}
macro_rules! atomic_integer_ops {
    ($scalar:ty)=>{
        #[inline]
        #[track_caller]
        pub fn fetch_and(&self,value:$scalar,order:Ordering)->$scalar {
            match self.fetch_update(order,Relaxed,|old|Some(old & value)) {Ok(old)|Err(old)=>old}
        }
        #[inline]
        #[track_caller]
        pub fn fetch_or(&self,value:$scalar,order:Ordering)->$scalar {
            match self.fetch_update(order,Relaxed,|old|Some(old | value)) {Ok(old)|Err(old)=>old}
        }
        #[inline]
        #[track_caller]
        pub fn fetch_xor(&self,value:$scalar,order:Ordering)->$scalar {
            match self.fetch_update(order,Relaxed,|old|Some(old ^ value)) {Ok(old)|Err(old)=>old}
        }
        #[inline]
        #[track_caller]
        pub fn fetch_nand(&self,value:$scalar,order:Ordering)->$scalar {
            match self.fetch_update(order,Relaxed,|old|Some(!(old & value))) {Ok(old)|Err(old)=>old}
        }
        #[inline]
        #[track_caller]
        pub fn fetch_max(&self,value:$scalar,order:Ordering)->$scalar {
            match self.fetch_update(order,Relaxed,|old|Some(if old>value {old} else {value})) {Ok(old)|Err(old)=>old}
        }
        #[inline]
        #[track_caller]
        pub fn fetch_min(&self,value:$scalar,order:Ordering)->$scalar {
            match self.fetch_update(order,Relaxed,|old|Some(if old<value {old} else {value})) {Ok(old)|Err(old)=>old}
        }
    };
}

/// A naturally aligned, sized atomic machine word (64 bits on Flux targets).
/// Shared accesses use only native atomic operations; exclusive access may
/// use `get_mut` or `into_inner`. No wider or overlapping access is permitted.
pub type AtomicUsize = Atomic<usize>;

// SAFETY: every shared access to the UnsafeCell is a native atomic operation.
// Send propagates structurally from UnsafeCell<usize>; no generic payload is hidden.
unsafe impl Sync for AtomicUsize {}

impl AtomicUsize {
    atomic_updates!(usize);
    atomic_integer_ops!(usize);

    /// Loads with Relaxed, Acquire or SeqCst; other orders panic.
    #[inline]
    #[track_caller]
    pub fn load(&self, order: Ordering) -> usize {
        // SAFETY: storage is initialized, aligned and accessed atomically.
        unsafe {
            match order {
                Relaxed => intrinsics::__atomic_usize_load_relaxed(self.value.get()),
                Acquire => intrinsics::__atomic_usize_load_acquire(self.value.get()),
                SeqCst => intrinsics::__atomic_usize_load_seqcst(self.value.get()),
                Release => panic("there is no such thing as a release load"),
                AcqRel => panic("there is no such thing as an acquire-release load"),
            }
        }
    }

    /// Stores with Relaxed, Release or SeqCst; other orders panic.
    #[inline]
    #[track_caller]
    pub fn store(&self, value: usize, order: Ordering) {
        // SAFETY: storage is initialized, aligned and accessed atomically.
        unsafe {
            match order {
                Relaxed => intrinsics::__atomic_usize_store_relaxed(self.value.get(), value),
                Release => intrinsics::__atomic_usize_store_release(self.value.get(), value),
                SeqCst => intrinsics::__atomic_usize_store_seqcst(self.value.get(), value),
                Acquire => panic("there is no such thing as an acquire store"),
                AcqRel => panic("there is no such thing as an acquire-release store"),
            }
        }
    }

    /// Adds with wrapping arithmetic and returns the previous value.
    #[inline]
    #[track_caller]
    pub fn fetch_add(&self, value: usize, order: Ordering) -> usize {
        // SAFETY: storage is initialized, aligned and accessed atomically.
        unsafe {
            match order {
                Relaxed => intrinsics::__atomic_usize_add_relaxed(self.value.get(), value),
                Acquire => intrinsics::__atomic_usize_add_acquire(self.value.get(), value),
                Release => intrinsics::__atomic_usize_add_release(self.value.get(), value),
                AcqRel => intrinsics::__atomic_usize_add_acqrel(self.value.get(), value),
                SeqCst => intrinsics::__atomic_usize_add_seqcst(self.value.get(), value),
            }
        }
    }

    /// Subtracts with wrapping arithmetic and returns the previous value.
    #[inline]
    #[track_caller]
    pub fn fetch_sub(&self, value: usize, order: Ordering) -> usize {
        // SAFETY: storage is initialized, aligned and accessed atomically.
        unsafe {
            match order {
                Relaxed => intrinsics::__atomic_usize_sub_relaxed(self.value.get(), value),
                Acquire => intrinsics::__atomic_usize_sub_acquire(self.value.get(), value),
                Release => intrinsics::__atomic_usize_sub_release(self.value.get(), value),
                AcqRel => intrinsics::__atomic_usize_sub_acqrel(self.value.get(), value),
                SeqCst => intrinsics::__atomic_usize_sub_seqcst(self.value.get(), value),
            }
        }
    }

    /// Replaces `current`, returning the old value in Ok on success or Err
    /// on failure. Failure Release and AcqRel panic; all other pairs are valid.
    #[inline]
    #[track_caller]
    pub fn compare_exchange(
        &self,
        current: usize,
        new: usize,
        success: Ordering,
        failure: Ordering,
    ) -> Result<usize, usize> {
        // Keel has one order: join both Rust orders without weakening either.
        // Validate failure before mapping; all fifteen remaining pairs are valid.
        let order = cas_order(success,failure);
        // SAFETY: aligned, live atomic storage. Pinned Keel CAS is strong and
        // returns the old scalar on BOTH paths, not a boolean or tuple.
        let old = unsafe {
            match order {
                Relaxed => intrinsics::__atomic_usize_cas_relaxed(self.value.get(), current, new),
                Acquire => intrinsics::__atomic_usize_cas_acquire(self.value.get(), current, new),
                Release => intrinsics::__atomic_usize_cas_release(self.value.get(), current, new),
                AcqRel => intrinsics::__atomic_usize_cas_acqrel(self.value.get(), current, new),
                SeqCst => intrinsics::__atomic_usize_cas_seqcst(self.value.get(), current, new),
            }
        };
        if old == current { Ok(old) } else { Err(old) }
    }

    /// This bounded implementation uses strong CAS, which is allowed for weak CAS.
    #[inline]
    #[track_caller]
    pub fn compare_exchange_weak(
        &self,
        current: usize,
        new: usize,
        success: Ordering,
        failure: Ordering,
    ) -> Result<usize, usize> {
        self.compare_exchange(current, new, success, failure)
    }
}

/// An atomic 64-bit unsigned word on Flux's 64-bit targets.
pub type AtomicU64 = Atomic<u64>;

// SAFETY: shared accesses use native word-width atomic operations.
unsafe impl Sync for AtomicU64 {}

impl AtomicU64 {

    fn unsigned(&self) -> &AtomicUsize {
        // SAFETY: these values have the same size and alignment and all
        // accesses through this view use the same atomic width.
        unsafe { AtomicUsize::from_ptr(self.value.get() as *mut usize) }
    }

    atomic_updates!(u64);
    atomic_integer_ops!(u64);
    #[inline]
    #[track_caller]
    pub fn load(&self, order: Ordering) -> u64 { self.unsigned().load(order) as u64 }
    #[inline]
    #[track_caller]
    pub fn store(&self, value: u64, order: Ordering) { self.unsigned().store(value as usize, order); }
    #[inline]
    #[track_caller]
    pub fn fetch_add(&self, value: u64, order: Ordering) -> u64 { self.unsigned().fetch_add(value as usize, order) as u64 }
    #[inline]
    #[track_caller]
    pub fn fetch_sub(&self, value: u64, order: Ordering) -> u64 { self.unsigned().fetch_sub(value as usize, order) as u64 }
    #[inline]
    #[track_caller]
    pub fn compare_exchange(&self, current: u64, new: u64, success: Ordering, failure: Ordering) -> Result<u64, u64> {
        match self.unsigned().compare_exchange(current as usize, new as usize, success, failure) {
            Ok(old) => Ok(old as u64), Err(old) => Err(old as u64),
        }
    }
    #[inline]
    #[track_caller]
    pub fn compare_exchange_weak(&self, current: u64, new: u64, success: Ordering, failure: Ordering) -> Result<u64, u64> {
        self.compare_exchange(current, new, success, failure)
    }
}
impl crate::default::Default for AtomicU64 {
    fn default() -> Self { Self::new(0) }
}
impl crate::convert::From<u64> for AtomicU64 {
    fn from(value: u64) -> Self { Self::new(value) }
}
impl crate::fmt::Debug for AtomicU64 {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        crate::fmt::Debug::fmt(&self.load(Relaxed), f)
    }
}

/// A naturally aligned, sized atomic 32-bit unsigned word.
/// Shared accesses use only native atomic operations; exclusive access may
/// use `get_mut` or `into_inner`. No wider or overlapping access is permitted.
pub type AtomicU32 = Atomic<u32>;

// SAFETY: every shared access to the UnsafeCell is a native atomic operation.
// Send propagates structurally from UnsafeCell<u32>; no generic payload is hidden.
unsafe impl Sync for AtomicU32 {}

impl AtomicU32 {
    atomic_updates!(u32);
    atomic_integer_ops!(u32);
    native_cas!(u32,__atomic_u32_cas_relaxed,__atomic_u32_cas_acquire,__atomic_u32_cas_release,__atomic_u32_cas_acqrel,__atomic_u32_cas_seqcst);
    #[inline]
    #[track_caller]
    pub fn fetch_sub(&self,value:u32,order:Ordering)->u32 {match self.fetch_update(order,Relaxed,|old|Some(old.wrapping_sub(value))) {Ok(old)|Err(old)=>old}}

    /// Loads with Relaxed, Acquire or SeqCst; other orders panic.
    #[inline]
    #[track_caller]
    pub fn load(&self, order: Ordering) -> u32 {
        // SAFETY: storage is initialized, aligned and accessed atomically.
        unsafe {
            match order {
                Relaxed => intrinsics::__atomic_u32_load_relaxed(self.value.get()),
                Acquire => intrinsics::__atomic_u32_load_acquire(self.value.get()),
                SeqCst => intrinsics::__atomic_u32_load_seqcst(self.value.get()),
                Release => panic("there is no such thing as a release load"),
                AcqRel => panic("there is no such thing as an acquire-release load"),
            }
        }
    }

    /// Stores with Relaxed, Release or SeqCst; other orders panic.
    #[inline]
    #[track_caller]
    pub fn store(&self, value: u32, order: Ordering) {
        // SAFETY: storage is initialized, aligned and accessed atomically.
        unsafe {
            match order {
                Relaxed => intrinsics::__atomic_u32_store_relaxed(self.value.get(), value),
                Release => intrinsics::__atomic_u32_store_release(self.value.get(), value),
                SeqCst => intrinsics::__atomic_u32_store_seqcst(self.value.get(), value),
                Acquire => panic("there is no such thing as an acquire store"),
                AcqRel => panic("there is no such thing as an acquire-release store"),
            }
        }
    }

    /// Adds with wrapping arithmetic and returns the previous value.
    #[inline]
    #[track_caller]
    pub fn fetch_add(&self, value: u32, order: Ordering) -> u32 {
        // SAFETY: storage is initialized, aligned and accessed atomically.
        unsafe {
            match order {
                Relaxed => intrinsics::__atomic_u32_add_relaxed(self.value.get(), value),
                Acquire => intrinsics::__atomic_u32_add_acquire(self.value.get(), value),
                Release => intrinsics::__atomic_u32_add_release(self.value.get(), value),
                AcqRel => intrinsics::__atomic_u32_add_acqrel(self.value.get(), value),
                SeqCst => intrinsics::__atomic_u32_add_seqcst(self.value.get(), value),
            }
        }
    }
}

/// A byte-sized atomic with the same size and alignment as u8.
pub type AtomicU8 = Atomic<u8>;
// SAFETY: every shared storage access uses a native byte atomic instruction.
unsafe impl Sync for AtomicU8 {}
impl AtomicU8 {
    atomic_updates!(u8);
    atomic_integer_ops!(u8);
    #[inline]
    #[track_caller]
    pub fn fetch_add(&self,value:u8,order:Ordering)->u8 {match self.fetch_update(order,Relaxed,|old|Some(old.wrapping_add(value))) {Ok(old)|Err(old)=>old}}
    #[inline]
    #[track_caller]
    pub fn fetch_sub(&self,value:u8,order:Ordering)->u8 {match self.fetch_update(order,Relaxed,|old|Some(old.wrapping_sub(value))) {Ok(old)|Err(old)=>old}}
    #[inline]
    #[track_caller]
    pub fn load(&self,order:Ordering)->u8{
        // SAFETY: the live byte storage is initialized; each branch uses an
        // atomic load of exactly its declared width and a valid ordering.
        unsafe{match order{
            Relaxed=>intrinsics::__atomic_u8_load_relaxed(self.value.get()),
            Acquire=>intrinsics::__atomic_u8_load_acquire(self.value.get()),
            SeqCst=>intrinsics::__atomic_u8_load_seqcst(self.value.get()),
            Release=>panic("there is no such thing as a release load"),
            AcqRel=>panic("there is no such thing as an acquire-release load"),
        }}
    }
    #[inline]
    #[track_caller]
    pub fn store(&self,value:u8,order:Ordering){
        // SAFETY: the live byte storage is initialized and all shared accesses
        // use atomic stores of exactly one byte with a validated ordering.
        unsafe{match order{
            Relaxed=>intrinsics::__atomic_u8_store_relaxed(self.value.get(),value),
            Release=>intrinsics::__atomic_u8_store_release(self.value.get(),value),
            SeqCst=>intrinsics::__atomic_u8_store_seqcst(self.value.get(),value),
            Acquire=>panic("there is no such thing as an acquire store"),
            AcqRel=>panic("there is no such thing as an acquire-release store"),
        }}
    }
    /// Replaces `current`, returning the old value in Ok on success or Err
    /// on failure. Failure Release and AcqRel panic; all other pairs are valid.
    #[inline]
    #[track_caller]
    pub fn compare_exchange(
        &self,
        current: u8,
        new: u8,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u8, u8> {
        // Keel has one order: join both Rust orders without weakening either.
        // Validate failure before mapping; all fifteen remaining pairs are valid.
        let order = cas_order(success,failure);
        // SAFETY: aligned, live atomic storage. Pinned Keel CAS is strong and
        // returns the old scalar on BOTH paths, not a boolean or tuple.
        let old = unsafe {
            match order {
                Relaxed => intrinsics::__atomic_u8_cas_relaxed(self.value.get(), current, new),
                Acquire => intrinsics::__atomic_u8_cas_acquire(self.value.get(), current, new),
                Release => intrinsics::__atomic_u8_cas_release(self.value.get(), current, new),
                AcqRel => intrinsics::__atomic_u8_cas_acqrel(self.value.get(), current, new),
                SeqCst => intrinsics::__atomic_u8_cas_seqcst(self.value.get(), current, new),
            }
        };
        if old == current { Ok(old) } else { Err(old) }
    }

    /// This bounded implementation uses strong CAS, which is allowed for weak CAS.
    #[inline]
    #[track_caller]
    pub fn compare_exchange_weak(
        &self,
        current: u8,
        new: u8,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u8, u8> {
        self.compare_exchange(current, new, success, failure)
    }
}
impl crate::default::Default for AtomicU8{fn default()->Self{Self::new(0)}}
impl crate::convert::From<u8> for AtomicU8{fn from(value:u8)->Self{Self::new(value)}}
impl crate::fmt::Debug for AtomicU8{
    fn fmt(&self,f:&mut crate::fmt::Formatter<'_>)->crate::fmt::Result{crate::fmt::Debug::fmt(&self.load(Relaxed),f)}
}

/// A two-byte atomic with the same size and alignment as u16.
pub type AtomicU16 = Atomic<u16>;
// SAFETY: every shared storage access uses a native halfword atomic instruction.
unsafe impl Sync for AtomicU16 {}
impl AtomicU16 {
    atomic_updates!(u16);
    atomic_integer_ops!(u16);
    native_cas!(u16,__atomic_u16_cas_relaxed,__atomic_u16_cas_acquire,__atomic_u16_cas_release,__atomic_u16_cas_acqrel,__atomic_u16_cas_seqcst);
    #[inline]
    #[track_caller]
    pub fn fetch_add(&self,value:u16,order:Ordering)->u16 {match self.fetch_update(order,Relaxed,|old|Some(old.wrapping_add(value))) {Ok(old)|Err(old)=>old}}
    #[inline]
    #[track_caller]
    pub fn fetch_sub(&self,value:u16,order:Ordering)->u16 {match self.fetch_update(order,Relaxed,|old|Some(old.wrapping_sub(value))) {Ok(old)|Err(old)=>old}}
    #[inline]
    #[track_caller]
    pub fn load(&self,order:Ordering)->u16{
        // SAFETY: the live halfword storage is initialized; each branch uses an
        // atomic load of exactly its declared width and a valid ordering.
        unsafe{match order{
            Relaxed=>intrinsics::__atomic_u16_load_relaxed(self.value.get()),
            Acquire=>intrinsics::__atomic_u16_load_acquire(self.value.get()),
            SeqCst=>intrinsics::__atomic_u16_load_seqcst(self.value.get()),
            Release=>panic("there is no such thing as a release load"),
            AcqRel=>panic("there is no such thing as an acquire-release load"),
        }}
    }
    #[inline]
    #[track_caller]
    pub fn store(&self,value:u16,order:Ordering){
        // SAFETY: the live halfword storage is initialized and all shared accesses
        // use atomic stores of exactly two bytes with a validated ordering.
        unsafe{match order{
            Relaxed=>intrinsics::__atomic_u16_store_relaxed(self.value.get(),value),
            Release=>intrinsics::__atomic_u16_store_release(self.value.get(),value),
            SeqCst=>intrinsics::__atomic_u16_store_seqcst(self.value.get(),value),
            Acquire=>panic("there is no such thing as an acquire store"),
            AcqRel=>panic("there is no such thing as an acquire-release store"),
        }}
    }
}
impl crate::default::Default for AtomicU16{fn default()->Self{Self::new(0)}}
impl crate::convert::From<u16> for AtomicU16{fn from(value:u16)->Self{Self::new(value)}}
impl crate::fmt::Debug for AtomicU16{
    fn fmt(&self,f:&mut crate::fmt::Formatter<'_>)->crate::fmt::Result{crate::fmt::Debug::fmt(&self.load(Relaxed),f)}
}

/// An atomic fence. Relaxed is invalid and panics.
#[inline]
#[track_caller]
pub fn fence(order: Ordering) {
    // SAFETY: fences have no storage preconditions.
    unsafe {
        match order {
            Acquire => intrinsics::__atomic_usize_fence_acquire(),
            Release => intrinsics::__atomic_usize_fence_release(),
            AcqRel => intrinsics::__atomic_usize_fence_acqrel(),
            SeqCst => intrinsics::__atomic_usize_fence_seqcst(),
            Relaxed => panic("there is no such thing as a relaxed fence"),
        }
    }
}

/// An atomic thin pointer to a sized value. This does not own the pointee.
/// Shared accesses use only native atomic operations; exclusive access may
/// use `get_mut` or `into_inner`. No wider or overlapping access is permitted.
pub type AtomicPtr<T> = Atomic<*mut T>;

// SAFETY: every shared access to the UnsafeCell is a native atomic operation.
unsafe impl<T> Sync for AtomicPtr<T> {}
// SAFETY: transferring pointer storage does not access or transfer the pointee.
unsafe impl<T> Send for AtomicPtr<T> {}

impl<T> AtomicPtr<T> {
    atomic_updates!(*mut T);
    native_cas!(*mut T,__atomic_ptr_cas_relaxed,__atomic_ptr_cas_acquire,__atomic_ptr_cas_release,__atomic_ptr_cas_acqrel,__atomic_ptr_cas_seqcst);

    /// Adds a byte displacement with wrapping and returns the previous pointer.
    pub fn fetch_byte_add(&self, bytes: usize, order: Ordering) -> *mut T {
        self.fetch_map(order, |pointer| pointer.wrapping_byte_add(bytes))
    }

    /// Subtracts a byte displacement with wrapping and returns the previous pointer.
    pub fn fetch_byte_sub(&self, bytes: usize, order: Ordering) -> *mut T {
        self.fetch_map(order, |pointer| pointer.wrapping_byte_sub(bytes))
    }

    /// Applies a bitwise AND to the address and returns the previous pointer.
    pub fn fetch_and(&self, mask: usize, order: Ordering) -> *mut T {
        self.fetch_map(order, |pointer| pointer.map_addr(|addr| addr & mask))
    }

    /// Applies a bitwise OR to the address and returns the previous pointer.
    pub fn fetch_or(&self, mask: usize, order: Ordering) -> *mut T {
        self.fetch_map(order, |pointer| pointer.map_addr(|addr| addr | mask))
    }

    /// Applies a bitwise XOR to the address and returns the previous pointer.
    pub fn fetch_xor(&self, mask: usize, order: Ordering) -> *mut T {
        self.fetch_map(order, |pointer| pointer.map_addr(|addr| addr ^ mask))
    }

    fn fetch_map<F>(&self, order: Ordering, mut map: F) -> *mut T
    where
        F: FnMut(*mut T) -> *mut T,
    {
        match self.fetch_update(order, Relaxed, |pointer| Some(map(pointer))) {
            Ok(previous) | Err(previous) => previous,
        }
    }

    /// Loads with Relaxed, Acquire or SeqCst; other orders panic.
    #[inline]
    #[track_caller]
    pub fn load(&self, order: Ordering) -> *mut T {
        // SAFETY: storage is initialized, aligned and accessed atomically.
        unsafe {
            match order {
                Relaxed => intrinsics::__atomic_ptr_load_relaxed(self.value.get()),
                Acquire => intrinsics::__atomic_ptr_load_acquire(self.value.get()),
                SeqCst => intrinsics::__atomic_ptr_load_seqcst(self.value.get()),
                Release => panic("there is no such thing as a release load"),
                AcqRel => panic("there is no such thing as an acquire-release load"),
            }
        }
    }

    /// Stores with Relaxed, Release or SeqCst; other orders panic.
    #[inline]
    #[track_caller]
    pub fn store(&self, value: *mut T, order: Ordering) {
        // SAFETY: storage is initialized, aligned and accessed atomically.
        unsafe {
            match order {
                Relaxed => intrinsics::__atomic_ptr_store_relaxed(self.value.get(), value),
                Release => intrinsics::__atomic_ptr_store_release(self.value.get(), value),
                SeqCst => intrinsics::__atomic_ptr_store_seqcst(self.value.get(), value),
                Acquire => panic("there is no such thing as an acquire store"),
                AcqRel => panic("there is no such thing as an acquire-release store"),
            }
        }
    }
}

// Signed atomics retain exactly the unsigned storage width. All bit patterns
// are valid in both signed and unsigned integers of the same width.
macro_rules! signed_atomic {
    ($name:ident, $signed:ty, $unsigned:ty, $storage:ident) => {
        pub type $name = Atomic<$signed>;
        // SAFETY: shared accesses preserve the width and use only atomics.
        unsafe impl Sync for $name {}
        // SAFETY: moving this storage transfers an owned integer.
        unsafe impl Send for $name {}
        impl $name {
            fn unsigned(&self) -> &$storage {
                // SAFETY: signed and unsigned storage have identical layout.
                unsafe { $storage::from_ptr(self.value.get() as *mut $unsigned) }
            }

            atomic_updates!($signed);
            atomic_integer_ops!($signed);
            #[inline]
            #[track_caller]
            pub fn compare_exchange(&self,current:$signed,new:$signed,success:Ordering,failure:Ordering)->Result<$signed,$signed> {
                match self.unsigned().compare_exchange(current as $unsigned,new as $unsigned,success,failure) {Ok(old)=>Ok(old as $signed),Err(old)=>Err(old as $signed)}
            }
            #[inline]
            #[track_caller]
            pub fn compare_exchange_weak(&self,current:$signed,new:$signed,success:Ordering,failure:Ordering)->Result<$signed,$signed> {
                self.compare_exchange(current,new,success,failure)
            }
            #[inline]
            #[track_caller]
            pub fn fetch_add(&self,value:$signed,order:Ordering)->$signed {match self.fetch_update(order,Relaxed,|old|Some(old.wrapping_add(value))) {Ok(old)|Err(old)=>old}}
            #[inline]
            #[track_caller]
            pub fn fetch_sub(&self,value:$signed,order:Ordering)->$signed {match self.fetch_update(order,Relaxed,|old|Some(old.wrapping_sub(value))) {Ok(old)|Err(old)=>old}}
            #[inline]
            #[track_caller]
            pub fn load(&self,order:Ordering)->$signed { self.unsigned().load(order) as $signed }
            #[inline]
            #[track_caller]
            pub fn store(&self,value:$signed,order:Ordering) { self.unsigned().store(value as $unsigned,order); }
        }
        impl crate::default::Default for $name { fn default()->Self { Self::new(0) } }
        impl crate::convert::From<$signed> for $name { fn from(value:$signed)->Self { Self::new(value) } }
        impl crate::fmt::Debug for $name {
            fn fmt(&self,f:&mut crate::fmt::Formatter<'_>)->crate::fmt::Result { crate::fmt::Debug::fmt(&self.load(Relaxed),f) }
        }
    };
}
signed_atomic!(AtomicI8,i8,u8,AtomicU8);
signed_atomic!(AtomicI16,i16,u16,AtomicU16);
signed_atomic!(AtomicI32,i32,u32,AtomicU32);
signed_atomic!(AtomicI64,i64,u64,AtomicU64);
signed_atomic!(AtomicIsize,isize,usize,AtomicUsize);

/// A one-byte boolean atomic. Its private backing byte always contains 0 or 1.
pub type AtomicBool = Atomic<bool>;

// SAFETY: shared accesses are byte-width atomic operations on 0 or 1.
unsafe impl Sync for AtomicBool {}
impl AtomicBool {

    fn unsigned(&self) -> &AtomicU8 {
        // SAFETY: these values have the same size and alignment and all
        // accesses through this view use the same atomic width.
        unsafe { AtomicU8::from_ptr(self.value.get() as *mut u8) }
    }

    #[inline]
    #[track_caller]
    pub fn fetch_nand(&self,value:bool,order:Ordering)->bool {match self.fetch_update(order,Relaxed,|old|Some(!(old & value))) {Ok(old)|Err(old)=>old}}
    #[inline]
    #[track_caller]
    pub fn fetch_xor(&self,value:bool,order:Ordering)->bool {match self.fetch_update(order,Relaxed,|old|Some(old ^ value)) {Ok(old)|Err(old)=>old}}
    #[inline]
    #[track_caller]
    pub fn fetch_or(&self,value:bool,order:Ordering)->bool {match self.fetch_update(order,Relaxed,|old|Some(old | value)) {Ok(old)|Err(old)=>old}}
    #[inline]
    #[track_caller]
    pub fn fetch_and(&self,value:bool,order:Ordering)->bool {match self.fetch_update(order,Relaxed,|old|Some(old & value)) {Ok(old)|Err(old)=>old}}
    atomic_updates!(bool);
    #[inline]
    #[track_caller]
    pub fn compare_exchange(&self,current:bool,new:bool,success:Ordering,failure:Ordering)->Result<bool,bool> {
        match self.unsigned().compare_exchange(current as u8,new as u8,success,failure) {Ok(old)=>Ok(old!=0),Err(old)=>Err(old!=0)}
    }
    #[inline]
    #[track_caller]
    pub fn compare_exchange_weak(&self,current:bool,new:bool,success:Ordering,failure:Ordering)->Result<bool,bool> {self.compare_exchange(current,new,success,failure)}

    #[inline]
    #[track_caller]
    pub fn load(&self,order:Ordering)->bool { self.unsigned().load(order)!=0 }
    #[inline]
    #[track_caller]
    pub fn store(&self,value:bool,order:Ordering) { self.unsigned().store(value as u8,order); }
}
impl crate::default::Default for AtomicBool { fn default()->Self { Self::new(false) } }
impl crate::convert::From<bool> for AtomicBool { fn from(value:bool)->Self { Self::new(value) } }
impl crate::fmt::Debug for AtomicBool {
    fn fmt(&self,f:&mut crate::fmt::Formatter<'_>)->crate::fmt::Result { crate::fmt::Debug::fmt(&self.load(Relaxed),f) }
}

// SAFETY: each atomic owns an integer or boolean value. Transferring the
// storage does not transfer a borrow or access another thread's state.
unsafe impl Send for AtomicBool {}
unsafe impl Send for AtomicUsize {}
unsafe impl Send for AtomicU64 {}
unsafe impl Send for AtomicU32 {}
unsafe impl Send for AtomicU16 {}
unsafe impl Send for AtomicU8 {}

impl crate::panic::RefUnwindSafe for AtomicUsize {}
impl crate::panic::RefUnwindSafe for AtomicU64 {}
impl crate::panic::RefUnwindSafe for AtomicU32 {}
impl crate::panic::RefUnwindSafe for AtomicU16 {}
impl crate::panic::RefUnwindSafe for AtomicU8 {}
impl crate::panic::RefUnwindSafe for AtomicBool {}
impl<T> crate::panic::RefUnwindSafe for AtomicPtr<T> {}

impl crate::fmt::Debug for AtomicUsize {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        crate::fmt::Debug::fmt(&self.load(Relaxed), f)
    }
}
impl crate::fmt::Debug for AtomicU32 {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        crate::fmt::Debug::fmt(&self.load(Relaxed), f)
    }
}

impl crate::default::Default for AtomicUsize { fn default() -> Self { Self::new(0) } }
impl crate::convert::From<usize> for AtomicUsize { fn from(value: usize) -> Self { Self::new(value) } }
impl crate::default::Default for AtomicU32 { fn default() -> Self { Self::new(0) } }
impl crate::convert::From<u32> for AtomicU32 { fn from(value: u32) -> Self { Self::new(value) } }
impl<T> crate::default::Default for AtomicPtr<T> { fn default() -> Self { Self::new(crate::ptr::null_mut()) } }
impl<T> crate::convert::From<*mut T> for AtomicPtr<T> { fn from(value: *mut T) -> Self { Self::new(value) } }
impl<T> crate::fmt::Debug for AtomicPtr<T> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        crate::fmt::Debug::fmt(&self.load(Relaxed), f)
    }
}
impl<T> crate::fmt::Pointer for AtomicPtr<T> {
    fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
        crate::fmt::Pointer::fmt(&self.load(Relaxed), f)
    }
}

/// A fence for the compiler's reordering only. Flux emits a full fence of
/// the same order, which is at least as strong. Relaxed is invalid and panics.
#[inline]
#[track_caller]
pub fn compiler_fence(order: Ordering) {
    match order {
        Relaxed => panic("there is no such thing as a relaxed fence"),
        order => fence(order),
    }
}

/// Signals a spin-wait loop to the processor.
#[deprecated(note = "use hint::spin_loop instead")]
pub fn spin_loop_hint() { crate::hint::spin_loop() }

#[deprecated(note = "the `new` function is now preferred")]
pub const ATOMIC_BOOL_INIT: AtomicBool = AtomicBool::new(false);
#[deprecated(note = "the `new` function is now preferred")]
pub const ATOMIC_USIZE_INIT: AtomicUsize = AtomicUsize::new(0);
#[deprecated(note = "the `new` function is now preferred")]
pub const ATOMIC_ISIZE_INIT: AtomicIsize = AtomicIsize::new(0);
