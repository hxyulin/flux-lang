//! One-time initialization and blocking waiters.
use super::{OnceLock, native::Native};
use core::cell::Cell;
use core::fmt;
use core::marker::PhantomData;
use core::sync::atomic::AtomicUsize;
use core::sync::atomic::Ordering::{AcqRel, Acquire};

pub struct Once {
    state: Initialization,
}

pub struct OnceState {
    poisoned: bool,
    state: PhantomData<Cell<PlatformState>>,
}

#[cfg(target_os = "macos")]
type PlatformState = *mut ();
#[cfg(not(target_os = "macos"))]
type PlatformState = usize;

impl OnceState {
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }
}

impl Once {
    pub const fn new() -> Self {
        Self { state: Initialization::new() }
    }
    pub fn is_completed(&self) -> bool {
        self.state.is_completed()
    }
    pub fn call_once<F: FnOnce()>(&self, f: F) {
        self.state.call(false, |_| f());
    }
    pub fn call_once_force<F: FnOnce(&OnceState)>(&self, f: F) {
        self.state.call(true, |poisoned| f(&OnceState { poisoned, state: PhantomData }));
    }

    /// Blocks until initialization succeeds, or panics if it has failed.
    pub fn wait(&self) {
        self.state.wait(false);
    }

    /// Blocks until initialization succeeds, including after poisoning.
    pub fn wait_force(&self) {
        self.state.wait(true);
    }
}

impl Default for Once {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Once {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Once").finish_non_exhaustive()
    }
}

impl fmt::Debug for OnceState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OnceState").field("poisoned", &self.is_poisoned()).finish()
    }
}

/// A Once in its initial state.
#[deprecated(note = "the `Once::new()` function is now preferred")]
pub const ONCE_INIT: Once = Once::new();

const EMPTY: usize = 0;
const RUNNING: usize = 1;
const COMPLETE: usize = 2;
const POISONED: usize = 3;
const PHASE_MASK: usize = 3;
const WAITING: usize = 4;

// Most cells never have a blocking waiter. Share one condition variable so
// they need no extra storage and uncontended initialization doesn't allocate.
static WAITERS: OnceLock<Native> = OnceLock::new();

pub(super) struct Initialization {
    state: AtomicUsize,
}

impl Initialization {
    pub(super) const fn new() -> Self {
        Self { state: AtomicUsize::new(EMPTY) }
    }

    pub(super) const fn completed() -> Self {
        Self { state: AtomicUsize::new(COMPLETE) }
    }

    pub(super) fn is_completed(&self) -> bool {
        self.state.load(Acquire) & PHASE_MASK == COMPLETE
    }

    pub(super) fn clear(&mut self) {
        *self.state.get_mut() = EMPTY;
    }

    pub(super) fn call<F: FnOnce(bool)>(&self, ignore_poison: bool, f: F) {
        loop {
            let state = self.state.load(Acquire);
            let phase = state & PHASE_MASK;
            match phase {
                COMPLETE => return,
                POISONED if !ignore_poison => poisoned(),
                RUNNING => core::hint::spin_loop(),
                _ => {
                    let running = RUNNING | (state & WAITING);
                    if self.state.compare_exchange(state, running, Acquire, Acquire).is_ok() {
                        let mut publish = Publish { once: self, phase: POISONED };
                        f(phase == POISONED);
                        publish.phase = COMPLETE;
                        return;
                    }
                }
            }
        }
    }

    pub(super) fn wait(&self, ignore_poison: bool) {
        if self.is_completed() {
            return;
        }
        let pool = WAITERS.get_or_init(Native::new);
        let mut locked = pool.lock();
        loop {
            // Publish registration while holding the same mutex the notifier
            // takes. The old state also covers a publication before registration.
            match self.state.fetch_or(WAITING, AcqRel) & PHASE_MASK {
                COMPLETE => return,
                POISONED if !ignore_poison => {
                    drop(locked);
                    poisoned();
                }
                _ => {
                    locked.wait(None);
                }
            }
        }
    }
}

fn poisoned() -> ! {
    panic!("Once instance has previously been poisoned")
}

struct Publish<'a> {
    once: &'a Initialization,
    phase: usize,
}

impl Drop for Publish<'_> {
    fn drop(&mut self) {
        if self.once.state.swap(self.phase, AcqRel) & WAITING != 0 {
            let pool = WAITERS.get().unwrap();
            let _locked = pool.lock();
            pool.notify_all();
        }
    }
}
