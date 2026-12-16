//! Small library functions that a debug build inlines into their callers.
//! The results, the order of drops and the reported positions stay those of
//! the calls.

use std::cell::{Cell, RefCell};
use std::mem::{self, ManuallyDrop, MaybeUninit};
use std::panic::Location;

struct Noisy<'a>(&'a RefCell<Vec<u32>>, u32);

impl Drop for Noisy<'_> {
    fn drop(&mut self) {
        self.0.borrow_mut().push(self.1);
    }
}

fn containers() {
    let log = RefCell::new(Vec::new());
    let mut values = Vec::new();
    for id in 0..5 {
        values.push(Noisy(&log, id));
    }
    drop(values.pop());
    let boxed = Box::new(values.remove(1));
    let replaced = mem::replace(&mut values[0], Noisy(&log, 10));
    assert_eq!(replaced.1, 0);
    drop(replaced);
    let kept = ManuallyDrop::new(values.swap_remove(0));
    assert_eq!(kept.1, 10);
    drop(boxed);
    drop(values);
    println!("drops {:?}", log.borrow());
}

/// The slot keeps its value over the rounds that do not write it, though
/// each round makes a new candidate.
fn carried(rounds: &[(bool, u64)]) -> u64 {
    let mut slot = MaybeUninit::<u64>::uninit();
    let mut written = false;
    let mut total = 0;
    for &(write, value) in rounds {
        let candidate = value.wrapping_mul(3);
        if write {
            slot = MaybeUninit::new(candidate);
            written = true;
        }
        if written {
            total = total * 10 + unsafe { slot.assume_init() };
        }
    }
    total
}

/// Copies of a value that changes later keep what they copied.
fn copies(mut x: Option<u32>) -> (Option<u32>, Option<u32>) {
    let before = x;
    let taken = x.take();
    let cell = Cell::new(before);
    let old = cell.replace(x);
    assert_eq!(old, taken);
    (before, cell.get())
}

fn arithmetic(x: u32, y: i64) -> (u32, u32, i64, Option<u32>, (i64, bool)) {
    (
        x.wrapping_mul(0x9E37_79B9),
        x.rotate_right(7) ^ x.rotate_left(3),
        y.wrapping_neg().wrapping_add(i64::MAX),
        x.checked_add(0xFFFF_FF00),
        y.overflowing_mul(i64::MAX / 3),
    )
}

fn arrays(a: [u64; 2], b: [u64; 2]) -> [u64; 2] {
    [a[0].wrapping_add(b[0]), a[1].wrapping_add(b[1])]
}

#[track_caller]
fn here() -> u32 {
    Location::caller().line()
}

/// Passes on where it was called from, through library functions that take
/// closures and ones that do not.
#[track_caller]
fn passed_on(x: Option<u32>) -> (u32, u32) {
    (x.unwrap(), here())
}

struct Never;

impl Iterator for Never {
    type Item = u8;
    fn next(&mut self) -> Option<u8> {
        None
    }
}

fn main() {
    containers();
    println!("{}", carried(&[(false, 9), (true, 1), (false, 2), (true, 3), (false, 4)]));
    println!("{:?} {:?}", copies(Some(4)), copies(None));
    println!("{:?}", arithmetic(0x1234_5678, -77));
    println!("{:?}", arrays([1, u64::MAX], [2, 3]));
    println!("{:?} {}", passed_on(Some(1)), here());
    println!("{} {:?}", Never.count(), Never.next());

    let text = String::from("inlined: yes");
    let (name, value) = text.split_once(": ").unwrap();
    println!("{name} {value} {} {}", text.len(), text.is_empty());
    let mut sorted = [3, 1, 2];
    sorted.sort();
    println!("{:?} {:?}", sorted.first(), sorted.last());

    let index = sorted.len() + text.len();
    // The message names this line, not the library's.
    let vector = Vec::from(sorted);
    println!("{}", vector[index]);
}
