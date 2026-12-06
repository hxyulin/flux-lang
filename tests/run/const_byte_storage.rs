use core::mem::{MaybeUninit, transmute};

static BYTE: u8 = 41;
static SAVED: MaybeUninit<&'static u8> = unsafe { transmute(&BYTE) };

const fn word() -> u16 {
    let mut value = MaybeUninit::<u16>::uninit();
    let bytes = value.as_mut_ptr().cast::<u8>();
    unsafe {
        bytes.write(7);
        bytes.add(1).write(13);
        value.assume_init()
    }
}

const PARTIAL: MaybeUninit<u16> = {
    let mut value = MaybeUninit::<u16>::uninit();
    unsafe { value.as_mut_ptr().cast::<u8>().write(17) };
    value
};

const fn copied_pointer() -> &'static u8 {
    let mut dst = MaybeUninit::<&u8>::uninit();
    let src = unsafe { transmute::<&u8, MaybeUninit<&u8>>(&BYTE) };
    unsafe {
        core::ptr::copy_nonoverlapping(&raw const src, &raw mut dst, 1);
        dst.assume_init()
    }
}

const REASSEMBLED: &u8 = {
    let src = &BYTE;
    let src = (&raw const src).cast::<u8>();
    let mut dst = MaybeUninit::<&u8>::uninit();
    let bytes = dst.as_mut_ptr().cast::<u8>();
    let mut i = 0;
    while i < size_of::<&u8>() {
        unsafe { core::ptr::copy_nonoverlapping(src.add(i), bytes.add(i), 1) };
        i += 1;
    }
    unsafe { dst.assume_init() }
};

const PIECES: [MaybeUninit<u8>; size_of::<&u8>()] = unsafe { transmute(&BYTE) };
const RESTORED: &u8 = unsafe { transmute(PIECES) };

const COPIED: &u8 = copied_pointer();
const WORD: u16 = word();

fn main() {
    let mut partial = PARTIAL;
    unsafe {
        assert_eq!((*RESTORED, *REASSEMBLED), (41, 41));
        partial.as_mut_ptr().cast::<u8>().add(1).write(19);
        println!(
            "{WORD} {} {} {}",
            partial.assume_init(),
            *SAVED.assume_init(),
            *COPIED
        );
    }
}
