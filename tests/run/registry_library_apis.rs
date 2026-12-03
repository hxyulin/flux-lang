#![allow(deprecated)]

extern crate alloc;

use std::ffi::OsString;
use std::fmt::Write;
use std::mem::{align_of, size_of, transmute};
use std::num::NonZero;
use std::os::unix::ffi::OsStringExt;
use std::sync::atomic::{AtomicBool, AtomicI16, AtomicPtr, AtomicUsize, Ordering};

const NULL: Option<NonZero<char>> = NonZero::new('\0');
const LETTER: Option<NonZero<char>> = NonZero::new('🦀');

fn main() {
    for order in [
        Ordering::Relaxed,
        Ordering::Acquire,
        Ordering::Release,
        Ordering::AcqRel,
        Ordering::SeqCst,
    ] {
        let counter = AtomicUsize::new(17);
        assert_eq!(counter.compare_and_swap(17, 47, order), 17);
        assert_eq!(counter.compare_and_swap(17, 7, order), 47);
        assert_eq!(counter.load(Ordering::Relaxed), 47);
    }
    let signed = AtomicI16::new(-7);
    let flag = AtomicBool::new(true);
    let mut value = 47;
    let pointer = AtomicPtr::new(&mut value);
    let address = pointer.compare_and_swap(
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        Ordering::Release,
    );
    assert_eq!(address, &raw mut value);
    println!(
        "{} {}",
        signed.compare_and_swap(-7, 7, Ordering::Acquire),
        flag.compare_and_swap(false, false, Ordering::AcqRel)
    );

    let mut text = OsString::from_vec(vec![0xff]);
    write!(&mut text, "-{}", 47).unwrap();
    text.write_char('🦀').unwrap();
    println!("{:?}", text.into_vec());

    let mut values = [7u8, 0];
    // SAFETY: the array provides two initialized and exclusively borrowed bytes.
    let slice = unsafe { alloc::slice::from_raw_parts_mut(values.as_mut_ptr(), values.len()) };
    slice[1] = 47;
    // SAFETY: the array provides two initialized bytes for this shared borrow.
    let slice = unsafe { alloc::slice::from_raw_parts(values.as_ptr(), values.len()) };
    println!("{:?}", slice);

    assert_eq!(size_of::<Option<NonZero<char>>>(), 4);
    assert_eq!(align_of::<Option<NonZero<char>>>(), 4);
    assert_eq!(NULL, None);
    // SAFETY: u32 has the same size and accepts every representation bit pattern.
    let null: u32 = unsafe { transmute(NULL) };
    let letter: u32 = unsafe { transmute(LETTER) };
    println!("{null:x} {letter:x} {}", LETTER.unwrap().get());
}
