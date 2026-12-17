// Derived and written comparisons of structs whose fields are read at once in
// an optimized build, with every operator, over values that include NaN. What
// a comparison may not read or call early keeps its order.

use std::cell::Cell;
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Pair {
    a: u32,
    b: i8,
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
struct Mixed {
    x: f64,
    inner: Pair,
    flag: bool,
    last: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Many(u8, u16, u32, u64, i8, i64, char, bool);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Wide {
    high: u128,
    low: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Both<A, B> {
    first: A,
    second: B,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Shape {
    Point,
    Line(u32),
    Area(u32, u64),
    Named { id: i16, pair: Pair },
}

/// The larger cost comes first, then the smaller node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    cost: u32,
    node: u32,
}
impl Ord for State {
    fn cmp(&self, other: &Self) -> Ordering {
        other.cost.cmp(&self.cost).then_with(|| self.node.cmp(&other.node))
    }
}
impl PartialOrd for State {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Only `Some` has a value to read, and only `len` elements are there.
#[derive(Clone, Copy)]
struct Few<'a> {
    len: usize,
    start: Option<&'a u32>,
}
impl PartialEq for Few<'_> {
    fn eq(&self, other: &Self) -> bool {
        if self.len != other.len || self.len == 0 {
            return self.len == other.len;
        }
        match (self.start, other.start) {
            (Some(a), Some(b)) => *a == *b,
            (None, None) => true,
            _ => false,
        }
    }
}

/// Reading the pointer is always fine, reading what it points to is not.
struct Raw {
    len: usize,
    at: *const u32,
}
impl PartialEq for Raw {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && (self.len == 0 || unsafe { *self.at == *other.at })
    }
}

/// A comparison that changes what it compares.
struct Counter {
    reads: Cell<u32>,
    id: u32,
}
impl PartialEq for Counter {
    fn eq(&self, other: &Self) -> bool {
        self.reads.set(self.reads.get() + 1);
        self.id == other.id && self.reads.get() != other.reads.get()
    }
}

struct Digest(u64, u32);

impl Digest {
    fn add(&mut self, value: u64) {
        self.0 = (self.0 ^ value).wrapping_mul(0x100_0000_01b3);
        self.1 += 1;
    }

    #[inline(never)]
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
                assert_eq!(&&a < &&b, ordering == Some(Ordering::Less));
            }
        }
    }

    #[inline(never)]
    fn total<T: Ord + Copy>(&mut self, values: &[T]) {
        self.partial(values);
        for a in values {
            for b in values {
                assert_eq!(Some(a.cmp(b)), a.partial_cmp(b));
                assert_eq!(b.cmp(a), a.cmp(b).reverse());
            }
        }
        let mut sorted = values.to_vec();
        sorted.sort();
        assert!(sorted.is_sorted());
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        assert!(sorted.iter().rev().is_sorted());
    }
}

fn main() {
    let words = [0u32, 1, 7, u32::MAX];
    let bytes = [i8::MIN, -1, 0, 3];
    let floats = [f64::NEG_INFINITY, -0.0, 0.0, 2.5, f64::NAN];
    let mut pairs = Vec::new();
    for a in words {
        for b in bytes {
            pairs.push(Pair { a, b });
        }
    }
    let mut mixed = Vec::new();
    for x in floats {
        for &inner in &pairs[2..6] {
            for flag in [false, true] {
                for last in [-1.0, f32::NAN] {
                    mixed.push(Mixed { x, inner, flag, last });
                }
            }
        }
    }
    let many: Vec<Many> = (0..60u32)
        .map(|i| {
            let bit = |n: u32| i >> n & 1;
            let last = ['a', 'b'][bit(0) as usize];
            Many(bit(5) as u8, bit(4) as u16, 0, bit(3) as u64, -(bit(2) as i8), bit(1) as i64, last, i % 3 == 0)
        })
        .collect();
    let wide: Vec<Wide> = [0, 1, 1 << 64, u128::MAX]
        .into_iter()
        .flat_map(|high| [0, u64::MAX].map(|low| Wide { high, low }))
        .collect();
    let both: Vec<_> = pairs[..6].iter().flat_map(|&first| [true, false].map(|second| Both { first, second })).collect();
    let texts: Vec<_> = ["", "a", "b"].iter().flat_map(|&first| words.map(|second| Both { first, second })).collect();
    let mut shapes = vec![Shape::Point];
    for a in words {
        shapes.push(Shape::Line(a));
        shapes.push(Shape::Area(a, 5));
        shapes.push(Shape::Area(3, a as u64));
        shapes.push(Shape::Named { id: a as i16, pair: pairs[a as usize % 9] });
    }
    let states: Vec<_> = words.iter().flat_map(|&cost| words.map(|node| State { cost, node })).collect();

    let mut digest = Digest(0xcbf2_9ce4_8422_2325, 0);
    digest.total(&pairs);
    digest.partial(&mixed);
    digest.total(&many);
    digest.total(&wide);
    digest.total(&both);
    digest.total(&texts);
    digest.total(&shapes);
    digest.total(&states);
    println!("{:x} {}", digest.0, digest.1);

    let (one, two) = (1, 2);
    let few = [(0, None), (0, Some(&one)), (1, Some(&one)), (1, Some(&two)), (1, None)].map(|(len, start)| Few { len, start });
    for a in &few {
        println!("{:?}", few.map(|b| *a == b));
    }
    let raw = [(0, std::ptr::null()), (0, 8 as *const u32), (1, &raw const one), (1, &raw const two)].map(|(len, at)| Raw { len, at });
    for a in &raw {
        println!("{:?}", raw.each_ref().map(|b| a == b));
    }
    let counters = [3, 3, 4].map(|id| Counter { reads: Cell::new(0), id });
    for a in &counters {
        println!("{:?} {}", counters.each_ref().map(|b| a == b), a.reads.get());
    }
}
