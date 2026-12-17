//! Buffers of `MaybeUninit` that no one fills, beside ones that get a value on
//! some path, in some field or through their address.

use std::mem::MaybeUninit;

struct Buffer {
    bytes: [MaybeUninit<u8>; 40],
}

impl Buffer {
    fn new() -> Buffer {
        let bytes = [MaybeUninit::<u8>::uninit(); 40];
        Buffer { bytes }
    }

    fn digits(&mut self, mut n: u64) -> &str {
        let mut at = self.bytes.len();
        loop {
            at -= 1;
            self.bytes[at] = MaybeUninit::new(b'0' + (n % 10) as u8);
            n /= 10;
            if n == 0 {
                break;
            }
        }
        let written = &self.bytes[at..];
        let bytes = unsafe { &*(written as *const [MaybeUninit<u8>] as *const [u8]) };
        std::str::from_utf8(bytes).unwrap()
    }
}

/// Uninitialized on one path only.
#[inline(never)]
fn either(fill: Option<u8>) -> [MaybeUninit<u8>; 24] {
    let array = match fill {
        Some(byte) => [MaybeUninit::new(byte); 24],
        None => [MaybeUninit::uninit(); 24],
    };
    let copy = array;
    copy
}

/// One field has a value and the other does not.
struct Stack<const N: usize> {
    items: [MaybeUninit<(u32, u64)>; N],
    len: usize,
}

impl<const N: usize> Stack<N> {
    const EMPTY: MaybeUninit<(u32, u64)> = MaybeUninit::uninit();

    fn new() -> Self {
        Stack {
            items: [Self::EMPTY; N],
            len: 0,
        }
    }

    fn inline() -> Self {
        let items = [const { MaybeUninit::uninit() }; N];
        Stack { items, len: 0 }
    }

    fn push(&mut self, item: (u32, u64)) {
        self.items[self.len].write(item);
        self.len += 1;
    }

    fn sum(&self) -> u64 {
        self.items[..self.len]
            .iter()
            .map(|item| unsafe { item.assume_init() })
            .map(|(a, b)| u64::from(a) * b)
            .sum()
    }
}

/// Assigned after it was uninitialized, whole and in part.
#[inline(never)]
fn later(n: usize) -> u64 {
    let mut array = [MaybeUninit::<u64>::uninit(); 12];
    if n > 3 {
        array = [MaybeUninit::new(n as u64); 12];
    }
    for item in array.iter_mut().take(n) {
        *item = MaybeUninit::new(2);
    }
    let counted = if n > 3 { 12 } else { n };
    let moved = array;
    moved[..counted]
        .iter()
        .map(|x| unsafe { x.assume_init() })
        .sum()
}

/// A value, uninitialized storage, and the value again in one local.
#[inline(never)]
fn reassigned(byte: u8) -> u8 {
    let mut one = MaybeUninit::new(byte);
    let first = unsafe { one.assume_init() };
    one = MaybeUninit::uninit();
    let _ = one;
    one = MaybeUninit::new(byte.wrapping_add(1));
    let pair = [one; 16];
    first ^ unsafe { pair[usize::from(byte) % 16].assume_init() }
}

/// Dropping storage must not drop what it might have held.
#[inline(never)]
fn strings(n: usize) -> usize {
    let mut all: [MaybeUninit<String>; 9] = [const { MaybeUninit::uninit() }; 9];
    for (i, slot) in all.iter_mut().enumerate().take(n) {
        slot.write("x".repeat(i));
    }
    let mut length = 0;
    for slot in all.iter_mut().take(n) {
        length += unsafe { slot.assume_init_ref() }.len();
        unsafe { slot.assume_init_drop() };
    }
    length
}

fn main() {
    for n in [0, 7, 1234567890, u64::MAX] {
        // The same stack slot every time around.
        let mut buffer = Buffer::new();
        println!("{}", buffer.digits(n));
    }
    let full = either(Some(9));
    let empty = either(None);
    println!(
        "{} {}",
        full.iter()
            .map(|b| unsafe { b.assume_init() } as u32)
            .sum::<u32>(),
        empty.len()
    );
    let mut stack = Stack::<20>::new();
    let mut other = Stack::<20>::inline();
    for i in 0..15 {
        stack.push((i, u64::from(i) + 1));
        other.push((i, 2));
    }
    println!("{} {}", stack.sum(), other.sum());
    println!("{} {} {}", later(0), later(3), later(5));
    println!("{} {}", reassigned(3), reassigned(255));
    println!("{}", strings(6));
}
