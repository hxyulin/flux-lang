//! A once-initialized cell for sized payloads.

use core::cell::UnsafeCell;
use core::cmp::{Eq, PartialEq};
use core::default::Default;
use core::marker::{Send, Sync};
use core::ops::FnOnce;
use core::option::Option::{self, None, Some};

use super::once::Initialization;

/// A value initialized by at most one caller at a time.
///
/// `get` never waits. `get_or_init` waits while another caller initializes;
/// reentrant initialization of the same cell deadlocks. If an initializer
/// unwinds, the reset guard leaves the cell empty so another caller can retry.
pub struct OnceLock<T> {
    state: Initialization,
    value: UnsafeCell<core::mem::ManuallyDrop<Option<T>>>,
    ownership: core::marker::PhantomData<T>,
}

// SAFETY: moving the cell transfers ownership of T; shared initialization
// publishes T with release/acquire, and all later payload accesses are shared.
unsafe impl<T: Send> Send for OnceLock<T> {}
// SAFETY: any thread may initialize (requiring Send), and all threads can
// subsequently borrow the published payload (requiring Sync).
unsafe impl<T: Send + Sync> Sync for OnceLock<T> {}

impl<T> OnceLock<T> {
    /// Constructs an empty cell, including in a static initializer.
    pub const fn new() -> OnceLock<T> {
        OnceLock {
            state: Initialization::new(),
            value: UnsafeCell::new(core::mem::ManuallyDrop::new(None)),
            ownership: core::marker::PhantomData,
        }
    }

    /// Returns None when empty or initializing, without waiting.
    pub fn get(&self) -> Option<&T> {
        if self.state.is_completed() {
            // SAFETY: ready was release-published after the only write. The
            // shared borrow prevents destruction while this reference lives.
            unsafe { (*self.value.get()).as_ref() }
        } else {
            None
        }
    }

    /// Blocks until an initializer publishes the value.
    pub fn wait(&self) -> &T {
        self.state.wait(true);
        self.get().unwrap()
    }

    /// Publishes value, or returns it when another initializer won. This
    /// waits for an initializer already in progress, like get_or_init.
    pub fn set(&self, value: T) -> Result<(), T> {
        let mut value = Some(value);
        self.get_or_init(|| value.take().unwrap());
        match value { None => Ok(()), Some(value) => Err(value) }
    }

    /// Returns the published value, running f only if this caller wins.
    pub fn get_or_init<F: FnOnce() -> T>(&self, f: F) -> &T {
        self.state.call(true, |_| {
            let value = f();
            // SAFETY: the running initializer has exclusive write access.
            // The state publishes the value after this closure returns.
            unsafe {
                **self.value.get() = Some(value);
            }
        });
        self.get().unwrap()
    }

    /// Returns mutable access to the value through an exclusive borrow.
    pub fn get_mut(&mut self) -> Option<&mut T> {
        self.value.get_mut().as_mut()
    }

    /// Removes the value through an exclusive borrow, leaving an empty cell.
    pub fn take(&mut self) -> Option<T> {
        self.state.clear();
        self.value.get_mut().take()
    }

    /// Consumes the cell, returning its value.
    pub fn into_inner(mut self) -> Option<T> {
        self.take()
    }
}

impl<T> From<T> for OnceLock<T> {
    fn from(value: T) -> Self {
        OnceLock {
            state: Initialization::completed(),
            value: UnsafeCell::new(core::mem::ManuallyDrop::new(Some(value))),
            ownership: core::marker::PhantomData,
        }
    }
}

// SAFETY: The destructor only drops the owned payload in place. Ownership
// remains visible to the drop checker through PhantomData.
unsafe impl<#[may_dangle] T> Drop for OnceLock<T> {
    fn drop(&mut self) {
        // SAFETY: This is the storage's sole destructor, under exclusive access.
        unsafe { core::mem::ManuallyDrop::drop(self.value.get_mut()) }
    }
}

impl<T: core::clone::Clone> core::clone::Clone for OnceLock<T> {
    fn clone(&self) -> OnceLock<T> {
        let cell = OnceLock::new();
        if let Some(value) = self.get() {
            let _ = cell.set(value.clone());
        }
        cell
    }
}

impl<T: PartialEq> PartialEq for OnceLock<T> {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl<T: Eq> Eq for OnceLock<T> {}

impl<T> Default for OnceLock<T> {
    fn default() -> OnceLock<T> {
        OnceLock::new()
    }
}

impl<T: core::fmt::Debug> core::fmt::Debug for OnceLock<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut tuple = f.debug_tuple("OnceLock");
        match self.get() {
            Some(value) => { tuple.field(value); }
            None => { tuple.field(&format_args!("<uninit>")); }
        }
        tuple.finish()
    }
}

impl<T: core::panic::UnwindSafe> core::panic::UnwindSafe for OnceLock<T> {}
impl<T: core::panic::UnwindSafe + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for OnceLock<T> {}
