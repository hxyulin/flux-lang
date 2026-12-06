use std::mem::{MaybeUninit, transmute};

static BYTE: u8 = 41;
const PIECES: [MaybeUninit<u8>; size_of::<&u8>()] = unsafe { transmute(&BYTE) };

const FIRST: u8 = {
    let mut pieces = PIECES;
    pieces[0] = MaybeUninit::new(5);
    unsafe { pieces[0].assume_init() }
};

fn main() {
    println!("{FIRST}");
}
