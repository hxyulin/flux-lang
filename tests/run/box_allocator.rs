use std::alloc::{AllocError, Allocator, Global, Layout};
use std::cell::Cell;
use std::ptr::NonNull;

struct RecordingAllocator<'a> {
    live: &'a Cell<usize>,
    released: &'a Cell<usize>,
    tag: u64,
}

impl Drop for RecordingAllocator<'_> {
    fn drop(&mut self) {
        self.released.set(self.released.get() + 1);
    }
}

// SAFETY: memory operations and alignment are delegated to Global. The
// counters only observe live nonempty allocations.
unsafe impl Allocator for RecordingAllocator<'_> {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let block = Global.allocate(layout)?;
        if layout.size() != 0 {
            self.live.set(self.live.get() + 1);
        }
        Ok(block)
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
        if layout.size() != 0 {
            self.live.set(self.live.get() - 1);
        }
        // SAFETY: the caller supplies a block allocated by Global.
        unsafe { Global.deallocate(pointer, layout) };
    }
}

trait Number {
    fn number(&self) -> i32;
}

trait Double: Number {
    fn double(&self) -> i32;
}

impl Number for i32 {
    fn number(&self) -> i32 {
        *self
    }
}

impl Double for i32 {
    fn double(&self) -> i32 {
        2 * self
    }
}

fn main() {
    let live = Cell::new(0);
    let released = Cell::new(0);
    let allocator = || RecordingAllocator { live: &live, released: &released, tag: 0x1234 };

    let mut boxed = Box::new_in(41, allocator());
    *boxed += 1;
    assert_eq!(Box::allocator(&boxed).tag, 0x1234);
    assert_eq!(live.get(), 1);
    let (ptr, alloc) = Box::into_non_null_with_allocator(boxed);
    assert_eq!(released.get(), 0);
    // SAFETY: rebuild the box with the allocation and allocator it transferred.
    let boxed = unsafe { Box::from_non_null_in(ptr, alloc) };
    let (ptr, alloc) = Box::into_raw_with_allocator(boxed);
    // SAFETY: the same allocator owns this pointer, and its layout is unchanged.
    let boxed = unsafe { Box::from_raw_in(ptr, alloc) };
    assert_eq!(*boxed, 42);
    drop(boxed);
    assert_eq!((live.get(), released.get()), (0, 1));

    let array = Box::new_in([1, 2, 3], allocator());
    let mut slice: Box<[i32], _> = array;
    assert_eq!(Box::allocator(&slice).tag, 0x1234);
    slice[1] += 8;
    assert_eq!(&*slice, &[1, 10, 3]);
    let (ptr, alloc) = Box::into_raw_with_allocator(slice);
    assert_eq!(ptr.len(), 3);
    // SAFETY: the slice metadata and allocator are preserved.
    let slice = unsafe { Box::from_raw_in(ptr, alloc) };
    let values = slice.into_vec();
    assert_eq!(values.allocator().tag, 0x1234);
    let slice = values.into_boxed_slice();
    assert_eq!(&*slice, &[1, 10, 3]);
    drop(slice);
    assert_eq!((live.get(), released.get()), (0, 2));

    let derived: Box<dyn Double, _> = Box::new_in(23, allocator());
    assert_eq!(derived.double(), 46);
    let parent: Box<dyn Number, _> = derived;
    assert_eq!(parent.number(), 23);
    assert_eq!(Box::allocator(&parent).tag, 0x1234);
    drop(parent);
    assert_eq!((live.get(), released.get()), (0, 3));

    let payload = *Box::new_in(String::from("owned"), allocator());
    assert_eq!((live.get(), released.get()), (0, 4));
    assert_eq!(payload, "owned");
    let zst = Box::new_in((), allocator());
    assert_eq!(live.get(), 0);
    drop(zst);
    assert_eq!(released.get(), 5);

    let captured = String::from("once");
    let inspect = &live;
    let callable: Box<dyn FnOnce() -> usize, _> = Box::new_in(
        move || {
            assert_eq!(inspect.get(), 1);
            let len = captured.len();
            drop(captured);
            len
        },
        allocator(),
    );
    assert_eq!(live.get(), 1);
    assert_eq!(callable(), 4);
    assert_eq!((live.get(), released.get()), (0, 6));

    let iterator: Box<dyn Iterator<Item = i32>, _> = Box::new_in(1..4, allocator());
    assert_eq!(iterator.last(), Some(3));
    assert_eq!((live.get(), released.get()), (0, 7));
    let any: Box<dyn std::any::Any, _> = Box::new_in(19u32, allocator());
    let any = any.downcast::<i16>().unwrap_err();
    let value = any.downcast::<u32>().unwrap();
    assert_eq!(*value, 19);
    assert_eq!(Box::allocator(&value).tag, 0x1234);
    drop(value);
    assert_eq!((live.get(), released.get()), (0, 8));

    #[cfg(panic = "unwind")]
    {
        use std::panic::{AssertUnwindSafe, catch_unwind, set_hook, take_hook};
        let hook = take_hook();
        set_hook(Box::new(|_| {}));
        let captured = String::from("panic");
        let callable: Box<dyn FnOnce(), _> = Box::new_in(
            move || {
                drop(captured);
                panic!("boxed call unwound");
            },
            allocator(),
        );
        assert!(catch_unwind(AssertUnwindSafe(callable)).is_err());
        set_hook(hook);
        assert_eq!((live.get(), released.get()), (0, 9));
    }
    println!("box allocator ownership and unsizing");
}
