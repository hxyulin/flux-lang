use std::alloc::{GlobalAlloc, Layout, System, alloc, alloc_zeroed, dealloc, realloc};
use std::prelude::rust_2024::global_allocator as select_allocator;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static ZEROED: AtomicUsize = AtomicUsize::new(0);
static DEALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static RESIZES: AtomicUsize = AtomicUsize::new(0);

struct CountingSystem;

// SAFETY: every operation retains the original layout and delegates to System.
unsafe impl GlobalAlloc for CountingSystem {
    unsafe fn alloc(&self, requested: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Relaxed);
        unsafe { System.alloc(requested) }
    }

    unsafe fn alloc_zeroed(&self, requested: Layout) -> *mut u8 {
        ZEROED.fetch_add(1, Relaxed);
        unsafe { System.alloc_zeroed(requested) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, requested: Layout) {
        DEALLOCATIONS.fetch_add(1, Relaxed);
        unsafe { System.dealloc(pointer, requested) };
    }

    unsafe fn realloc(&self, pointer: *mut u8, requested: Layout, size: usize) -> *mut u8 {
        RESIZES.fetch_add(1, Relaxed);
        unsafe { System.realloc(pointer, requested, size) }
    }
}

// Named as a local of a typical allocation function.
#[allow(non_upper_case_globals)]
#[select_allocator]
static layout: CountingSystem = CountingSystem;

fn main() {
    let before = [
        ALLOCATIONS.load(Relaxed),
        ZEROED.load(Relaxed),
        DEALLOCATIONS.load(Relaxed),
        RESIZES.load(Relaxed),
    ];
    let initial = Layout::from_size_align(24, 8).unwrap();
    let expanded = Layout::from_size_align(48, 8).unwrap();
    // SAFETY: each operation uses a matching, nonempty layout and a live pointer.
    unsafe {
        let bytes = alloc(initial);
        assert!(!bytes.is_null());
        bytes.write(42);
        let extra = realloc(bytes, initial, expanded.size());
        assert!(!extra.is_null());
        assert_eq!(*extra, 42);
        dealloc(extra, expanded);
        let cleared = alloc_zeroed(initial);
        assert!(!cleared.is_null());
        assert_eq!(*cleared.add(initial.size() - 1), 0);
        dealloc(cleared, initial);
    }
    assert_eq!(ALLOCATIONS.load(Relaxed), before[0] + 1);
    assert_eq!(ZEROED.load(Relaxed), before[1] + 1);
    assert_eq!(DEALLOCATIONS.load(Relaxed), before[2] + 2);
    assert_eq!(RESIZES.load(Relaxed), before[3] + 1);

    let boxed = Box::new(29u128);
    assert_eq!(**std::hint::black_box(&boxed), 29);
    drop(boxed);
    assert_eq!(ALLOCATIONS.load(Relaxed), before[0] + 2);
    assert_eq!(DEALLOCATIONS.load(Relaxed), before[2] + 3);
    println!("global allocation, zeroing, resizing and release");
}
