use std::alloc::{GlobalAlloc, Layout, System};

fn main() {
    let layout = Layout::from_size_align(48, 64).unwrap();
    let resized_layout = Layout::from_size_align(96, 64).unwrap();
    // SAFETY: Both sizes are nonzero. We use the block only within its layout
    // and free it with the layout returned by the last successful allocation.
    unsafe {
        let pointer = System.alloc_zeroed(layout);
        assert!(!pointer.is_null());
        assert_eq!(pointer as usize % layout.align(), 0);
        assert_eq!(*pointer.add(47), 0);
        *pointer.add(47) = 31;

        let resized = System.realloc(pointer, layout, resized_layout.size());
        if resized.is_null() {
            System.dealloc(pointer, layout);
            panic!("could not resize system allocation");
        }
        assert_eq!(resized as usize % resized_layout.align(), 0);
        println!("{}", *resized.add(47));
        System.dealloc(resized, resized_layout);
    }
}
