use std::mem::MaybeUninit;
use std::num::Wrapping;
use std::ptr::{self, NonNull};

static VALUES: [u16; 4] = [2, 7, 13, 29];

const fn distances() -> (isize, isize, usize, usize) {
    let base = NonNull::from_ref(&VALUES).cast::<u16>();
    let one_past = unsafe { base.offset(4) };
    let wide = NonNull::slice_from_raw_parts(unsafe { one_past.sub(3) }, 3);
    let shifted = unsafe { wide.byte_offset(2) };
    unsafe {
        (
            one_past.offset_from(base),
            base.byte_offset_from(shifted),
            shifted.byte_offset_from_unsigned(base),
            shifted.len(),
        )
    }
}

const fn mutate() -> ([u16; 4], u16) {
    let mut data = [5u16, 7, 11, 13];
    let first = NonNull::from_mut(&mut data).cast::<u16>();
    let mut bytes = [0u8; 4];
    let unaligned = unsafe {
        NonNull::from_mut(&mut bytes)
            .cast::<u8>()
            .add(1)
            .cast::<u16>()
    };
    let value = unsafe {
        let third = first.add(2);
        first.swap(third);
        first.add(1).copy_from(first, 2);
        first.add(3).copy_from_nonoverlapping(first, 1);
        unaligned.write_unaligned(0x1234);
        unaligned.read_unaligned()
    };
    (data, value)
}

const DISTANCES: (isize, isize, usize, usize) = distances();
const MUTATED: ([u16; 4], u16) = mutate();
const EMPTY: NonNull<[u32]> = NonNull::slice_from_raw_parts(NonNull::dangling(), 0);
const REVERSED: Wrapping<i8> = Wrapping(0b11i8).reverse_bits();
const ARRAY: &[u16; 4] = unsafe {
    let slice = ptr::slice_from_raw_parts(VALUES.as_ptr(), VALUES.len());
    slice.as_array::<4>().unwrap().as_ref_unchecked()
};

struct Mark<'a>(&'a mut bool);

impl Drop for Mark<'_> {
    fn drop(&mut self) {
        *self.0 = true;
    }
}

fn main() {
    assert_eq!(DISTANCES, (4, -4, 4, 3));
    assert_eq!(DISTANCES, distances());
    assert_eq!(ARRAY, &VALUES);
    assert_eq!(MUTATED, ([11, 11, 7, 11], 0x1234));
    assert_eq!(MUTATED, mutate());
    assert!(EMPTY.is_empty());
    assert!(EMPTY.as_ptr().is_empty());
    assert_eq!(REVERSED.0, -64);
    assert_eq!(ptr::dangling::<u64>(), ptr::without_provenance(8));
    let mut data = [5u8, 8];
    let slice = ptr::slice_from_raw_parts_mut(data.as_mut_ptr(), data.len());
    assert!(slice.as_mut_array::<3>().is_none());
    unsafe { slice.as_mut_array::<2>().unwrap().as_mut_unchecked()[1] = 10 };
    assert_eq!(data, [5, 10]);

    let mut value = 9u16;
    let pointer = NonNull::from_mut(&mut value);
    let address = pointer.expose_provenance();
    let restored = NonNull::<u16>::with_exposed_provenance(address);
    assert_eq!(pointer, restored);
    assert!(restored.is_aligned());
    assert_eq!(restored.align_offset(2), 0);
    unsafe {
        restored.write_volatile(57);
        assert_eq!(restored.read_volatile(), 57);
        assert_eq!(restored.offset_from_unsigned(pointer), 0);
    }
    assert_eq!(value, 57);

    let mut dropped = false;
    let mut place = MaybeUninit::new(Mark(&mut dropped));
    unsafe { NonNull::new_unchecked(place.as_mut_ptr()).drop_in_place() };
    assert!(dropped);
    println!("{DISTANCES:?} {MUTATED:?} {value}");
}
