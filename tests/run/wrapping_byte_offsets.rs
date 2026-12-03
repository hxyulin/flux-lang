use std::ptr;

static BYTES: [u8; 4] = [11, 22, 33, 44];

const WRAPPED_VALUE: u8 = unsafe {
    *BYTES
        .as_ptr()
        .wrapping_byte_offset(-4)
        .wrapping_byte_add(6)
        .wrapping_byte_sub(1)
};
const RAW_SLICE: *const [u8] =
    ptr::slice_from_raw_parts(BYTES.as_ptr(), 3).wrapping_byte_offset(1);
const NULL_AGAIN: bool = ptr::null::<u8>()
    .wrapping_byte_offset(-1)
    .wrapping_byte_offset(1)
    .is_null();

const fn read_after_wrap() -> u8 {
    let local = [15u8, 16, 17, 18];
    let pointer = local.as_ptr().wrapping_byte_offset(isize::MIN);
    let pointer = pointer.wrapping_byte_offset(isize::MIN);
    // SAFETY: the two displacements cancel, returning to the live array.
    unsafe { *pointer }
}

fn main() {
    assert_eq!(WRAPPED_VALUE, 22);
    assert_eq!(const { read_after_wrap() }, 15);
    assert!(NULL_AGAIN);
    assert_eq!(RAW_SLICE.len(), 3);
    // SAFETY: the slice's shifted data address plus its unchanged length
    // covers the last three bytes of BYTES.
    assert_eq!(unsafe { &*RAW_SLICE }, &[22, 33, 44]);
    let before = BYTES.as_ptr().wrapping_byte_offset(-9);
    assert_eq!(before.wrapping_byte_offset(9), BYTES.as_ptr());

    let mut local = [1u8, 2, 3, 4];
    let wide = ptr::slice_from_raw_parts_mut(local.as_mut_ptr(), 2);
    let wide = wide.wrapping_byte_offset(2);
    assert_eq!(wide.len(), 2);
    // SAFETY: the slice covers the last two writable elements of local.
    unsafe { (*wide)[0] = 42 };
    assert_eq!(local, [1, 2, 42, 4]);
    println!("wrapping byte offsets retain provenance and metadata");
}
