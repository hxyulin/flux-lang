// Sorting elements that own memory: every length that the small sorts take,
// comparisons that panic, and comparisons that are no order. Each element is
// still there once, and is dropped once.

use std::cell::Cell;
use std::cmp::Ordering;

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

thread_local!(static DROPPED: Cell<usize> = const { Cell::new(0) });

/// A key, where the element was, and memory that a second drop would free
/// twice. `PAD` makes it larger than what the unstable sort has a buffer for.
struct Owned<const PAD: usize> {
    key: u64,
    at: Box<usize>,
    _pad: [u64; PAD],
}

impl<const PAD: usize> Drop for Owned<PAD> {
    fn drop(&mut self) {
        DROPPED.set(DROPPED.get() + 1);
    }
}

fn elements<const PAD: usize>(len: usize, keys: u64, random: &mut Random) -> Vec<Owned<PAD>> {
    (0..len)
        .map(|at| Owned { key: random.next() % keys, at: Box::new(at), _pad: [0; PAD] })
        .collect()
}

/// Asserts that the elements are those of `0..len`, then drops them.
fn all_there<const PAD: usize>(v: Vec<Owned<PAD>>, len: usize) {
    let mut seen = vec![false; len];
    for element in &v {
        assert!(!std::mem::replace(&mut seen[*element.at], true));
    }
    assert_eq!(v.len(), len);
    DROPPED.set(0);
    drop(v);
    assert_eq!(DROPPED.get(), len);
}

fn ordered<const PAD: usize>(random: &mut Random) -> u64 {
    let mut digest = 0u64;
    for len in (0..70).chain([200, 1000]) {
        for keys in [2, 10, u64::MAX] {
            let mut v = elements::<PAD>(len, keys, random);
            v.sort_by(|a, b| a.key.cmp(&b.key));
            assert!(v.is_sorted_by(|a, b| (a.key, *a.at) < (b.key, *b.at)), "{len} {keys}");
            for element in &v {
                digest = digest.wrapping_mul(31).wrapping_add(element.key ^ *element.at as u64);
            }
            v.sort_unstable_by(|a, b| b.key.cmp(&a.key));
            assert!(v.is_sorted_by(|a, b| a.key >= b.key), "{len} {keys}");
            all_there(v, len);
        }
    }
    digest
}

#[cfg(panic = "unwind")]
fn interrupted<const PAD: usize>(random: &mut Random) {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    std::panic::set_hook(Box::new(|_| ()));
    for len in [2, 7, 8, 9, 15, 20, 21, 31, 32, 33, 64, 150] {
        for stable in [false, true] {
            // A panic in each comparison, until the sort finishes before it.
            let mut limit = 1;
            loop {
                let mut v = elements::<PAD>(len, 50, random);
                let mut calls = 0;
                let mut compare = |a: &Owned<PAD>, b: &Owned<PAD>| {
                    calls += 1;
                    if calls == limit {
                        panic!("enough");
                    }
                    a.key.cmp(&b.key)
                };
                let result = catch_unwind(AssertUnwindSafe(|| match stable {
                    true => v.sort_by(&mut compare),
                    false => v.sort_unstable_by(&mut compare),
                }));
                all_there(v, len);
                if result.is_ok() {
                    break;
                }
                limit += 1 + limit / 40;
            }
            // Answers by chance. The sort may panic or finish.
            for _ in 0..40 {
                let mut v = elements::<PAD>(len, 50, random);
                let mut compare = |_: &Owned<PAD>, _: &Owned<PAD>| match random.next() % 3 {
                    0 => Ordering::Less,
                    1 => Ordering::Equal,
                    _ => Ordering::Greater,
                };
                let _ = catch_unwind(AssertUnwindSafe(|| match stable {
                    true => v.sort_by(&mut compare),
                    false => v.sort_unstable_by(&mut compare),
                }));
                all_there(v, len);
            }
        }
    }
}

fn main() {
    let mut random = Random(88172645463325252);
    println!("{:x} {:x}", ordered::<0>(&mut random), ordered::<20>(&mut random));
    #[cfg(panic = "unwind")]
    {
        interrupted::<0>(&mut random);
        interrupted::<20>(&mut random);
    }
    println!("sorted");
}
