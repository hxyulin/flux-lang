//! Fills, copies, vector loops, sorts and text conversions that the library
//! does in bulk.
use std::hint::black_box;
use std::sync::atomic::{AtomicU32, Ordering};

static DROPS: AtomicU32 = AtomicU32::new(0);

struct Counted(usize);

impl Drop for Counted {
    fn drop(&mut self) {
        DROPS.fetch_add(self.0 as u32, Ordering::Relaxed);
    }
}

#[inline(never)]
fn scale_add(out: &mut [f32], from: &[f32], by: f32) {
    for (o, f) in out.iter_mut().zip(from) {
        *o += by * f;
    }
}

#[inline(never)]
fn multiply(a: &[f32], b: &[f32], c: &mut [f32], n: usize) {
    for i in 0..n {
        for k in 0..n {
            let x = a[i * n + k];
            for (c, b) in c[i * n..(i + 1) * n].iter_mut().zip(&b[k * n..(k + 1) * n]) {
                *c += x * b;
            }
        }
    }
}

fn repeats(n: u8) {
    let bytes = [n; 100];
    let zeros = [0u64; 33];
    let words = [0x0102_0304u32; 20];
    let negative = [-0.0f64; 12];
    let pairs = [(0u8, 0u32); 10];
    let none = [None::<u32>; 11];
    let some = [Some(0u32); 11];
    let nested = [[n; 3]; 12];
    println!("{} {} {}", bytes.iter().map(|&b| b as u32).sum::<u32>(), zeros.iter().sum::<u64>(), words[19]);
    println!("{} {:?} {:?} {:?} {:?}", negative.iter().all(|x| x.is_sign_negative()), pairs[9], none[10], some[10], nested[11]);
}

fn main() {
    repeats(black_box(3));
    for n in [0, 1, 3, 4, 7, 8, 15, 16, 33] {
        let from: Vec<f32> = (0..n).map(|x| x as f32).collect();
        let mut out = vec![1.0; n + 1];
        scale_add(&mut out, &from, black_box(2.0));
        println!("{out:?}");
    }
    let n = 19;
    let a: Vec<f32> = (0..n * n).map(|x| (x % 17) as f32).collect();
    let b: Vec<f32> = (0..n * n).map(|x| (x % 13) as f32).collect();
    let mut c = vec![0.0; n * n];
    multiply(&a, &b, &mut c, n);
    println!("{} {} {}", c[0], c[n], c.iter().sum::<f32>());

    let mut values: Vec<u16> = (0..20).collect();
    values.copy_within(0..10, 5);
    println!("{values:?}");
    values.copy_within(5..15, 2);
    values.copy_within(.., 0);
    values.resize(24, 0x1234);
    println!("{values:?}");
    values.resize(3, 9);
    values.resize(5, 9);
    println!("{values:?}");
    let mut names = vec![String::from("a")];
    names.resize(3, "b".repeat(2));
    println!("{names:?}");

    let counted: [Counted; 5] = std::array::from_fn(Counted);
    println!("{}", counted.iter().map(|c| c.0).sum::<usize>());
    drop(counted);
    println!("{}", DROPS.load(Ordering::Relaxed));

    let mut seed = 88172645463325252u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut numbers: Vec<i32> = (0..500).map(|_| next() as i32).collect();
    let mut pairs: Vec<(u8, usize)> = (0..500).map(|i| ((next() % 8) as u8, i)).collect();
    numbers.sort();
    pairs.sort_by_key(|pair| pair.0);
    println!("{} {}", numbers.is_sorted(), pairs.is_sorted());
    println!("{:?} {:?}", numbers[0], pairs[499]);

    for value in [0u128, 9, 10, 0xff, u64::MAX as u128, u64::MAX as u128 + 1, u128::MAX] {
        let value = black_box(value);
        println!("{value:x} {value:X} {value:o} {value:b} {value:#x} {value:#06x}");
    }
    println!("{:x} {:x} {:o} {:b}", -1i8, i64::MIN, -5i32, -5i8);
    let text = "Straße ŉ ǰ ﬁ \u{85}\u{A0}\u{2003}x\u{3000} İstanbul ΑΣ 𐐨";
    println!("{} {}", text.to_uppercase(), text.to_lowercase());
    println!("{:?}", text.split_whitespace().collect::<Vec<_>>());
    let spaces = (0..=char::MAX as u32).filter_map(char::from_u32).filter(|c| c.is_whitespace());
    println!("{:?}", spaces.map(|c| c as u32).collect::<Vec<_>>());
    println!("{:?}", text.char_indices().rev().map(|(i, c)| (i, c.len_utf8())).collect::<Vec<_>>());
}
