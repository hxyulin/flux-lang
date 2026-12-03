use crate::fmt;
use crate::mem::ManuallyDrop;
use crate::ops::{Deref, DerefMut, Drop, FnOnce};

/// Runs a closure with the stored value when the guard is dropped.
pub struct DropGuard<T, F: FnOnce(T)> {
    payload: ManuallyDrop<T>,
    cleanup: ManuallyDrop<F>,
}

impl<T, F: FnOnce(T)> DropGuard<T, F> {
    /// Stores a value and the closure that will receive it at drop time.
    #[must_use]
    pub fn new(value: T, cleanup: F) -> Self {
        Self { payload: ManuallyDrop::new(value), cleanup: ManuallyDrop::new(cleanup) }
    }

    /// Returns the stored value and drops the closure without calling it.
    pub fn dismiss(guard: Self) -> T {
        let mut guard = ManuallyDrop::new(guard);
        // SAFETY: the outer wrapper suppresses DropGuard's destructor. Move
        // the value out first so it is dropped if dropping the closure panics.
        let value = unsafe { ManuallyDrop::take(&mut guard.payload) };
        // SAFETY: the guard owns this closure and it is no longer accessible.
        unsafe { ManuallyDrop::drop(&mut guard.cleanup) };
        value
    }
}

impl<T, F: FnOnce(T)> Deref for DropGuard<T, F> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.payload
    }
}

impl<T, F: FnOnce(T)> DerefMut for DropGuard<T, F> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.payload
    }
}

impl<T, F: FnOnce(T)> Drop for DropGuard<T, F> {
    fn drop(&mut self) {
        // SAFETY: this is the destructor and the wrapped fields will not
        // be used or automatically dropped afterwards.
        let value = unsafe { ManuallyDrop::take(&mut self.payload) };
        let cleanup = unsafe { ManuallyDrop::take(&mut self.cleanup) };
        cleanup(value);
    }
}

impl<T: fmt::Debug, F: FnOnce(T)> fmt::Debug for DropGuard<T, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}
