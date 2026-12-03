use std::sync::{Once, OnceLock, mpsc};
use std::thread;

static NUMBER: OnceLock<u32> = OnceLock::new();
static READY: Once = Once::new();

#[cfg(panic = "unwind")]
fn recover_after_panic() {
    use std::panic::{catch_unwind, set_hook};
    use std::sync::LazyLock;

    set_hook(Box::new(|_| {}));
    static POISONED: Once = Once::new();
    assert!(catch_unwind(|| POISONED.call_once(|| panic!("failed"))).is_err());
    assert!(catch_unwind(|| POISONED.wait()).is_err());
    let (start, started) = mpsc::channel();
    let waiting = thread::spawn(move || {
        start.send(()).unwrap();
        POISONED.wait_force();
    });
    started.recv().unwrap();
    POISONED.call_once_force(|state| assert!(state.is_poisoned()));
    waiting.join().unwrap();

    let cell = OnceLock::<u32>::new();
    assert!(catch_unwind(|| cell.get_or_init(|| panic!("failed"))).is_err());
    cell.set(7).unwrap();
    assert_eq!(*cell.wait(), 7);

    let lazy = LazyLock::<()>::new(|| panic!("failed"));
    assert!(catch_unwind(|| LazyLock::force(&lazy)).is_err());
    assert!(LazyLock::get(&lazy).is_none());
    assert!(catch_unwind(|| LazyLock::force(&lazy)).is_err());
}

fn main() {
    let (start, started) = mpsc::channel();
    let waiting = thread::spawn(move || {
        start.send(()).unwrap();
        READY.wait();
        *NUMBER.wait()
    });
    started.recv().unwrap();
    assert!(!READY.is_completed());
    READY.call_once(|| {});
    NUMBER.set(42).unwrap();
    assert_eq!(waiting.join().unwrap(), 42);
    READY.wait_force();

    let once = Once::default();
    println!("{once:?}");
    once.call_once_force(|state| println!("{state:?}"));
    #[cfg(panic = "unwind")]
    recover_after_panic();
}
