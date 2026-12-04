//! A reader/writer lock whose waiters spin briefly and then sleep, with no
//! fairness guarantee.

use core::cell::UnsafeCell;
use core::default::Default;
use core::marker::{PhantomData, Send, Sync};
use core::ops::{Deref, DerefMut, Drop};
use core::result::Result::{Err, Ok};
use core::sync::atomic::{AtomicU32, AtomicUsize};
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};

use super::{LockResult, PoisonError, futex};

/// The number of readers, or `WRITE` for a writer.
const HOLDERS: u32 = u32::MAX >> 1;
const WRITE: u32 = HOLDERS;
/// Whether threads may be asleep, waiting for the holders to be fewer.
const WAITING: u32 = 1 << 31;

pub struct RwLock<T: ?Sized> {
    state: AtomicU32,
    poisoned: AtomicUsize,
    value: UnsafeCell<T>,
}

// SAFETY: moving the lock transfers ownership of T.
unsafe impl<T: ?Sized + Send> Send for RwLock<T> {}
// SAFETY: the state permits either shared reads or one exclusive writer.
unsafe impl<T: ?Sized + Send + Sync> Sync for RwLock<T> {}

impl<T> RwLock<T> {
    pub const fn new(value: T) -> RwLock<T> {
        RwLock {
            state: AtomicU32::new(0),
            poisoned: AtomicUsize::new(0),
            value: UnsafeCell::new(value),
        }
    }

    pub fn into_inner(self) -> LockResult<T> {
        if self.is_poisoned() {
            Err(PoisonError::new(self.value.into_inner()))
        } else {
            Ok(self.value.into_inner())
        }
    }
}

impl<T: ?Sized> RwLock<T> {
    /// Adds a reader, or `WRITE` for a writer, if the holders allow it.
    fn acquire(&self, holder: u32) -> bool {
        let mut state = self.state.load(Relaxed);
        while (state & HOLDERS) < if holder == WRITE { 1 } else { WRITE - 1 } {
            match self.state.compare_exchange_weak(state, state + holder, Acquire, Relaxed) {
                Ok(_) => return true,
                Err(now) => state = now,
            }
        }
        false
    }

    /// Waits until the holders may be `free`.
    #[cold]
    fn wait(&self, free: impl Fn(u32) -> bool) {
        // Others asleep are worth no spinning: there is a queue.
        let state = futex::spin(&self.state, |state| !free(state & HOLDERS) && state & WAITING == 0);
        if free(state & HOLDERS) {
            return;
        }
        let waiting = state | WAITING;
        if state == waiting || self.state.compare_exchange(state, waiting, Relaxed, Relaxed).is_ok() {
            futex::wait(&self.state, waiting);
        }
    }

    /// Leaves `left` readers in place of the writer.
    fn release_write(&self, left: u32) {
        // Another thread may free the lock once it is released.
        let futex: *const AtomicU32 = &self.state;
        if self.state.swap(left, Release) & WAITING != 0 {
            futex::wake_all(futex);
        }
    }

    fn release_read(&self) {
        let futex: *const AtomicU32 = &self.state;
        // Only a writer waits for readers, and only for the last one. If
        // another reader came in between, it is the last one.
        if self.state.fetch_sub(1, Release) == WAITING | 1
            && self.state.compare_exchange(WAITING, 0, Relaxed, Relaxed).is_ok()
        {
            futex::wake_all(futex);
        }
    }

    pub fn read(&self) -> LockResult<RwLockReadGuard<'_, T>> {
        while !self.acquire(1) {
            self.wait(|holders| holders < WRITE - 1);
        }
        let guard = RwLockReadGuard { lock: self, marker: PhantomData };
        if self.is_poisoned() { Err(PoisonError::new(guard)) } else { Ok(guard) }
    }

    pub fn write(&self) -> LockResult<RwLockWriteGuard<'_, T>> {
        while !self.acquire(WRITE) {
            self.wait(|holders| holders == 0);
        }
        let guard = RwLockWriteGuard {
            lock: self,
            panicking: crate::thread::panicking(),
            marker: PhantomData,
        };
        if self.is_poisoned() { Err(PoisonError::new(guard)) } else { Ok(guard) }
    }

    pub fn is_poisoned(&self) -> bool { self.poisoned.load(Relaxed) != 0 }

    pub fn clear_poison(&self) { self.poisoned.store(0, Relaxed); }

    pub fn get_mut(&mut self) -> LockResult<&mut T> {
        if self.is_poisoned() {
            Err(PoisonError::new(self.value.get_mut()))
        } else {
            Ok(self.value.get_mut())
        }
    }
}

