use std::alloc::{AllocError, Allocator, Global, Layout};
use std::cell::Cell;
use std::ptr::NonNull;

#[derive(Default)]
struct Activity {
    live: Cell<usize>,
    grows: Cell<usize>,
    shrinks: Cell<usize>,
    reject_growth: Cell<bool>,
}

#[derive(Clone, Copy)]
struct RecordingAllocator<'a> {
    activity: &'a Activity,
    id: usize,
}

// SAFETY: every block is allocated and managed by Global. A rejected
// operation leaves the original allocation untouched.
unsafe impl Allocator for RecordingAllocator<'_> {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let block = Global.allocate(layout)?;
        if layout.size() != 0 {
            self.activity.live.set(self.activity.live.get() + 1);
        }
        Ok(block)
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
        if layout.size() != 0 {
            self.activity.live.set(self.activity.live.get() - 1);
        }
        // SAFETY: the caller supplies a live block created by Global.
        unsafe { Global.deallocate(pointer, layout) };
    }

    unsafe fn grow(&self, pointer: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if self.activity.reject_growth.get() {
            return Err(AllocError);
        }
        // SAFETY: the caller supplies a live Global block and compatible layouts.
        let block = unsafe { Global.grow(pointer, old, new)? };
        self.activity.grows.set(self.activity.grows.get() + 1);
        Ok(block)
    }

    unsafe fn shrink(&self, pointer: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: the caller supplies a live Global block and compatible layouts.
        let block = unsafe { Global.shrink(pointer, old, new)? };
        self.activity.shrinks.set(self.activity.shrinks.get() + 1);
        Ok(block)
    }
}

fn main() {
    let activity = Activity::default();
    let allocator = RecordingAllocator { activity: &activity, id: 17 };
    let mut values: Vec<i32, RecordingAllocator<'_>> = Vec::new_in(allocator);
    assert_eq!(activity.live.get(), 0);
    values.extend([1, 2, 3, 4]);
    assert_eq!(activity.live.get(), 1);
    values.try_reserve_exact(32).unwrap();
    assert_eq!(activity.grows.get(), 1);
    let allocation = values.as_ptr();
    let capacity = values.capacity();
    activity.reject_growth.set(true);
    assert!(values.try_reserve_exact(capacity).is_err());
    assert_eq!(values.as_ptr(), allocation);
    assert_eq!(values.capacity(), capacity);
    assert_eq!(values, [1, 2, 3, 4]);
    activity.reject_growth.set(false);
    values.shrink_to_fit();
    assert_eq!(activity.shrinks.get(), 1);
    assert_eq!(values.allocator().id, 17);

    let (pointer, length, capacity, allocator) = values.into_parts_with_allocator();
    assert_eq!(activity.live.get(), 1);
    // SAFETY: rebuild the vector with the allocation and allocator it transferred.
    let values = unsafe { Vec::from_parts_in(pointer, length, capacity, allocator) };
    let (pointer, length, capacity, allocator) = values.into_raw_parts_with_allocator();
    // SAFETY: the same allocator owns this pointer, and its layout is unchanged.
    let mut values = unsafe { Vec::from_raw_parts_in(pointer, length, capacity, allocator) };

    assert_eq!(values.remove(1), 2);
    values[1] = 9;
    values.insert(2, 10);
    assert_eq!(values, [1, 9, 10, 4]);
    let tail = values.split_off(2);
    assert_eq!(tail, [10, 4]);
    assert_eq!(tail.allocator().id, 17);
    drop(tail);
    values.retain(|value| *value != 9);
    let mut values = values.into_iter();
    assert_eq!(values.as_slice(), &[1]);
    assert_eq!(values.next_back(), Some(1));
    assert_eq!(values.next(), None);
    drop(values);
    assert_eq!(activity.live.get(), 0);

    let mut zst = Vec::with_capacity_in(10, allocator);
    zst.extend([(); 12]);
    assert_eq!(zst.capacity(), usize::MAX);
    assert_eq!(zst.into_iter().count(), 12);
    assert_eq!(activity.live.get(), 0);
    println!("vector allocator ownership and resizing");
}
