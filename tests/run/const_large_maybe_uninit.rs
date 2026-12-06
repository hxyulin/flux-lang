use std::mem::MaybeUninit;

const LEN: usize = 1 << 22;

const fn build() -> [MaybeUninit<u8>; LEN] {
    let mut values = [MaybeUninit::uninit(); LEN];
    values[0] = MaybeUninit::new(3);
    let pointer = values.as_mut_ptr();
    unsafe {
        pointer.add(LEN - 1).write(MaybeUninit::new(5));
    }
    values
}

static VALUES: [MaybeUninit<u8>; LEN] = build();

fn main() {
    let first = unsafe { VALUES[0].assume_init() };
    let last = unsafe { VALUES[LEN - 1].assume_init() };
    println!("{first} {last}");
}
