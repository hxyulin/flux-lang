//! Hints to the compiler.

/// Returns `dummy`, which the optimizer must assume is used in any way.
#[inline]
pub const fn black_box<T>(dummy: T) -> T {
    __black_box(dummy)
}

#[rustc_intrinsic]
const fn __black_box<T>(dummy: T) -> T {
    dummy
}

/// Marks a short busy-wait iteration.
///
/// Use atomics to synchronize with the thread whose work is being awaited.
#[inline]
pub fn spin_loop() {
    __spin_loop();
}

#[rustc_intrinsic]
fn __spin_loop() {}

/// Marks a path that cannot be reached by a valid execution.
///
/// # Safety
/// Reaching this function is undefined behavior.
#[rustc_intrinsic]
pub const unsafe fn unreachable_unchecked() -> ! {
    loop {}
}

/// Marks an unlikely path.
#[cold]
pub const fn cold_path() {}

/// Selects a value without promising which condition is more likely.
pub fn select_unpredictable<T>(condition: bool, if_true: T, if_false: T) -> T {
    if condition { if_true } else { if_false }
}

/// # Safety
/// condition must be true whenever this function is called.
pub const unsafe fn assert_unchecked(condition:bool){
 if !condition{
  // SAFETY: the caller guarantees this branch is unreachable.
  unsafe{unreachable_unchecked()}
 }
}
