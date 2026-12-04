//! Waiting in the kernel until an atomic changes. Waits may end without a
//! wake, so that callers check the atomic again.

use core::sync::atomic::AtomicU32;
use core::sync::atomic::Ordering::Relaxed;

#[cfg(target_os = "macos")]
mod native {
    unsafe extern "C" {
        fn __ulock_wait(operation: u32, address: *const u32, value: u64, micros: u32) -> i32;
        fn __ulock_wake(operation: u32, address: *const u32, value: u64) -> i32;
    }

    const COMPARE_AND_WAIT: u32 = 1;
    const WAKE_ALL: u32 = 0x100;
    /// Returns an error rather than setting `errno`.
    const NO_ERRNO: u32 = 0x0100_0000;

    pub unsafe fn wait(address: *const u32, expected: u32) {
        unsafe { __ulock_wait(COMPARE_AND_WAIT | NO_ERRNO, address, expected as u64, 0) };
    }

    pub unsafe fn wake(address: *const u32, all: bool) {
        let all = if all { WAKE_ALL } else { 0 };
        unsafe { __ulock_wake(COMPARE_AND_WAIT | NO_ERRNO | all, address, 0) };
    }
}

#[cfg(target_os = "linux")]
mod native {
    unsafe extern "C" {
        fn syscall(number: i64, ...) -> i64;
    }

    #[cfg(target_arch = "x86_64")]
    const FUTEX: i64 = 202;
    #[cfg(target_arch = "aarch64")]
    const FUTEX: i64 = 98;
    /// `FUTEX_WAIT` and `FUTEX_WAKE`, with `FUTEX_PRIVATE_FLAG`.
    const WAIT: i32 = 128;
    const WAKE: i32 = 129;

    pub unsafe fn wait(address: *const u32, expected: u32) {
        unsafe { syscall(FUTEX, address, WAIT, expected, core::ptr::null::<u8>()) };
    }

    pub unsafe fn wake(address: *const u32, all: bool) {
        unsafe { syscall(FUTEX, address, WAKE, if all { i32::MAX } else { 1 }) };
    }
}

/// Blocks while `futex` is `expected`, until it is woken.
pub(super) fn wait(futex: &AtomicU32, expected: u32) {
    // SAFETY: the atomic is valid and aligned as long as it is borrowed.
    unsafe { native::wait(futex.as_ptr(), expected) }
}

/// Wakes a thread that waits for `futex`.
pub(super) fn wake_one(futex: *const AtomicU32) {
    // SAFETY: the kernel only uses the address, and does not access it.
    unsafe { native::wake(futex as *const u32, false) }
}

/// Wakes all threads that wait for `futex`.
pub(super) fn wake_all(futex: *const AtomicU32) {
    // SAFETY: the kernel only uses the address, and does not access it.
    unsafe { native::wake(futex as *const u32, true) }
}

/// Looks at `futex` for about a microsecond while `busy` says that it is
/// not worth waiting in the kernel yet, and returns what it was last.
pub(super) fn spin(futex: &AtomicU32, busy: impl Fn(u32) -> bool) -> u32 {
    let mut tries = 100;
    loop {
        let state = futex.load(Relaxed);
        if tries == 0 || !busy(state) {
            return state;
        }
        core::hint::spin_loop();
        tries -= 1;
    }
}
