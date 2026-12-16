// Every comparison of floats, pairs and triples over values that include NaN,
// both zeros and the ends of each range. Plain elements are compared at once,
// others one by one, and the answers are the same.

use std::cell::Cell;
use std::cmp::Ordering;

struct Digest(u64, u32);

impl Digest {
    fn add(&mut self, value: u64) {
        self.0 = (self.0 ^ value).wrapping_mul(0x100_0000_01b3);
        self.1 += 1;
    }

    fn partial<T: PartialOrd>(&mut self, values: &[T]) {
        for a in values {
            for b in values {
                let ordering = a.partial_cmp(b);
                self.add(match ordering {
                    Some(Ordering::Less) => 1,
                    Some(Ordering::Equal) => 2,
                    Some(Ordering::Greater) => 3,
                    None => 4,
                });
                assert_eq!(a < b, ordering == Some(Ordering::Less));
                assert_eq!(a > b, ordering == Some(Ordering::Greater));
                assert_eq!(a <= b, matches!(ordering, Some(Ordering::Less | Ordering::Equal)));
                assert_eq!(a >= b, matches!(ordering, Some(Ordering::Greater | Ordering::Equal)));
                assert_eq!(a == b, ordering == Some(Ordering::Equal));
            }
        }
    }

    fn total<T: Ord + Clone>(&mut self, values: &[T]) {
        self.partial(values);
        for a in values {
            for b in values {
                assert_eq!(Some(a.cmp(b)), a.partial_cmp(b));
                assert!(a.clone().max(b.clone()) >= a.clone().min(b.clone()));
            }
        }
        let mut sorted = values.to_vec();
        sorted.sort();
        assert!(sorted.is_sorted());
        sorted.reverse();
        sorted.sort_unstable();
        assert!(sorted.is_sorted());
    }
}

fn pairs<A: Clone, B: Clone>(a: &[A], b: &[B]) -> Vec<(A, B)> {
    a.iter().flat_map(|a| b.iter().map(|b| (a.clone(), b.clone()))).collect()
}

fn triples<A: Clone, B: Clone, C: Clone>(a: &[A], b: &[B], c: &[C]) -> Vec<(A, B, C)> {
    pairs(a, b).into_iter().flat_map(|(a, b)| c.iter().map(move |c| (a.clone(), b.clone(), c.clone()))).collect()
}

/// Counts how often it is compared, which a pair must not do once its first
/// elements differ.
#[derive(Clone)]
struct Counted<'a>(u32, &'a Cell<u32>);

impl PartialEq for Counted<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.partial_cmp(other) == Some(Ordering::Equal)
    }
}
impl PartialOrd for Counted<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.1.set(self.1.get() + 1);
        self.0.partial_cmp(&other.0)
    }
}

fn main() {
    let f64s = [f64::NEG_INFINITY, -1.5, -0.0, 0.0, f64::MIN_POSITIVE, 2.0, f64::INFINITY, f64::NAN, -f64::NAN];
    let f32s = [-3.0f32, -0.0, 0.0, f32::MAX, f32::NAN];
    let i64s = [i64::MIN, -1, 0, 1, i64::MAX];
    let u8s = [0u8, 1, 127, 128, 255];
    let wide = [0u128, u64::MAX as u128, 1 << 64, u128::MAX];
    let chars = ['\0', 'a', 'é', char::MAX];
    let texts = ["", "a", "ab", "b"].map(String::from);

    let mut digest = Digest(0xcbf2_9ce4_8422_2325, 0);
    digest.partial(&f64s);
    digest.partial(&f32s);
    digest.partial(&pairs(&f64s, &f64s));
    digest.partial(&pairs(&f32s, &i64s));
    digest.partial(&pairs(&i64s, &f64s));
    digest.partial(&triples(&f32s, &u8s, &f64s[5..]));
    digest.partial(&triples(&u8s, &f32s, &f32s));
    digest.partial(&pairs(&texts, &f64s));
    digest.total(&pairs(&i64s, &u8s));
    digest.total(&pairs(&wide, &wide));
    digest.total(&pairs(&chars, &[false, true]));
    digest.total(&pairs(&texts, &u8s));
    digest.total(&pairs(&u8s, &texts));
    digest.total(&triples(&i64s, &u8s, &chars));
    digest.total(&triples(&[false, true], &wide, &i64s));
    digest.total(&triples(&u8s, &texts, &u8s));
    println!("{:x} {}", digest.0, digest.1);

    let calls = Cell::new(0);
    let counted = |first: u32, second: u32| (first, Counted(second, &calls));
    println!("{} {}", counted(1, 2) < counted(2, 1), calls.get());
    println!("{} {}", counted(1, 2) < counted(1, 3), calls.get());
    println!("{} {}", counted(3, 2) >= counted(2, 3), calls.get());
}
