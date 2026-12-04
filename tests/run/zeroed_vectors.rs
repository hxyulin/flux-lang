// `vec![zero; n]` uses zeroed memory; nothing about the vector may show it.

use std::cell::Cell;

thread_local!(static CLONES: Cell<usize> = const { Cell::new(0) });

#[derive(Debug, PartialEq)]
struct Counted(u32);

impl Clone for Counted {
    fn clone(&self) -> Self {
        CLONES.with(|n| n.set(n.get() + 1));
        Counted(self.0)
    }
}

fn show<T: Clone + std::fmt::Debug>(zero: T, other: T) {
    for n in [0, 1, 5] {
        let mut v = vec![zero.clone(); n];
        println!("{:?} {} {}", v, v.len(), v.capacity());
        v.push(other.clone());
        v.extend(vec![other.clone(); n]);
        println!("{v:?}");
    }
}

fn main() {
    show(0u8, 7);
    show(0i16, -7);
    show(0u64, 1 << 40);
    show(0i128, -1);
    show(false, true);
    show('\0', 'é');
    show(0.0f32, -0.0);
    show(0.0f64, -0.0);
    show(-0.0f64, 0.0);
    show((), ());
    show(Counted(0), Counted(1));
    println!("clones {}", CLONES.with(|n| n.get()));

    let boxed = Box::<[(u32, u8)]>::new_zeroed_slice(3);
    println!("{:?}", unsafe { boxed.assume_init() });
    println!("{}", Box::<[u64]>::new_zeroed_slice(0).len());

    let large = vec![0u64; 1 << 20];
    println!("{} {}", large.len(), large.iter().sum::<u64>());
}
