//! A boxed pthread mutex and condition variable.
//! The allocation keeps the native objects at a fixed address.

use crate::alloc_crate::boxed::Box;
use crate::time::Duration;
use core::cell::UnsafeCell;

#[repr(C)]
struct Timespec { secs: i64, nanos: i64 }
unsafe extern "C" {
    fn pthread_mutex_init(mutex: *mut u64, attr: *const u8) -> i32;
    fn pthread_mutex_destroy(mutex: *mut u64) -> i32;
    fn pthread_mutex_lock(mutex: *mut u64) -> i32;
    fn pthread_mutex_unlock(mutex: *mut u64) -> i32;
    fn pthread_cond_init(cond: *mut u64, attr: *const u8) -> i32;
    fn pthread_cond_destroy(cond: *mut u64) -> i32;
    fn pthread_cond_wait(cond: *mut u64, mutex: *mut u64) -> i32;
    #[cfg(target_os = "macos")]
    fn pthread_cond_timedwait_relative_np(cond: *mut u64, mutex: *mut u64, time: *const Timespec) -> i32;
    #[cfg(target_os = "linux")]
    fn pthread_cond_clockwait(cond: *mut u64, mutex: *mut u64, clock: i32, time: *const Timespec) -> i32;
    #[cfg(target_os = "linux")]
    fn clock_gettime(clock: i32, time: *mut Timespec) -> i32;
    fn pthread_cond_broadcast(cond: *mut u64) -> i32;
    fn pthread_cond_signal(cond: *mut u64) -> i32;
    fn abort() -> !;
}
fn check(result: i32) {
    if result != 0 {
        // SAFETY: an invalid native synchronization state cannot be
        // recovered by continuing to use it.
        unsafe { abort() }
    }
}
// Darwin mutexes are 64 bytes, glibc's 40 on x86-64 and 48 on AArch64;
// all condition variables are 48 bytes, aligned to eight.
#[cfg(target_os = "macos")]
const MUTEX_WORDS: usize = 8;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const MUTEX_WORDS: usize = 5;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const MUTEX_WORDS: usize = 6;
struct Objects { mutex: UnsafeCell<[u64; MUTEX_WORDS]>, condition: UnsafeCell<[u64; 6]> }
pub(crate) struct Native { objects: Box<Objects> }
// SAFETY: the pthread objects are designed for use from any thread.
unsafe impl Send for Native {}
// SAFETY: every access goes through the pthread functions.
unsafe impl Sync for Native {}
impl Native {
    pub(crate) fn new() -> Native {
        let objects = Box::new(Objects { mutex: UnsafeCell::new([0; MUTEX_WORDS]), condition: UnsafeCell::new([0; 6]) });
        // SAFETY: both pointers name aligned, exclusive storage that
        // does not move after initialization.
        unsafe {
            check(pthread_mutex_init(objects.mutex.get() as *mut u64, core::ptr::null()));
            check(pthread_cond_init(objects.condition.get() as *mut u64, core::ptr::null()));
        }
        Native { objects }
    }
    fn mutex(&self) -> *mut u64 { self.objects.mutex.get() as *mut u64 }
    fn condition(&self) -> *mut u64 { self.objects.condition.get() as *mut u64 }
    /// Holds the native mutex until the returned guard drops.
    pub(crate) fn lock(&self) -> Locked<'_> {
        // SAFETY: the mutex is initialized and lives as long as self.
        unsafe { check(pthread_mutex_lock(self.mutex())) };
        Locked { native: self }
    }
    pub(crate) fn notify_one(&self) {
        // SAFETY: the condition is initialized and lives as long as self.
        unsafe { check(pthread_cond_signal(self.condition())) };
    }
    pub(crate) fn notify_all(&self) {
        // SAFETY: the condition is initialized and lives as long as self.
        unsafe { check(pthread_cond_broadcast(self.condition())) };
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        // SAFETY: exclusive ownership proves no thread waits or holds the lock.
        unsafe {
            check(pthread_cond_destroy(self.condition()));
            check(pthread_mutex_destroy(self.mutex()));
        }
    }
}
pub(crate) struct Locked<'a> { native: &'a Native }
impl Locked<'_> {
    /// Releases the mutex while waiting; returns false after a timeout.
    /// Wakeups may be spurious.
    pub(crate) fn wait(&mut self, timeout: Option<Duration>) -> bool {
        let native = self.native;
        // SAFETY: this guard holds the mutex, which the wait releases
        // and reacquires before returning.
        unsafe {
            let Some(time) = timeout else {
                check(pthread_cond_wait(native.condition(), native.mutex()));
                return true;
            };
            let relative = Timespec { secs: core::cmp::min(time.as_secs(), 86_400) as i64, nanos: time.subsec_nanos() as i64 };
            #[cfg(target_os = "macos")]
            let result = pthread_cond_timedwait_relative_np(native.condition(), native.mutex(), &relative);
            #[cfg(target_os = "linux")]
            let result = {
                let mut now = Timespec { secs: 0, nanos: 0 };
                check(clock_gettime(1, &mut now)); // CLOCK_MONOTONIC.
                let nanos = now.nanos + relative.nanos;
                let deadline = Timespec { secs: now.secs + relative.secs + nanos / 1_000_000_000, nanos: nanos % 1_000_000_000 };
                pthread_cond_clockwait(native.condition(), native.mutex(), 1, &deadline)
            };
            #[cfg(target_os = "macos")]
            let timed_out = 60;
            #[cfg(target_os = "linux")]
            let timed_out = 110;
            if result == timed_out { return false; }
            check(result);
            true
        }
    }
}
impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: this guard owns one successful acquisition.
        unsafe { check(pthread_mutex_unlock(self.native.mutex())) };
    }
}
