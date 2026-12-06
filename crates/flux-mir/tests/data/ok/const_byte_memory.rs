use core::mem::{MaybeUninit, transmute};

static POINTEE: u8 = 41;

const fn word() -> u16 {
    let mut word = MaybeUninit::<u16>::uninit();
    let bytes = word.as_mut_ptr().cast::<u8>();
    unsafe {
        bytes.write(7);
        bytes.add(1).write(13);
        word.assume_init()
    }
}

const WORD: u16 = word();
const STORED: MaybeUninit<&u8> = unsafe { transmute(&POINTEE) };
const RESTORED: &u8 = unsafe { transmute(STORED) };

fn main() {
    let _ = (WORD, *RESTORED);
}
