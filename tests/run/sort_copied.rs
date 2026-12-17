// Sorting `Copy` elements, small runs of which are sorted in copies: every
// length that the small sorts take, sizes up to and past what they take,
// comparisons that panic, and comparisons that are no order. Each element is
// still there once.

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// A key, where the element was, and `8 * PAD` bytes.
#[derive(Clone, Copy)]
struct Copied<const PAD: usize> {
    key: u32,
    at: u32,
    pad: [u64; PAD],
}

fn elements<const PAD: usize>(len: usize, keys: u64, random: &mut Random) -> Vec<Copied<PAD>> {
    (0..len as u32)
        .map(|at| {
            let key = (random.next() % keys) as u32;
            Copied { key, at, pad: [u64::from(key ^ at); PAD] }
        })
        .collect()
}

fn all_there<const PAD: usize>(v: &[Copied<PAD>], len: usize) {
    let mut seen = vec![false; len];
    for element in v {
        assert!(!std::mem::replace(&mut seen[element.at as usize], true));
        assert!(element.pad.iter().all(|&pad| pad == u64::from(element.key ^ element.at)));
    }
    assert_eq!(v.len(), len);
}

fn ordered<const PAD: usize>(random: &mut Random) -> u64 {
    let mut digest = 0u64;
    for len in (0..70).chain([200, 1000, 5000]) {
        for keys in [1, 2, 10, 1 << 32] {
            let mut v = elements::<PAD>(len, keys, random);
            v.sort_by(|a, b| a.key.cmp(&b.key));
            assert!(v.is_sorted_by(|a, b| (a.key, a.at) < (b.key, b.at)), "{len} {keys}");
            for element in &v {
                digest = digest.wrapping_mul(31).wrapping_add(u64::from(element.key ^ element.at));
            }
            all_there(&v, len);
            v.sort_by_key(|element| std::cmp::Reverse(element.key));
            assert!(v.is_sorted_by(|a, b| (b.key, a.at) < (a.key, b.at)), "{len} {keys}");
            v.sort_unstable_by(|a, b| a.key.cmp(&b.key).then_with(|| b.at.cmp(&a.at)));
            assert!(v.is_sorted_by(|a, b| (a.key, b.at) < (b.key, a.at)), "{len} {keys}");
            v.sort_unstable_by_key(|element| !element.key);
            assert!(v.is_sorted_by(|a, b| a.key >= b.key), "{len} {keys}");
            all_there(&v, len);
        }
    }
    digest
}

#[cfg(panic = "unwind")]
fn interrupted<const PAD: usize>(random: &mut Random) {
    use std::cmp::Ordering;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    std::panic::set_hook(Box::new(|_| ()));
    for len in [2, 7, 8, 9, 15, 16, 17, 20, 21, 31, 32, 33, 64, 150] {
        for stable in [false, true] {
            // A panic in each comparison, until the sort finishes before it.
            let mut limit = 1;
            loop {
                let mut v = elements::<PAD>(len, 50, random);
                let mut calls = 0;
                let mut compare = |a: &Copied<PAD>, b: &Copied<PAD>| {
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
                all_there(&v, len);
                if result.is_ok() {
                    break;
                }
                limit += 1 + limit / 40;
            }
            // Answers by chance. The sort may panic or finish.
            for _ in 0..40 {
                let mut v = elements::<PAD>(len, 50, random);
                let mut compare = |_: &Copied<PAD>, _: &Copied<PAD>| match random.next() % 3 {
                    0 => Ordering::Less,
                    1 => Ordering::Equal,
                    _ => Ordering::Greater,
                };
                let _ = catch_unwind(AssertUnwindSafe(|| match stable {
                    true => v.sort_by(&mut compare),
                    false => v.sort_unstable_by(&mut compare),
                }));
                all_there(&v, len);
            }
        }
    }
}

fn floats(random: &mut Random) {
    for len in (0..70).chain([1000]) {
        let mut v: Vec<f64> = (0..len).map(|_| random.next() as f64 - 9e18).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert!(v.is_sorted());
        v.sort_unstable_by(|a, b| b.total_cmp(a));
        assert!(v.is_sorted_by(|a, b| a >= b));
    }
}

fn main() {
    let mut random = Random(88172645463325252);
    println!("{:x}", ordered::<0>(&mut random));
    println!("{:x}", ordered::<1>(&mut random));
    println!("{:x}", ordered::<2>(&mut random));
    println!("{:x}", ordered::<7>(&mut random));
    println!("{:x}", ordered::<8>(&mut random));
    #[cfg(panic = "unwind")]
    {
        interrupted::<0>(&mut random);
        interrupted::<2>(&mut random);
        interrupted::<7>(&mut random);
    }
    floats(&mut random);
    println!("sorted");
}
