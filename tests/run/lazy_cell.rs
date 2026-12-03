use core::cell::{Cell, LazyCell};

fn seven() -> u32 {
    7
}

const SEVEN: LazyCell<u32> = LazyCell::new(seven);

struct DropCounter<'a>(&'a Cell<u32>);

impl Drop for DropCounter<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

fn main() {
    let calls = Cell::new(0);
    let mut value = LazyCell::new(|| {
        calls.set(calls.get() + 1);
        12
    });
    assert!(LazyCell::get(&value).is_none());
    assert!(LazyCell::get_mut(&mut value).is_none());
    println!("{value:?}");
    *LazyCell::force_mut(&mut value) += 1;
    *value += 2;
    assert_eq!(*LazyCell::force(&value), 15);
    assert_eq!(calls.get(), 1);
    println!("{value:?} {}", *SEVEN);

    let default = LazyCell::<u64>::default();
    let initialized = LazyCell::<u64, ()>::from(40);
    println!("{} {:?}", *default, LazyCell::get(&initialized));

    let drops = Cell::new(0);
    let captured = DropCounter(&drops);
    let unused = LazyCell::new(move || drop(captured));
    drop(unused);
    let payload = LazyCell::new(|| DropCounter(&drops));
    let _ = LazyCell::force(&payload);
    drop(payload);
    assert_eq!(drops.get(), 2);
}
