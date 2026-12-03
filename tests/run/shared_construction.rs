use std::rc::{Rc, Weak as RcWeak};
use std::sync::{Arc, Weak as ArcWeak};

#[repr(align(64))]
struct Aligned(u32);

struct LocalCycle(RcWeak<LocalCycle>);
struct SharedCycle(ArcWeak<SharedCycle>);

#[cfg(panic = "unwind")]
fn shared_cleanup() {
    use std::cell::RefCell;
    use std::panic::{self, AssertUnwindSafe};
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    static DROPS: AtomicUsize = AtomicUsize::new(0);
    struct Owner(u32);
    impl Drop for Owner {
        fn drop(&mut self) {
            DROPS.fetch_add(self.0 as usize, Relaxed);
        }
    }

    let hook = panic::take_hook();
    panic::set_hook(Box::new(|_| {}));
    let saved = RefCell::new(None);
    assert!(
        panic::catch_unwind(AssertUnwindSafe(|| {
            Arc::<Owner>::new_cyclic(|weak| {
                *saved.borrow_mut() = Some(weak.clone());
                panic!("initializer failed")
            })
        }))
        .is_err()
    );
    let weak = saved.into_inner().unwrap();
    assert!(weak.upgrade().is_none());
    assert_eq!(DROPS.load(Relaxed), 0);
    drop(weak);
    assert!(
        panic::catch_unwind(|| {
            Arc::map::<u32>(Arc::new(Owner(1)), |_| panic!("mapping failed"))
        })
        .is_err()
    );
    assert_eq!(DROPS.load(Relaxed), 1);
    panic::set_hook(hook);
}

fn main() {
    let mut local = Rc::<Aligned>::new_uninit();
    Rc::get_mut(&mut local).unwrap().write(Aligned(11));
    let local = unsafe { local.assume_init() };
    assert_eq!(Rc::as_ptr(&local).addr() % 64, 0);
    assert_eq!(local.0, 11);
    let mut shared = Arc::<Aligned>::new_uninit();
    Arc::get_mut(&mut shared).unwrap().write(Aligned(12));
    let shared = unsafe { shared.assume_init() };
    assert_eq!(Arc::as_ptr(&shared).addr() % 64, 0);
    assert_eq!(shared.0, 12);
    assert_eq!(*unsafe { Rc::<u64>::new_zeroed().assume_init() }, 0);
    assert_eq!(*unsafe { Arc::<u64>::new_zeroed().assume_init() }, 0);

    let mut local = Rc::<[u32]>::new_uninit_slice(3);
    for (index, element) in Rc::get_mut(&mut local).unwrap().iter_mut().enumerate() {
        element.write(index as u32 + 1);
    }
    let local = unsafe { local.assume_init() };
    assert_eq!(&*local, &[1, 2, 3]);
    let mut shared = Arc::<[u32]>::new_uninit_slice(3);
    for (index, element) in Arc::get_mut(&mut shared).unwrap().iter_mut().enumerate() {
        element.write(index as u32 + 4);
    }
    let shared = unsafe { shared.assume_init() };
    assert_eq!(&*shared, &[4, 5, 6]);
    assert_eq!(
        &*unsafe { Rc::<[u8]>::new_zeroed_slice(4).assume_init() },
        &[0; 4]
    );
    assert_eq!(
        &*unsafe { Arc::<[u8]>::new_zeroed_slice(4).assume_init() },
        &[0; 4]
    );
    assert!(unsafe { Arc::<[Aligned]>::new_uninit_slice(0).assume_init() }.is_empty());
    assert_eq!(
        unsafe { Rc::<[()]>::new_zeroed_slice(7).assume_init() }.len(),
        7
    );

    let local = Rc::new_cyclic(|weak| {
        assert!(weak.upgrade().is_none());
        LocalCycle(weak.clone())
    });
    assert!(Rc::ptr_eq(&local, &local.0.upgrade().unwrap()));
    let shared_cycle = Arc::new_cyclic(|weak| {
        assert!(weak.upgrade().is_none());
        SharedCycle(weak.clone())
    });
    assert!(Arc::ptr_eq(
        &shared_cycle,
        &shared_cycle.0.upgrade().unwrap()
    ));

    let address = Arc::as_ptr(&shared) as *const u32;
    let raw = Arc::downgrade(&shared).into_raw();
    let weak = unsafe { ArcWeak::<[u32]>::from_raw(raw) };
    assert_eq!(weak.weak_count(), 1);
    let upgraded = weak.upgrade().unwrap();
    assert_eq!(Arc::as_ptr(&upgraded) as *const u32, address);
    drop(upgraded);
    drop(shared);
    assert_eq!(weak.weak_count(), 0);
    assert!(weak.upgrade().is_none());
    let empty = ArcWeak::<u32>::new();
    let roundtrip = unsafe { ArcWeak::from_raw(empty.clone().into_raw()) };
    assert!(ArcWeak::ptr_eq(&empty, &roundtrip));

    let local = Rc::new(41u32);
    let address = Rc::as_ptr(&local).addr();
    let mapped = Rc::map(local, |value| *value as i32 + 1);
    assert_eq!(Rc::as_ptr(&mapped).addr(), address);
    assert_eq!(*mapped, 42);
    let shared = Arc::new(42u32);
    let address = Arc::as_ptr(&shared).addr();
    let mapped = Arc::map(shared, |value| *value as i32 - 1);
    assert_eq!(Arc::as_ptr(&mapped).addr(), address);
    assert_eq!(*mapped, 41);
    let weak = Arc::downgrade(&mapped);
    let remapped = Arc::map(mapped, |value| *value + 1);
    assert_ne!(Arc::as_ptr(&remapped).addr(), address);
    assert!(weak.upgrade().is_none());
    assert_eq!(*remapped, 42);
    #[cfg(panic = "unwind")]
    shared_cleanup();
    println!("shared allocation initialized, mapped, and reclaimed");
}
