//! A lazily initialized value with permanent poisoning on initializer panic.

use core::cell::UnsafeCell;
use core::default::Default;
use core::fmt;
use core::marker::{Send, Sync};
use core::mem::ManuallyDrop;
use core::ops::{Deref, DerefMut, FnOnce};
use core::option::Option::{self, None, Some};

use super::OnceLock;

pub struct LazyLock<T, F = fn() -> T> {
    value: OnceLock<T>,
    init: UnsafeCell<ManuallyDrop<Option<F>>>,
}

// SAFETY: OnceLock serializes initialization and publishes the payload. Only
// the winning thread touches F, and moving F to that thread requires Send.
unsafe impl<T: Send + Sync, F: Send> Sync for LazyLock<T, F> {}

impl<T, F: FnOnce() -> T> LazyLock<T, F> {
    pub const fn new(f: F) -> LazyLock<T, F> {
        LazyLock {
            value: OnceLock::new(),
            init: UnsafeCell::new(ManuallyDrop::new(Some(f))),
        }
    }

    pub fn force(this: &LazyLock<T, F>) -> &T {
        this.value.get_or_init(|| {
            // SAFETY: only the OnceLock initializer accesses this cell. Taking
            // F before calling it leaves None if it unwinds, poisoning retries.
            let f = unsafe { (*this.init.get()).take() }
                .expect("LazyLock instance has previously been poisoned");
            f()
        })
    }

    /// Initializes the value if needed and returns an exclusive reference.
    pub fn force_mut(this: &mut Self) -> &mut T {
        let _ = LazyLock::force(this);
        this.value.get_mut().unwrap()
    }
}

impl<T, F> LazyLock<T, F> {
    /// Returns the value if it has been initialized.
    pub fn get(this: &Self) -> Option<&T> {
        this.value.get()
    }

    /// Returns the value through an exclusive borrow if it has been initialized.
    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        this.value.get_mut()
    }
}

impl<T, F: FnOnce() -> T> Deref for LazyLock<T, F> {
    type Target = T;

    fn deref(&self) -> &T {
        LazyLock::force(self)
    }
}

impl<T, F: FnOnce() -> T> DerefMut for LazyLock<T, F> {
    fn deref_mut(&mut self) -> &mut T {
        LazyLock::force_mut(self)
    }
}

impl<T: Default> Default for LazyLock<T> {
    fn default() -> LazyLock<T> {
        LazyLock::new(T::default)
    }
}

impl<T, F> From<T> for LazyLock<T, F> {
    fn from(value: T) -> Self {
        Self {
            value: OnceLock::from(value),
            init: UnsafeCell::new(ManuallyDrop::new(None)),
        }
    }
}

impl<T, F> Drop for LazyLock<T, F> {
    fn drop(&mut self) {
        // SAFETY: An unused initializer is still owned here. A successful
        // initialization or an unwind consumed it and left None.
        unsafe { ManuallyDrop::drop(self.init.get_mut()) }
    }
}

impl<T: fmt::Debug, F> fmt::Debug for LazyLock<T, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut tuple = f.debug_tuple("LazyLock");
        match LazyLock::get(self) {
            Some(value) => { tuple.field(value); }
            None => { tuple.field(&format_args!("<uninit>")); }
        }
        tuple.finish()
    }
}

impl<T: core::panic::UnwindSafe, F: core::panic::UnwindSafe> core::panic::UnwindSafe for LazyLock<T, F> {}
impl<T: core::panic::UnwindSafe + core::panic::RefUnwindSafe, F: core::panic::UnwindSafe> core::panic::RefUnwindSafe for LazyLock<T, F> {}
