//! One-time initialization and blocking waiters.
use super::futex;
use core::cell::Cell;
use core::fmt;
use core::marker::PhantomData;
use core::sync::atomic::AtomicU32;
use core::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};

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

const EMPTY: u32 = 0;
const RUNNING: u32 = 1;
const COMPLETE: u32 = 2;
const POISONED: u32 = 3;
const PHASE_MASK: u32 = 3;
/// Whether threads may be asleep, waiting for another phase.
const WAITING: u32 = 4;

pub(super) struct Initialization {
    state: AtomicU32,
}

impl Initialization {
    pub(super) const fn new() -> Self {
        Self { state: AtomicU32::new(EMPTY) }
    }

    pub(super) const fn completed() -> Self {
        Self { state: AtomicU32::new(COMPLETE) }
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
                RUNNING => {
                    let state = futex::spin(&self.state, |state| state == RUNNING);
                    if state & PHASE_MASK == RUNNING {
                        self.sleep(state);
                    }
                }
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
        loop {
            let state = self.state.load(Acquire);
            match state & PHASE_MASK {
                COMPLETE => return,
                POISONED if !ignore_poison => poisoned(),
                _ => self.sleep(state),
            }
        }
    }

    /// Sleeps until an initializer ends, unless `state` is out of date. May
    /// return early.
    fn sleep(&self, state: u32) {
        let waiting = state | WAITING;
        if state == waiting
            || self.state.compare_exchange(state, waiting, Relaxed, Relaxed).is_ok()
        {
            futex::wait(&self.state, waiting);
        }
    }
}

fn poisoned() -> ! {
    panic!("Once instance has previously been poisoned")
}

struct Publish<'a> {
    once: &'a Initialization,
    phase: u32,
}

impl Drop for Publish<'_> {
    fn drop(&mut self) {
        // Another thread may free the cell once it is initialized.
        let futex: *const AtomicU32 = &self.once.state;
        if self.once.state.swap(self.phase, AcqRel) & WAITING != 0 {
            futex::wake_all(futex);
        }
    }
}
