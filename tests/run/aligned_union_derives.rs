use std::mem::{align_of, size_of};

#[repr(C, align(32))]
#[derive(Clone, Copy, Eq)]
union Word<const N: usize> {
    bytes: [u8; N],
    number: u32,
}

impl<const N: usize> PartialEq for Word<N> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

static VALUE: Word<17> = Word { number: 7 };

#[inline(never)]
fn address<T>(value: &T) -> usize {
    value as *const T as usize
}

fn main() {
    let a = Word::<17> { bytes: [47; 17] };
    let b = a.clone();
    let heap = Box::new(a);
    assert!(a == b);
    // SAFETY: b is an unmodified copy of a, whose active field is bytes.
    let first = unsafe { b.bytes[0] };
    println!(
        "{} {} {} {} {} {}",
        size_of::<Word<17>>(),
        align_of::<Word<17>>(),
        address(&a) % 32,
        address(heap.as_ref()) % 32,
        address(&VALUE) % 32,
        first,
    );
}
