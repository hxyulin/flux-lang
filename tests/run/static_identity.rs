//! Statics keep their own addresses when a linker folds identical data.
//! Constants and functions may share one, so those only have to work.

static FIRST: [u32; 4] = [7, 8, 9, 10];
static SECOND: [u32; 4] = [7, 8, 9, 10];
static NAMES: [&str; 2] = ["one", "two"];
static OTHER_NAMES: [&str; 2] = ["one", "two"];
static UNIT: u8 = 0;
static OTHER_UNIT: u8 = 0;
pub static EXPORTED: u64 = 0x1234_5678;
pub static OTHER_EXPORTED: u64 = 0x1234_5678;
static CALL: fn(u32) -> u32 = double;
static OTHER_CALL: fn(u32) -> u32 = double;

mod nested {
    pub static FIRST: [u32; 4] = [7, 8, 9, 10];
}

fn generic<T: Copy + Into<u64>>(value: T) -> u64 {
    static CALLS: [u32; 4] = [7, 8, 9, 10];
    value.into() + u64::from(CALLS[0])
}

#[inline(never)]
fn double(x: u32) -> u32 {
    x.wrapping_mul(2).rotate_left(3) ^ 0x55
}

#[inline(never)]
fn twice(x: u32) -> u32 {
    x.wrapping_mul(2).rotate_left(3) ^ 0x55
}

/// The optimizer cannot see which statics these are.
#[inline(never)]
fn distinct<T>(values: &[&T]) -> usize {
    let mut addresses: Vec<usize> = values
        .iter()
        .map(|value| std::hint::black_box(*value as *const T as usize))
        .collect();
    addresses.sort();
    addresses.dedup();
    addresses.len()
}

fn main() {
    println!("{}", distinct(&[&FIRST, &SECOND, &nested::FIRST]));
    println!("{}", distinct(&[&NAMES, &OTHER_NAMES]));
    println!("{}", distinct(&[&UNIT, &OTHER_UNIT]));
    println!("{}", distinct(&[&EXPORTED, &OTHER_EXPORTED]));
    println!("{}", distinct(&[&CALL, &OTHER_CALL]));
    let calls: [fn(u32) -> u32; 4] = std::hint::black_box([double, twice, CALL, OTHER_CALL]);
    println!("{:?}", calls.map(|call| call(21)));
    println!("{} {}", generic(1u8), generic(2u32));
}
