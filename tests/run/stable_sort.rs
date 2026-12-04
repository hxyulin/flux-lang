// The stable sort over patterns and lengths on both sides of each limit:
// order, stability, and comparisons that change the elements.
use std::cell::Cell;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn pattern(kind: usize, len: usize, rng: &mut Rng) -> Vec<(u32, u32)> {
    (0..len as u32)
        .map(|i| {
            let n = len as u32;
            let key = match kind {
                0 => rng.next() as u32,
                1 => rng.next() as u32 % 4,
                2 => i,
                3 => n - i,
                4 => i % 100,
                5 => if i % 50 == 0 { rng.next() as u32 } else { i },
                6 => if i < n / 2 { i } else { n - i },
                7 => 7,
                8 => if i < n / 3 { rng.next() as u32 % n } else { i },
                _ => (i / 64) ^ (i % 64).wrapping_mul(rng.next() as u32 & 1),
            };
            (key, i)
        })
        .collect()
}

fn main() {
    let mut rng = Rng(88172645463325252);
    let mut hash = 0u64;
    for len in [0, 1, 2, 3, 19, 20, 21, 22, 31, 41, 63, 64, 65, 127, 129, 500, 1000, 4096, 4097, 20000] {
        for kind in 0..10 {
            let mut v = pattern(kind, len, &mut rng);
            let original = v.clone();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            assert!(v.windows(2).all(|w| w[0] < w[1]), "{len} {kind}");
            for &(key, at) in &v {
                assert_eq!(original[at as usize].0, key);
                hash = hash.wrapping_mul(31).wrapping_add(key as u64 ^ at as u64);
            }
            let mut names: Vec<String> = original.iter().map(|x| format!("{:x}", x.0)).collect();
            names.sort();
            assert!(names.windows(2).all(|w| w[0] <= w[1]));
            assert_eq!(names.len(), len);
        }
    }
    println!("{hash}");

    // Changes made through a cell are kept.
    let mut v: Vec<(u64, Cell<u64>)> = (0..3000).map(|_| (rng.next(), Cell::new(0))).collect();
    let compared = Cell::new(0u64);
    v.sort_by(|a, b| {
        compared.set(compared.get() + 2);
        a.1.set(a.1.get() + 1);
        b.1.set(b.1.get() + 1);
        a.0.cmp(&b.0)
    });
    println!("{}", v.iter().map(|x| x.1.get()).sum::<u64>() == compared.get());

    let mut units = vec![(); 1000];
    units.sort_by(|_, _| std::cmp::Ordering::Less);
    let mut keyed: Vec<i64> = (0..5000).map(|_| rng.next() as i64 >> 40).collect();
    keyed.sort_by_key(|x| x.abs());
    println!("{} {}", units.len(), keyed.windows(2).all(|w| w[0].abs() <= w[1].abs()));
}
