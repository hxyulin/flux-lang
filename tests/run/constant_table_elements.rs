//! Constant arrays read by index, by reference and as whole values.
use std::cell::Cell;
use std::hint::black_box;

const FLAGS: [bool; 40] = {
    let mut flags = [false; 40];
    let mut i = 0;
    while i < 40 {
        flags[i] = i % 3 == 0;
        i += 1;
    }
    flags
};
const WIDE: [u128; 4] = [1, u128::MAX, 1 << 100, 7];
const PAIRS: [(u8, u32); 6] = [(1, 10), (2, 20), (3, 30), (4, 40), (5, 50), (6, 60)];
const NAMES: [&str; 5] = ["zero", "one", "two", "three", "four"];
const CELLS: [Cell<u32>; 16] = [const { Cell::new(5) }; 16];
const LARGE: [u64; 64] = {
    let mut values = [0; 64];
    let mut i = 0;
    while i < 64 {
        values[i] = (i * i) as u64;
        i += 1;
    }
    values
};

fn element(i: usize) -> &'static (u8, u32) {
    &PAIRS[i]
}

fn changed(i: usize) -> u64 {
    let mut copy = LARGE;
    copy[i] += 1000;
    copy.iter().sum::<u64>() + LARGE[i]
}

fn main() {
    let flags: String = (0..40).map(|i| if FLAGS[black_box(i)] { '1' } else { '0' }).collect();
    println!("{flags}");
    for i in 0..4 {
        println!("{} {}", WIDE[black_box(i)], NAMES[black_box(i + 1)]);
    }
    println!("{:?} {:?}", element(black_box(2)), PAIRS[black_box(5)]);
    println!("{} {}", changed(black_box(3)), changed(black_box(63)));
    // Each use of the constant is a new value.
    let cell = &CELLS[black_box(3)];
    cell.set(9);
    println!("{} {}", cell.get(), CELLS[black_box(3)].get());
    let total: u64 = LARGE.iter().rev().step_by(7).sum();
    println!("{total}");
}
