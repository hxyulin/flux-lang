use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering::SeqCst},
};

static DROPS: AtomicUsize = AtomicUsize::new(0);

struct Payload(u32);

impl Drop for Payload {
    fn drop(&mut self) {
        DROPS.fetch_add(1, SeqCst);
    }
}

fn main() {
    let first = Rc::new(Payload(5));
    let last = first.clone();
    let weak = Rc::downgrade(&last);
    assert!(Rc::into_inner(first).is_none());
    assert!(weak.upgrade().is_some());
    let value = Rc::into_inner(last).unwrap();
    assert!(weak.upgrade().is_none());
    assert_eq!(value.0, 5);
    assert_eq!(DROPS.load(SeqCst), 0);
    drop(value);

    for index in 0..64 {
        let first = Arc::new(Payload(index));
        let second = first.clone();
        let weak = Arc::downgrade(&first);
        let ready = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let ready = &ready;
            let a = scope.spawn(move || {
                ready.fetch_add(1, SeqCst);
                while ready.load(SeqCst) != 2 {
                    std::hint::spin_loop();
                }
                Arc::into_inner(first)
            });
            let b = scope.spawn(move || {
                ready.fetch_add(1, SeqCst);
                while ready.load(SeqCst) != 2 {
                    std::hint::spin_loop();
                }
                Arc::into_inner(second)
            });
            let value = match (a.join().unwrap(), b.join().unwrap()) {
                (Some(value), None) | (None, Some(value)) => value,
                _ => panic!("one caller must receive the payload"),
            };
            assert_eq!(value.0, index);
            assert!(weak.upgrade().is_none());
            assert_eq!(DROPS.load(SeqCst), index as usize + 1);
            drop(value);
        });
        assert_eq!(DROPS.load(SeqCst), index as usize + 2);
    }
    println!("64 races, {} drops", DROPS.load(SeqCst));
}
