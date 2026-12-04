//! A mutex whose waiters spin briefly and then sleep. Recursive locking
//! deadlocks; scheduling is not fair.

use core::cell::UnsafeCell;
use core::default::Default;
use core::marker::{PhantomData, Send, Sync};
use core::ops::{Deref, DerefMut, Drop};
use core::result::Result::{Err, Ok};
use core::sync::atomic::{AtomicU32, AtomicUsize};
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};

use super::{LockResult, PoisonError, futex, native};

const UNLOCKED: u32 = 0;
const LOCKED: u32 = 1;
/// Locked, and threads may be asleep waiting for it.
const CONTENDED: u32 = 2;

pub struct Mutex<T: ?Sized> {
    locked: AtomicU32,
    poisoned: AtomicUsize,
    value: UnsafeCell<T>,
}

// SAFETY: moving the mutex transfers ownership of T.
unsafe impl<T: ?Sized + Send> Send for Mutex<T> {}
// SAFETY: the atomic lock allows only one thread to access T at a time.
unsafe impl<T: ?Sized + Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Mutex<T> {
        Mutex {
            locked: AtomicU32::new(UNLOCKED),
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

impl<T: ?Sized> Mutex<T> {
    /// Locks it unless it is locked.
    fn acquire(&self) -> bool {
        self.locked.compare_exchange(UNLOCKED, LOCKED, Acquire, Relaxed).is_ok()
    }

    /// Waits until it has locked it.
    #[cold]
    fn acquire_contended(&self) {
        // Others asleep are worth no spinning: there is a queue.
        if futex::spin(&self.locked, |state| state == LOCKED) == UNLOCKED && self.acquire() {
            return;
        }
        // Having slept, this cannot tell whether others still do.
        while self.locked.swap(CONTENDED, Acquire) != UNLOCKED {
            futex::wait(&self.locked, CONTENDED);
            futex::spin(&self.locked, |state| state == LOCKED);
        }
    }

    fn release(&self) {
        // Another thread may free the mutex once it is unlocked.
        let futex: *const AtomicU32 = &self.locked;
        if self.locked.swap(UNLOCKED, Release) == CONTENDED {
            futex::wake_one(futex);
        }
    }

    pub fn lock(&self) -> LockResult<MutexGuard<'_, T>> {
        if !self.acquire() {
            self.acquire_contended();
        }
        let guard = MutexGuard {
            lock: self,
            panicking: crate::thread::panicking(),
            marker: PhantomData,
        };
        if self.is_poisoned() { Err(PoisonError::new(guard)) } else { Ok(guard) }
    }

    pub fn is_poisoned(&self) -> bool {
        self.poisoned.load(Relaxed) != 0
    }

    pub fn clear_poison(&self) {
        self.poisoned.store(0, Relaxed);
    }

    pub fn get_mut(&mut self) -> LockResult<&mut T> {
        if self.is_poisoned() {
            Err(PoisonError::new(self.value.get_mut()))
        } else {
            Ok(self.value.get_mut())
        }
    }
}

impl<T: Default> Default for Mutex<T> {
    fn default() -> Mutex<T> { Mutex::new(T::default()) }
}

impl<T: ?Sized + core::fmt::Debug> core::fmt::Debug for Mutex<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut debug = f.debug_struct("Mutex");
        if self.acquire() {
            let guard = MutexGuard {
                lock: self,
                panicking: crate::thread::panicking(),
                marker: PhantomData,
            };
            debug.field("data", &&*guard);
        } else {
            debug.field("data", &"<locked>");
        }
        debug.field("poisoned", &self.is_poisoned()).finish_non_exhaustive()
    }
}

pub struct MutexGuard<'a, T: ?Sized> {
    lock: &'a Mutex<T>,
    panicking: bool,
    // Native lock guards must not move to another thread.
    marker: PhantomData<*mut ()>,
}

// SAFETY: sharing the guard exposes only shared access to T.
unsafe impl<T: ?Sized + Sync> Sync for MutexGuard<'_, T> {}

impl<T: ?Sized> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard owns the lock until its destructor releases it.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T: ?Sized> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard owns the lock and is exclusively borrowed.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T: ?Sized> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        if !self.panicking && crate::thread::panicking() {
            self.lock.poisoned.store(1, Relaxed);
        }
        self.lock.release();
    }
}

impl<T: ?Sized> core::panic::UnwindSafe for Mutex<T> {}
impl<T: ?Sized> core::panic::RefUnwindSafe for Mutex<T> {}

impl<T: ?Sized> Mutex<T> {
    /// Acquires the lock only if no other guard holds it.
    pub fn try_lock(&self) -> super::TryLockResult<MutexGuard<'_, T>> {
        if !self.acquire() {
            return Err(super::TryLockError::WouldBlock);
        }
        let guard = MutexGuard { lock: self, panicking: crate::thread::panicking(), marker: PhantomData };
        if self.is_poisoned() { Err(super::TryLockError::Poisoned(PoisonError::new(guard))) } else { Ok(guard) }
    }
}
impl<T> From<T> for Mutex<T> {
    fn from(value: T) -> Mutex<T> { Mutex::new(value) }
}
impl<T: ?Sized + core::fmt::Debug> core::fmt::Debug for MutexGuard<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { core::fmt::Debug::fmt(&**self, f) }
}
impl<T: ?Sized + core::fmt::Display> core::fmt::Display for MutexGuard<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { core::fmt::Display::fmt(&**self, f) }
}

