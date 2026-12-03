use std::alloc::{AllocError, Allocator, Global, Layout, System};
use std::ptr::NonNull;

struct Limited;

// SAFETY: System owns every returned allocation and receives the same layout
// and pointer when the allocation is released.
unsafe impl Allocator for Limited {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if layout.size() > 16 {
            Err(AllocError)
        } else {
            System.allocate(layout)
        }
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: the caller transfers a live allocation made through System.
        unsafe { System.deallocate(ptr, layout) };
    }
}

fn exercise(allocator: &dyn Allocator) {
    let layout = Layout::from_size_align(8, 16).unwrap();
    let larger = Layout::from_size_align(16, 64).unwrap();
    let smaller = Layout::new::<u32>();
    let empty = Layout::from_size_align(0, 128).unwrap();

    let block = allocator.allocate_zeroed(layout).unwrap();
    assert!(block.len() >= 8);
    let ptr = block.cast::<u8>();
    unsafe {
        assert_eq!(ptr.as_ptr().read(), 0);
        ptr.as_ptr().write(42);
        let block = allocator.grow_zeroed(ptr, layout, larger).unwrap();
        let ptr = block.cast::<u8>();
        assert_eq!(ptr.as_ptr() as usize % 64, 0);
        assert_eq!(ptr.as_ptr().read(), 42);
        assert_eq!(ptr.as_ptr().add(12).read(), 0);
        let block = allocator.shrink(ptr, larger, smaller).unwrap();
        let ptr = block.cast::<u8>();
        assert_eq!(ptr.as_ptr().read(), 42);
        let block = allocator.shrink(ptr, smaller, empty).unwrap();
        assert_eq!(block.len(), 0);
        let ptr = block.cast::<u8>();
        assert_eq!(ptr.as_ptr() as usize % 128, 0);
        allocator.deallocate(ptr, empty);
    }
}

fn exercise_reference<A: Allocator>(allocator: A) {
    exercise(&allocator);
}

fn main() {
    exercise(&Global);
    exercise(&System);
    exercise_reference(&mut Limited);

    let allocator = Limited;
    let small = Layout::new::<u8>();
    let large = Layout::new::<[u8; 64]>();
    let ptr = allocator.allocate(small).unwrap().cast::<u8>();
    unsafe {
        ptr.as_ptr().write(7);
        assert_eq!(allocator.grow(ptr, small, large), Err(AllocError));
        assert_eq!(ptr.as_ptr().read(), 7);
        allocator.deallocate(ptr, small);
    }
    println!("{AllocError}");
}
