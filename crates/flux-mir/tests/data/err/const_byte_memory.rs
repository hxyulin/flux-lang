use core::mem::MaybeUninit;

const WORD: u16 = {
    let mut word = MaybeUninit::<u16>::uninit();
    unsafe {
        word.as_mut_ptr().cast::<u8>().write(7);
        word.assume_init()
    }
};

fn main() {}