/// Whether a timed condition-variable wait returned because time ran out.
#[derive(Debug, PartialEq, Eq, Copy, Clone)]
pub struct WaitTimeoutResult(bool);
impl WaitTimeoutResult {
    pub fn timed_out(&self) -> bool { self.0 }
}

/// Blocks threads until another thread notifies it. Waits may wake
/// spuriously, as std's may.
pub struct Condvar {
    // Created on first use, so that new can be const.
    native: crate::sync::OnceLock<native::Native>,
    generation: core::cell::UnsafeCell<u64>,
}
// SAFETY: generation is accessed only while the native mutex is held.
unsafe impl Send for Condvar {}
// SAFETY: generation is accessed only while the native mutex is held.
unsafe impl Sync for Condvar {}

impl core::panic::RefUnwindSafe for Condvar {}

impl Condvar {
    pub const fn new() -> Condvar {
        Condvar { native: crate::sync::OnceLock::new(), generation: core::cell::UnsafeCell::new(0) }
    }
    fn native(&self) -> &native::Native { self.native.get_or_init(native::Native::new) }
    // Releases the guard's lock and waits for a notification after it.
    // Taking the native lock before releasing the user's lock means a
    // notifier that acquires the user's lock afterwards cannot be missed.
    fn wait_inner<'a, T: ?Sized>(&self, guard: MutexGuard<'a, T>, timeout: Option<crate::time::Duration>) -> (LockResult<MutexGuard<'a, T>>, bool) {
        let mutex = guard.lock;
        let native = self.native();
        let mut locked = native.lock();
        // SAFETY: the native mutex is held.
        let generation = unsafe { *self.generation.get() };
        drop(guard);
        let mut notified = true;
        // SAFETY: the native mutex is held whenever generation is read.
        if unsafe { *self.generation.get() } == generation {
            notified = locked.wait(timeout);
        }
        drop(locked);
        (mutex.lock(), notified)
    }
    pub fn wait<'a, T: ?Sized>(&self, guard: MutexGuard<'a, T>) -> LockResult<MutexGuard<'a, T>> {
        self.wait_inner(guard, None).0
    }
    pub fn wait_while<'a, T, F: FnMut(&mut T) -> bool>(&self, mut guard: MutexGuard<'a, T>, mut condition: F) -> LockResult<MutexGuard<'a, T>> {
        while condition(&mut *guard) {
            guard = self.wait(guard)?;
        }
        Ok(guard)
    }
    pub fn wait_timeout<'a, T: ?Sized>(&self, guard: MutexGuard<'a, T>, duration: crate::time::Duration) -> LockResult<(MutexGuard<'a, T>, WaitTimeoutResult)> {
        let (result, notified) = self.wait_inner(guard, Some(duration));
        match result {
            Ok(guard) => Ok((guard, WaitTimeoutResult(!notified))),
            Err(error) => Err(PoisonError::new((error.into_inner(), WaitTimeoutResult(!notified)))),
        }
    }
    #[deprecated(note = "replaced by `std::sync::Condvar::wait_timeout`")]
    pub fn wait_timeout_ms<'a, T: ?Sized>(&self, guard: MutexGuard<'a, T>, ms: u32) -> LockResult<(MutexGuard<'a, T>, bool)> {
        match self.wait_timeout(guard, crate::time::Duration::from_millis(ms as u64)) {
            Ok((guard, result)) => Ok((guard, !result.timed_out())),
            Err(error) => { let (guard, result) = error.into_inner(); Err(PoisonError::new((guard, !result.timed_out()))) }
        }
    }
    pub fn wait_timeout_while<'a, T, F: FnMut(&mut T) -> bool>(&self, mut guard: MutexGuard<'a, T>, duration: crate::time::Duration, mut condition: F) -> LockResult<(MutexGuard<'a, T>, WaitTimeoutResult)> {
        let start = crate::time::Instant::now();
        loop {
            if !condition(&mut *guard) { return Ok((guard, WaitTimeoutResult(false))); }
            let timeout = match duration.checked_sub(start.elapsed()) {
                Some(timeout) => timeout,
                None => return Ok((guard, WaitTimeoutResult(true))),
            };
            guard = self.wait_timeout(guard, timeout)?.0;
        }
    }
    pub fn notify_one(&self) {
        let native = self.native();
        let locked = native.lock();
        // SAFETY: the native mutex is held.
        unsafe { *self.generation.get() += 1 };
        native.notify_one();
        drop(locked);
    }
    pub fn notify_all(&self) {
        let native = self.native();
        let locked = native.lock();
        // SAFETY: the native mutex is held.
        unsafe { *self.generation.get() += 1 };
        native.notify_all();
        drop(locked);
    }
}
impl Default for Condvar {
    fn default() -> Condvar { Condvar::new() }
}
impl core::fmt::Debug for Condvar {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { f.debug_struct("Condvar").finish_non_exhaustive() }
}
