//! Unstable sorts of numbers: the short slices, the partitions of longer
//! ones, and comparators that are inconsistent or panic.
use std::cmp::Ordering;

/// A multiplicative generator, the same numbers on each run.
struct Numbers(u64);

impl Numbers {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        self.0 >> 24
    }
}

fn sum(values: impl Iterator<Item = u64>) -> u64 {
    values.fold(17, |sum, v| sum.wrapping_mul(31).wrapping_add(v))
}

macro_rules! check {
    ($numbers:expr, $($t:ty),*) => { $(
        for len in (0..70).chain([100, 500, 3000]) {
            for modulus in [1, 2, 7, 1000, u64::MAX] {
                let original: Vec<$t> = (0..len).map(|_| ($numbers.next() % modulus) as $t).collect();
                let mut stable = original.clone();
                stable.sort();
                let mut v = original.clone();
                v.sort_unstable();
                assert_eq!(v, stable, "{} of {len}", stringify!($t));
                v.sort_unstable();
                assert_eq!(v, stable);
                v.sort_unstable_by(|a, b| b.cmp(a));
                stable.reverse();
                assert_eq!(v, stable);
                v.sort_unstable();
                stable.reverse();
                assert_eq!(v, stable);
                let mut keyed = original.clone();
                keyed.sort_unstable_by_key(|v| (*v as u64) % 10);
                assert!(keyed.is_sorted_by_key(|v| (*v as u64) % 10));
                keyed.sort_unstable();
                assert_eq!(keyed, stable);
            }
        }
    )* };
}

fn main() {
    let mut numbers = Numbers(1);
    check!(numbers, u8, i8, u16, i16, u32, i32, u64, i64, usize, u128);

    let mut floats: Vec<f64> = (0..400).map(|_| numbers.next() as f64 - 5e11).collect();
    floats.extend([f64::NAN, -0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY, -f64::NAN]);
    floats.sort_unstable_by(|a, b| a.total_cmp(b));
    assert!(floats.is_sorted_by(|a, b| a.total_cmp(b) != Ordering::Greater));
    println!("{:x}", sum(floats.iter().map(|f| f.to_bits())));

    let mut chars: Vec<char> = "the quick brown fox jumps over the lazy dog".chars().collect();
    chars.sort_unstable();
    println!("{}", chars.iter().collect::<String>());
    let mut flags: Vec<bool> = (0..50).map(|_| numbers.next() % 3 == 0).collect();
    let set = flags.iter().filter(|b| **b).count();
    flags.sort_unstable();
    assert!(flags.iter().rev().take(set).all(|b| *b) && !flags[..50 - set].contains(&true));

    // Values with a destructor, and wide ones, keep another way.
    let mut names: Vec<String> = (0..300).map(|_| (numbers.next() % 500).to_string()).collect();
    names.sort_unstable();
    assert!(names.is_sorted());
    let mut wide: Vec<[u64; 5]> = (0..300).map(|_| [numbers.next() % 9, 1, 2, 3, numbers.next()]).collect();
    wide.sort_unstable();
    assert!(wide.is_sorted());

    // An inconsistent order may leave any order, and may panic, but it keeps
    // the values.
    for len in [5, 20, 33, 200] {
        let original: Vec<u32> = (0..len).map(|_| numbers.next() as u32 % 100).collect();
        let mut state = 0u32;
        let orders = [Ordering::Less, Ordering::Greater, Ordering::Equal];
        let mut v = original.clone();
        let mut sort = || {
            v.sort_unstable_by(|_, _| {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                orders[(state >> 16) as usize % 3]
            });
        };
        #[cfg(panic = "unwind")]
        let _ = {
            std::panic::set_hook(Box::new(|_| ()));
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut sort))
        };
        #[cfg(not(panic = "unwind"))]
        if len <= 20 {
            sort();
        }
        let mut expected = original;
        v.sort();
        expected.sort();
        assert_eq!(v, expected);
    }

    #[cfg(panic = "unwind")]
    for (len, limit) in [(6, 3), (20, 30), (40, 50), (200, 700), (2000, 9000)] {
        let original: Vec<u32> = (0..len).map(|_| numbers.next() as u32 % 100).collect();
        let mut v = original.clone();
        let mut calls = 0;
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            v.sort_unstable_by(|a, b| {
                calls += 1;
                if calls == limit {
                    panic!("enough");
                }
                a.cmp(b)
            });
        }));
        assert!(caught.is_err());
        let mut expected = original;
        v.sort();
        expected.sort();
        assert_eq!(v, expected, "each value is still there once");
    }
    println!("sorted");
}
