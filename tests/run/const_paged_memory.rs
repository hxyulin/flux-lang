use core::mem::MaybeUninit;

const SIZE: usize = 32 * 1024 * 1024;
static POINTEE: u8 = 41;

const RESULT: (u8, u8) = {
    let mut storage = MaybeUninit::<[u8; SIZE]>::uninit();
    let bytes = storage.as_mut_ptr().cast::<u8>();
    let pointer = &POINTEE;
    let source = (&raw const pointer).cast::<u8>();
    let last = bytes.wrapping_add(SIZE + 1).wrapping_sub(2);
    unsafe {
        assert!(last.offset_from(bytes) == SIZE as isize - 1);
        last.write(13);
        // Store the pointer representation across the 4 KiB boundary.
        core::ptr::copy_nonoverlapping(source, bytes.add(4093), size_of::<&u8>());
        let restored = bytes.add(4093).cast::<&u8>().read_unaligned();
        (*restored, last.read())
    }
};

fn main() {
    println!("{} {}", RESULT.0, RESULT.1);
}
