// Sorting inputs of every shape and length, past the 20 elements up to
// which insertion sorts them.

use std::cell::Cell;
use std::cmp::Reverse;

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn pattern(kind: usize, len: usize, random: &mut Random) -> Vec<u64> {
    let n = len as u64;
    (0..n)
        .map(|i| match kind {
            0 => random.next(),
            1 => i,
            2 => n - i,
            3 => random.next() % 4,
            4 => 7,
            5 => i % 32,
            6 => if i < n / 2 { i } else { n - i },
            7 => i / 5 * 2 + (random.next() % 50 == 0) as u64 * 1000,
            8 => (n - i) / 3,
            _ => if i % 2 == 0 { i } else { random.next() % (n + 1) },
        })
        .collect()
}

fn main() {
    let mut random = Random(88172645463325252);
    let mut digest = 0u64;
    for len in (0..70).chain([100, 127, 128, 129, 500, 1023, 4096, 4097, 20000]) {
        for kind in 0..10 {
            let input = pattern(kind, len, &mut random);

            // Stable: the positions of equal keys ascend.
            let mut pairs: Vec<(u64, usize)> = input.iter().copied().zip(0..).collect();
            pairs.sort_by_key(|pair| pair.0);
            assert!(pairs.is_sorted(), "stable {len} {kind}");
            pairs.sort_by(|a, b| b.0.cmp(&a.0));
            assert!(pairs.is_sorted_by_key(|pair| (Reverse(pair.0), pair.1)), "{len} {kind}");

            let mut unstable: Vec<(u64, usize)> = input.iter().copied().zip(0..).collect();
            unstable.sort_unstable_by_key(|pair| pair.0);
            assert!(unstable.is_sorted_by_key(|pair| pair.0), "unstable {len} {kind}");
            unstable.sort_unstable();
            pairs.sort();
            assert!(unstable == pairs, "{len} {kind}");

            let mut texts: Vec<String> = input.iter().map(|x| format!("{x:x}")).collect();
            texts.sort_unstable();
            assert!(texts.is_sorted());
            let mut again: Vec<String> = input.iter().map(|x| format!("{x:x}")).collect();
            again.sort();
            assert!(texts == again, "texts {len} {kind}");

            let mut bytes: Vec<u8> = input.iter().map(|&x| x as u8).collect();
            bytes.sort_unstable_by(|a, b| b.cmp(a));
            let mut wide: Vec<[u64; 9]> = input.iter().map(|&x| [x; 9]).collect();
            wide.sort();
            assert!(bytes.is_sorted_by(|a, b| a >= b) && wide.is_sorted(), "{len} {kind}");
            for x in wide.iter().map(|x| x[8]).chain(bytes.iter().map(|&x| x as u64)) {
                digest = (digest ^ x).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    println!("{digest:x}");

    // Zero-sized elements are never compared.
    let calls = Cell::new(0);
    let mut units = [(); 50];
    units.sort_by(|_, _| {
        calls.set(calls.get() + 1);
        std::cmp::Ordering::Greater
    });
    units.sort_unstable_by_key(|_| calls.set(calls.get() + 1));
    println!("{}", calls.get());

    // What a comparison changes in an element stays changed.
    let mut counted: Vec<(u32, Cell<u32>)> = (0..300).map(|i| (i * 7 % 300, Cell::new(0))).collect();
    let total = Cell::new(0);
    let mut compare = |a: &(u32, Cell<u32>), b: &(u32, Cell<u32>)| {
        a.1.set(a.1.get() + 1);
        b.1.set(b.1.get() + 1);
        total.set(total.get() + 2);
        a.0.cmp(&b.0)
    };
    counted.sort_by(&mut compare);
    println!("{}", counted.iter().map(|x| x.1.get()).sum::<u32>() == total.get());
    counted.reverse();
    counted.swap(3, 200);
    counted.sort_unstable_by(&mut compare);
    println!("{}", counted.iter().map(|x| x.1.get()).sum::<u32>() == total.get());
}
