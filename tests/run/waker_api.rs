use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{RawWaker, RawWakerVTable, Waker};
use std::{assert_matches, debug_assert_matches};

static WAKES: AtomicUsize = AtomicUsize::new(0);
static TAG: u8 = 1;
static CALLBACKS: RawWakerVTable = RawWakerVTable::new(clone, wake, wake, drop);

unsafe fn clone(data: *const ()) -> RawWaker {
    RawWaker::new(data, &CALLBACKS)
}

unsafe fn wake(_: *const ()) {
    WAKES.fetch_add(1, Ordering::Relaxed);
}

unsafe fn drop(_: *const ()) {}

// SAFETY: the data is static and the callbacks read only a shared atomic.
const WAKER: Waker = unsafe { Waker::new((&TAG as *const u8).cast(), &CALLBACKS) };

#[cfg(panic = "unwind")]
fn failed_pattern() {
    std::panic::set_hook(Box::new(|_| {}));
    let payload = std::panic::catch_unwind(|| {
        assert_matches!(3, 0..=2, "limit {}", 2);
    })
    .unwrap_err();
    let text = payload.downcast_ref::<String>().unwrap();
    assert_eq!(
        text,
        "assertion `left matches right` failed: limit 2\n  left: 3\n right: 0..=2"
    );
}

fn main() {
    let waker = WAKER;
    let copied = waker.clone();
    assert_eq!(waker.data(), (&TAG as *const u8).cast());
    assert!(std::ptr::eq(waker.vtable(), &CALLBACKS));
    assert!(waker.will_wake(&copied));
    waker.wake_by_ref();
    copied.wake();
    assert_matches!(Some(WAKES.load(Ordering::Relaxed)), Some(n) if n == 2);
    assert_matches!(None::<u8>, |Some(1)| None,);
    let mut debug_evaluations = 0;
    debug_assert_matches!(
        {
            debug_evaluations += 1;
            Some(1)
        },
        Some(1)
    );
    assert_eq!(debug_evaluations, usize::from(cfg!(debug_assertions)));

    assert_eq!(std::any::type_name_of_val(&[1_u8, 2][..]), "[u8]");
    #[cfg(panic = "unwind")]
    failed_pattern();
    println!("{}", WAKES.load(Ordering::Relaxed));
}
