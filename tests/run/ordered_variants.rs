//! Orders of structs with many fields and of enums with fields, which release
//! builds compute without a branch: every pair of the values is compared in
//! every way.

use std::cell::Cell;
use std::cmp::{Ordering, Reverse};
use std::convert::Infallible;
use std::fmt::Debug;
use std::hint::black_box;

/// Prints how each two of `values` compare, as digits for `<`, `<=`, `>`,
/// `>=`, `==` and `partial_cmp`.
fn pairs<T: PartialOrd + Debug>(name: &str, values: &[T]) {
    println!("{name}: {values:?}");
    for a in values {
        let mut line = String::new();
        for b in black_box(values) {
            let bits = (a < b) as u32
                | ((a <= b) as u32) << 1
                | ((a > b) as u32) << 2
                | ((a >= b) as u32) << 3
                | ((a == b) as u32) << 4
                | ((a != b) as u32) << 5;
            let order = match a.partial_cmp(b) {
                None => 'n',
                Some(Ordering::Less) => 'l',
                Some(Ordering::Equal) => 'e',
                Some(Ordering::Greater) => 'g',
            };
            line.push_str(&format!(" {bits:02x}{order}"));
        }
        println!("{line}");
    }
}

/// The same, and sorts them in four ways.
fn orders<T: Ord + Copy + Debug>(name: &str, values: &[T]) {
    pairs(name, values);
    let mut many: Vec<T> = (0..200).map(|i| values[i * i % 211 % values.len()]).collect();
    let mut reversed = many.clone();
    many.sort_unstable();
    assert!(many.windows(2).all(|w| w[0] <= w[1]));
    reversed.sort_by(|a, b| b.cmp(a));
    assert!(many.iter().rev().eq(reversed.iter()));
    reversed.sort_by_key(|&v| Reverse(v));
    assert!(many.iter().rev().eq(reversed.iter()));
    reversed.sort();
    assert!(many == reversed);
    println!("{:?} {:?} {:?}", many.first(), many.last(), values.iter().max());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Eight(i8, u8, i16, char, bool, u32, i64, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Ten(u8, u8, u8, u8, u8, u8, u8, u8, u8, i8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Num(u32),
    Wide(u64),
    Pair(i16, u16),
    None,
    Deep { at: (i8, i32), last: bool },
    Text(char),
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
enum Real {
    Single(f32),
    Two(f64, u8),
    Unit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(i8)]
enum Signed {
    Last(u8) = 5,
    First(u8) = -7,
    Middle(i32) = 0,
}

/// Its second variant can't exist but has a place for its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Partly {
    Small(u8),
    #[allow(dead_code)]
    Never(u64, Infallible),
    Other(i8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Alone {
    Only(u16, i16),
}

/// What it borrows can only be read once its variant is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Borrowed<'a> {
    Number(usize),
    Reference(&'a u32),
    Slice(&'a [u8]),
    Nested(Option<u8>, Option<&'a i32>),
}

/// Comparing it changes it.
#[derive(Debug)]
enum Counted {
    Number(u8),
    Count(Cell<u8>),
}
impl PartialEq for Counted {
    fn eq(&self, other: &Counted) -> bool {
        self.partial_cmp(other) == Some(Ordering::Equal)
    }
}
impl PartialOrd for Counted {
    fn partial_cmp(&self, other: &Counted) -> Option<Ordering> {
        match (self, other) {
            (Counted::Number(a), Counted::Number(b)) => a.partial_cmp(b),
            (Counted::Count(a), Counted::Number(b)) => {
                a.set(a.get() + 1);
                a.get().partial_cmp(b)
            }
            (Counted::Number(a), Counted::Count(b)) => {
                b.set(b.get() + 1);
                a.partial_cmp(&b.get())
            }
            (Counted::Count(a), Counted::Count(b)) => {
                a.set(a.get() + 1);
                a.get().partial_cmp(&b.get())
            }
        }
    }
}

fn eight() -> Vec<Eight> {
    let first = Eight(0, 1, 2, 'c', false, 4, 5, 6);
    vec![
        first,
        Eight { 0: -1, ..first },
        Eight { 0: 1, ..first },
        Eight { 1: 0, ..first },
        Eight { 2: -2, ..first },
        Eight { 3: '\u{10ffff}', ..first },
        Eight { 4: true, ..first },
        Eight { 5: u32::MAX, ..first },
        Eight { 6: i64::MIN, ..first },
        Eight { 7: u64::MAX, ..first },
    ]
}

fn main() {
    orders("eight", &eight());
    let ten = Ten(1, 1, 1, 1, 1, 1, 1, 1, 1, 1);
    orders("ten", &[ten, Ten { 8: 2, 9: -1, ..ten }, Ten { 9: -1, ..ten }, Ten { 0: 0, ..ten }]);
    let key = [
        Key::Num(7),
        Key::Num(u32::MAX),
        Key::Wide(7),
        Key::Wide(u64::MAX),
        Key::Pair(-1, 9),
        Key::Pair(1, 0),
        Key::Pair(1, 3),
        Key::None,
        Key::Deep { at: (-1, 2), last: true },
        Key::Deep { at: (-1, 2), last: false },
        Key::Deep { at: (3, -2), last: false },
        Key::Text('a'),
        Key::Text('é'),
    ];
    orders("key", &key);
    let nan = f32::NAN;
    let real = [
        Real::Single(1.5),
        Real::Single(nan),
        Real::Single(0.0),
        Real::Single(-0.0),
        Real::Two(0.0, 2),
        Real::Two(-0.0, 1),
        Real::Two(f64::NAN, 1),
        Real::Unit,
    ];
    pairs("real", &real);
    orders(
        "signed",
        &[Signed::Last(1), Signed::First(200), Signed::First(3), Signed::Middle(-4), Signed::Middle(4)],
    );
    orders("partly", &[Partly::Small(200), Partly::Small(3), Partly::Other(-3), Partly::Other(3)]);
    println!("{}", size_of::<Partly>() >= 8);
    orders("alone", &[Alone::Only(3, -1), Alone::Only(3, 1), Alone::Only(1, 5)]);
    let (one, two, minus) = (1, 2, -3);
    let borrowed = [
        Borrowed::Number(3),
        Borrowed::Number(usize::MAX),
        Borrowed::Reference(&two),
        Borrowed::Reference(&one),
        Borrowed::Slice(b"flux"),
        Borrowed::Slice(b"flu"),
        Borrowed::Nested(None, Some(&minus)),
        Borrowed::Nested(Some(0), None),
        Borrowed::Nested(None, None),
    ];
    orders("borrowed", &borrowed);
    orders("option", &[None, Some(3u32), Some(0), Some(u32::MAX)]);
    orders("result", &[Ok::<i32, u64>(3), Ok(-3), Err(3), Err(u64::MAX)]);
    orders("triple", &[(3u8, -1i32, 'x'), (3, 1, 'a'), (3, -1, 'y'), (2, 9, 'z')]);
    let counted = [Counted::Number(4), Counted::Count(Cell::new(0)), Counted::Count(Cell::new(9))];
    pairs("counted", &counted);
    println!("{counted:?}");
}