impl<T: Default> Default for RwLock<T> {
    fn default() -> RwLock<T> { RwLock::new(T::default()) }
}

pub struct RwLockReadGuard<'a, T: ?Sized> {
    lock: &'a RwLock<T>,
    marker: PhantomData<*mut ()>,
}

pub struct RwLockWriteGuard<'a, T: ?Sized> {
    lock: &'a RwLock<T>,
    panicking: bool,
    marker: PhantomData<*mut ()>,
}

// SAFETY: sharing either guard exposes only shared access to T.
unsafe impl<T: ?Sized + Sync> Sync for RwLockReadGuard<'_, T> {}
// SAFETY: sharing the write guard cannot mutate T without an exclusive borrow.
unsafe impl<T: ?Sized + Sync> Sync for RwLockWriteGuard<'_, T> {}

impl<T: ?Sized> Deref for RwLockReadGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the live reader count prevents exclusive access.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T: ?Sized> Deref for RwLockWriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: this guard holds the exclusive writer state.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T: ?Sized> DerefMut for RwLockWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this guard holds the writer state and is exclusively borrowed.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<'a, T: ?Sized> RwLockWriteGuard<'a, T> {
    /// Atomically changes exclusive access to shared access.
    pub fn downgrade(guard: Self) -> RwLockReadGuard<'a, T> {
        let lock = guard.lock;
        core::mem::forget(guard);
        // The writer owns the whole state. Publish its writes and leave
        // one reader installed without making the lock available to writers.
        lock.release_write(1);
        RwLockReadGuard { lock, marker: PhantomData }
    }
}

impl<T: ?Sized> Drop for RwLockReadGuard<'_, T> {
    fn drop(&mut self) { self.lock.release_read(); }
}

impl<T: ?Sized> Drop for RwLockWriteGuard<'_, T> {
    fn drop(&mut self) {
        if !self.panicking && crate::thread::panicking() {
            self.lock.poisoned.store(1, Relaxed);
        }
        self.lock.release_write(0);
    }
}

impl<T: ?Sized> core::panic::UnwindSafe for RwLock<T> {}
impl<T: ?Sized> core::panic::RefUnwindSafe for RwLock<T> {}

impl<T: ?Sized> RwLock<T> {
    /// Acquires shared access only if no writer holds the lock.
    pub fn try_read(&self) -> super::TryLockResult<RwLockReadGuard<'_, T>> {
        if !self.acquire(1) {
            return Err(super::TryLockError::WouldBlock);
        }
        let guard = RwLockReadGuard { lock: self, marker: PhantomData };
        if self.is_poisoned() { Err(super::TryLockError::Poisoned(PoisonError::new(guard))) } else { Ok(guard) }
    }
    /// Acquires exclusive access only if no reader or writer holds the lock.
    pub fn try_write(&self) -> super::TryLockResult<RwLockWriteGuard<'_, T>> {
        if !self.acquire(WRITE) {
            return Err(super::TryLockError::WouldBlock);
        }
        let guard = RwLockWriteGuard { lock: self, panicking: crate::thread::panicking(), marker: PhantomData };
        if self.is_poisoned() { Err(super::TryLockError::Poisoned(PoisonError::new(guard))) } else { Ok(guard) }
    }
}
impl<T> From<T> for RwLock<T> {
    fn from(value: T) -> RwLock<T> { RwLock::new(value) }
}
impl<T: ?Sized + core::fmt::Debug> core::fmt::Debug for RwLock<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut debug = f.debug_struct("RwLock");
        match self.try_read() {
            Ok(guard) => { debug.field("data", &&*guard); }
            Err(super::TryLockError::Poisoned(error)) => { debug.field("data", &&**error.get_ref()); }
            Err(super::TryLockError::WouldBlock) => { debug.field("data", &format_args!("<locked>")); }
        }
        debug.field("poisoned", &self.is_poisoned()).finish_non_exhaustive()
    }
}
impl<T: ?Sized + core::fmt::Debug> core::fmt::Debug for RwLockReadGuard<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { core::fmt::Debug::fmt(&**self, f) }
}
impl<T: ?Sized + core::fmt::Debug> core::fmt::Debug for RwLockWriteGuard<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { core::fmt::Debug::fmt(&**self, f) }
}
impl<T: ?Sized + core::fmt::Display> core::fmt::Display for RwLockReadGuard<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { core::fmt::Display::fmt(&**self, f) }
}
impl<T: ?Sized + core::fmt::Display> core::fmt::Display for RwLockWriteGuard<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { core::fmt::Display::fmt(&**self, f) }
}
