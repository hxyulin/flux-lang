use std::cell::Cell;
use std::mem::{self, DropGuard};
use std::ptr;

struct Capture<'a>(&'a Cell<bool>);

impl Drop for Capture<'_> {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

const EMPTY: [u32; 0] = unsafe { mem::conjure_zst() };
const RAW: *const [u32] = ptr::slice_from_raw_parts(ptr::null(), 5);
const SIZE: usize = unsafe { mem::size_of_val_raw(RAW) };
const ALIGN: usize = unsafe { mem::align_of_val_raw(RAW) };
const OVERSIZED: *const [u8] = ptr::slice_from_raw_parts(ptr::null(), usize::MAX);
const LENGTH: usize = OVERSIZED.len();

#[repr(C)]
struct Tail<T: ?Sized> {
    header: u64,
    tail: T,
}

trait Object {}
impl Object for u16 {}

static WORD: u16 = 1;
const OBJECT: &dyn Object = &WORD;
const OBJECT_SIZE: usize = mem::size_of_val(OBJECT);
const SIZED_SIZE: usize = unsafe { mem::size_of_val_raw(ptr::null::<u64>()) };
const TAIL: *const Tail<[u32]> = RAW as *const Tail<[u32]>;
const TAIL_SIZE: usize = unsafe { mem::size_of_val_raw(TAIL) };
const TAIL_ALIGN: usize = unsafe { mem::align_of_val_raw(TAIL) };

#[cfg(panic = "unwind")]
fn check_unwind() {
    use std::panic::{AssertUnwindSafe, catch_unwind, set_hook};

    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("dropping the unused cleanup");
        }
    }

    set_hook(Box::new(|_| {}));
    let dropped = Cell::new(false);
    let panic = catch_unwind(AssertUnwindSafe(|| {
        let bomb = PanicOnDrop;
        let guard = DropGuard::new(Capture(&dropped), move |_value| drop(bomb));
        let _ = DropGuard::dismiss(guard);
    }));
    assert!(panic.is_err());
    assert!(dropped.get());
}

#[allow(deprecated)]
fn main() {
    assert_eq!(EMPTY.len(), 0);
    assert_eq!(SIZE, 20);
    assert_eq!(ALIGN, 4);
    assert!(RAW.is_null());
    assert_eq!(LENGTH, usize::MAX);
    assert_eq!(
        (OBJECT_SIZE, SIZED_SIZE, TAIL_SIZE, TAIL_ALIGN),
        (2, 8, 32, 8)
    );
    assert_eq!(mem::min_align_of::<u32>(), 4);
    assert_eq!(mem::min_align_of_val(&1u32), 4);

    let last = Cell::new(0);
    {
        let mut guard = DropGuard::new(5, |value| last.set(value));
        *guard = 42;
        println!("{guard:?}");
        assert_eq!(last.get(), 0);
    }
    assert_eq!(last.get(), 42);

    let dropped = Cell::new(false);
    let captured = Capture(&dropped);
    let guard = DropGuard::new(String::from("kept"), move |_value| {
        drop(captured);
        panic!("dismissed cleanup ran");
    });
    assert_eq!(DropGuard::dismiss(guard), "kept");
    assert!(dropped.get());
    #[cfg(panic = "unwind")]
    check_unwind();
    println!("memory checks passed");
}
