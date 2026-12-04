// A place written through an element's reference or raw pointer indexes
// with `IndexMut`, where there is one.

use std::collections::HashMap;
use std::ops::{Index, IndexMut};

struct Tracked {
    pointer: *mut u32,
    dirty: bool,
}

impl Index<usize> for Tracked {
    type Output = *mut u32;
    fn index(&self, _: usize) -> &*mut u32 {
        println!("index");
        &self.pointer
    }
}

impl IndexMut<usize> for Tracked {
    fn index_mut(&mut self, _: usize) -> &mut *mut u32 {
        println!("index_mut");
        self.dirty = true;
        &mut self.pointer
    }
}

struct Frame<'a> {
    out: &'a mut Vec<u8>,
}

fn main() {
    let (mut a, mut b) = (1, 2);
    let mut values = vec![&mut a, &mut b];
    *values[0] = 5;
    *values[1] += 1;
    println!("{a} {b}");

    let mut out = vec![];
    let mut stack = vec![Frame { out: &mut out }];
    stack[0].out.push(7);
    stack[0].out[0] += 1;
    println!("{out:?}");

    let mut x = 1;
    let mut tracked = Tracked { pointer: &raw mut x, dirty: false };
    unsafe { *tracked[0] = 5 };
    println!("{x} {}", tracked.dirty);

    // Without `IndexMut`, `Index` gives the pointer.
    let mut y = 4;
    let map = HashMap::from([(1, &raw mut y)]);
    unsafe { *map[&1] += 1 };
    println!("{y}");
}
