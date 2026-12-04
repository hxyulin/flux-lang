// Multiplication with an overflow check, filled vectors, and collecting from
// iterators that say how many items they have.

use std::cell::Cell;
use std::hint::black_box;
use std::panic::{AssertUnwindSafe, catch_unwind};

macro_rules! products {
    ($($t:ident)*) => { $({
        let values = [
            0, 1, 2, 3, 7, 10, <$t>::MAX, <$t>::MAX - 1, <$t>::MAX / 2, <$t>::MAX / 2 + 1,
            <$t>::MAX / 3, <$t>::MIN, <$t>::MIN + 1, <$t>::MIN / 2, <$t>::MAX / 10,
            (1 as $t) << (<$t>::BITS / 2), ((1 as $t) << (<$t>::BITS / 2)) - 1,
            (0 as $t).wrapping_sub(1), (0 as $t).wrapping_sub(2),
        ];
        let mut hash = 0u64;
        let mut overflows = 0;
        for a in values {
            for b in values {
                let (value, over) = black_box(a).overflowing_mul(black_box(b));
                assert_eq!(value, a.wrapping_mul(b));
                assert_eq!(a.checked_mul(b), if over { None } else { Some(value) });
                overflows += over as u32;
                hash = hash.wrapping_mul(31).wrapping_add(value as u64 ^ over as u64);
            }
        }
        println!("{} {overflows} {hash:x}", stringify!($t));
    })* };
}

const PRODUCT: Option<u64> = 4_000_000_000u64.checked_mul(4_000_000_000);
const TOO_LARGE: Option<u64> = 5_000_000_000u64.checked_mul(5_000_000_000);

fn fill<T: Clone + PartialEq + std::fmt::Debug>(value: T) {
    for n in [0, 1, 5] {
        let v = vec![value.clone(); n];
        assert!(v.len() == n && v.iter().all(|x| format!("{x:?}") == format!("{value:?}")));
    }
    let mut v = vec![value.clone()];
    v.resize(4, value.clone());
    println!("{v:?}");
}

fn sieve(n: usize) -> usize {
    let mut s = vec![true; n];
    let mut i = 2;
    while i * i < n {
        if s[i] {
            let mut j = i * i;
            while j < n {
                s[j] = false;
                j += i;
            }
        }
        i += 1;
    }
    s.iter().skip(2).filter(|x| **x).count()
}

struct Counted<'a>(&'a Cell<i32>, u32);
impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[inline(never)]
fn collect(v: &[u32]) -> Vec<u32> {
    v.iter().map(|x| x ^ 5).collect()
}

#[inline(never)]
fn extend(out: &mut Vec<u32>, v: &[u32]) {
    out.extend(v.iter().map(|x| x + 1));
}

#[inline(never)]
fn collect_range(n: u32) -> Vec<u64> {
    (0..n).map(|x| x as u64 * 3).collect()
}

#[inline(never)]
fn collect_signed(n: i32) -> Vec<i32> {
    (0..n).map(|x| x - 7).collect()
}

fn main() {
    products!(i8 i16 i32 i64 i128 isize u8 u16 u32 u64 u128 usize);
    println!("{PRODUCT:?} {TOO_LARGE:?} {:?}", "300".parse::<u8>().is_err());

    fill(0u8);
    fill(7i8);
    fill(0x0101u16);
    fill(0x0102u16);
    fill(-1i32);
    fill(0xabab_abab_u32);
    fill(1u32 << 24);
    fill(u64::MAX);
    fill(0x0707_0707_0707_0708u64);
    fill(0u128);
    fill(1u128 << 100);
    fill(-1i128);
    fill(0.0f64);
    fill(-0.0f64);
    fill(1.5f32);
    fill(-0.0f32);
    fill(true);
    fill(false);
    fill('a');
    fill('\0');
    fill(String::from("x"));
    fill(());

    println!("{} {}", sieve(2), sieve(10_000));
    let bytes: Vec<u8> = (0..1000u32).map(|x| (x * 7) as u8).collect();
    let mut seen = 0;
    let odd = bytes.iter().filter(|x| { seen += 1; **x % 2 == 1 }).count();
    println!("{odd} {seen}");

    for n in [0usize, 1, 3, 4, 15, 16, 17, 100] {
        let v: Vec<u32> = (0..n as u32).collect();
        let mut w = collect(&v);
        assert_eq!((w.len(), w.capacity()), (n, n));
        extend(&mut w, &v);
        extend(&mut w, &v[..n / 2]);
        let sum: u64 = w.iter().map(|x| *x as u64).sum();
        let r = collect_range(n as u32);
        println!("{} {sum} {} {:?}", w.len(), r.len(), r.last());
        println!("{:?}", collect_signed(n as i32 - 4).last());
    }
    println!("{}", (0..5).map(|_| ()).collect::<Vec<()>>().len());

    // Items collected before a panic are dropped, once each.
    let drops = Cell::new(0);
    let mut kept = vec![Counted(&drops, 100)];
    let result = catch_unwind(AssertUnwindSafe(|| {
        kept.extend((0..10).map(|i| if i == 6 { panic!("six") } else { Counted(&drops, i) }));
    }));
    println!("{} {} {}", result.is_err(), kept.len(), drops.get());
    println!("{}", kept.iter().map(|x| x.1).sum::<u32>());
    drop(kept);
    println!("{}", drops.get());
    let result = catch_unwind(AssertUnwindSafe(|| {
        (0..10).map(|i| if i == 4 { panic!("four") } else { Counted(&drops, i) }).collect::<Vec<_>>()
    }));
    println!("{} {}", result.is_err(), drops.get());
}
