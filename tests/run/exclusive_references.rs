//! References that a function takes are told apart from other memory. What
//! may still alias them: raw pointers made from the same reference, cells,
//! pinned values that point into themselves, and memory the reference is gone
//! from.

use std::cell::{Cell, UnsafeCell};
use std::marker::PhantomPinned;
use std::pin::Pin;

/// Each copy of the pointer is made from the reference, so both may be used.
#[inline(never)]
fn through_raw(x: &mut [u32; 4]) -> u32 {
    let p = x as *mut [u32; 4] as *mut u32;
    let q = p;
    let mut sum = 0;
    for i in 0..4 {
        unsafe {
            *p.add(i) += 1;
            sum = sum * 10 + *q.add(i);
            *q.add(i) += 2;
            sum = sum * 10 + *p.add(i);
        }
    }
    sum
}

#[inline(never)]
fn through_cells(a: &Cell<u32>, b: &Cell<u32>) -> u32 {
    let before = a.get();
    b.set(before + 5);
    let after = a.get();
    a.set(after * 2);
    b.get()
}

struct Shared {
    value: UnsafeCell<u64>,
    plain: u64,
}

/// The cell is one field of several: the whole type has interior mutability.
#[inline(never)]
fn through_field(a: &Shared, b: &Shared) -> u64 {
    let mut sum = a.plain;
    for _ in 0..3 {
        sum += unsafe { *a.value.get() };
        unsafe { *b.value.get() += 1 };
    }
    sum
}

/// `&mut Node` that is not `Unpin`: `this` points at the memory behind `node`.
struct Node {
    value: u32,
    this: *mut Node,
    _pinned: PhantomPinned,
}

#[inline(never)]
fn bump(node: &mut Node) -> u32 {
    node.value += 1;
    let this = node.this;
    unsafe { (*this).value += 10 };
    node.value
}

fn pinned() -> u32 {
    let mut node = Box::pin(Node {
        value: 1,
        this: std::ptr::null_mut(),
        _pinned: PhantomPinned,
    });
    let node: Pin<&mut Node> = node.as_mut();
    let node = unsafe { node.get_unchecked_mut() };
    node.this = node;
    bump(node)
}

/// The returned reference outlives the call that had the parameter.
#[inline(never)]
fn pick<'a>(a: &'a mut u32, b: &'a mut u32, first: bool) -> &'a mut u32 {
    *a += 1;
    *b += 1;
    if first { a } else { b }
}

/// A loop reads `len` and the elements while it writes others.
#[inline(never)]
fn shift(items: &mut Vec<u32>, by: &u32) -> usize {
    let mut moved = 0;
    for i in 0..items.len() {
        if items[i] % 2 == 0 {
            items[i] += *by;
            moved += 1;
            if items.len() < 12 {
                items.push(*by);
            }
        }
    }
    moved + items.len()
}

/// The slot of `local` is written through the reference and read by name.
#[inline(never)]
fn fill(out: &mut [u64; 8], from: &[u64; 8], n: usize) {
    for i in 0..n {
        out[i] = from[(i + 1) % 8] + out[(i + 7) % 8];
    }
}

fn locals(n: usize) -> u64 {
    let from = [1, 2, 3, 4, 5, 6, 7, n as u64];
    let mut local = [n as u64; 8];
    fill(&mut local, &from, n);
    let copy = local;
    fill(&mut local, &copy, n);
    local.iter().zip(&copy).map(|(a, b)| a * 3 + b).sum()
}

/// Two halves of one slice, and a swap between them.
#[inline(never)]
fn exchange(a: &mut [u8], b: &mut [u8]) {
    for (x, y) in a.iter_mut().zip(b) {
        std::mem::swap(x, y);
        *x = x.wrapping_add(*y);
    }
}

/// Taken apart, freed, and the same memory used again.
#[inline(never)]
fn replace(text: &mut String) -> usize {
    let old = std::mem::take(text);
    let length = old.len();
    drop(old);
    text.push_str("new text of another length");
    length + text.len()
}

fn main() {
    let mut x = [1, 2, 3, 4];
    println!("{} {x:?}", through_raw(&mut x));
    let cell = Cell::new(3);
    println!("{} {}", through_cells(&cell, &cell), cell.get());
    let shared = Shared {
        value: UnsafeCell::new(7),
        plain: 1,
    };
    println!("{}", through_field(&shared, &shared));
    println!("{}", pinned());
    let (mut a, mut b) = (1, 10);
    *pick(&mut a, &mut b, true) += 100;
    *pick(&mut a, &mut b, false) += 1000;
    println!("{a} {b}");
    let mut items = vec![1, 2, 3, 4, 6];
    println!("{} {items:?}", shift(&mut items, &4));
    println!("{} {}", locals(8), locals(3));
    let mut bytes = *b"0123456789";
    let (low, high) = bytes.split_at_mut(5);
    exchange(low, high);
    println!("{bytes:?}");
    let mut text = String::from("old");
    println!("{} {text}", replace(&mut text));
}
