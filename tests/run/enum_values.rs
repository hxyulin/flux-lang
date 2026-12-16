//! Loads, stores, joins and calls of enums whose variants place different
//! fields at the same and at different offsets, with and without a niche.
use std::hint::black_box;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Number { PosInt(u64), NegInt(i64), Float(f64) }

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mixed { None, Byte(u8), Half(u8, u16), Wide(u32, u64), Real(u8, f32, f64), Flag(bool, char) }

#[derive(Clone, Debug, PartialEq)]
enum Value { Null, Bool(bool), Number(Number), Text(String), Array(Vec<Value>), Pair(Box<Value>, Box<Value>) }

#[derive(Clone, Copy, Debug, PartialEq)]
enum Nested { Left(Option<Number>, u8), Right(u8, Option<u32>), Both(Mixed, i8) }

#[derive(Clone, Copy, Debug, PartialEq)]
enum Slices<'a> { Str(&'a str), Bytes(&'a [u8], usize), Pointer(&'a u32), Empty }

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u8)]
enum Tagged { A(u32) = 3, B(f32) = 200, C { low: u8, high: u64 } = 7, D = 9 }

#[derive(Clone, Copy, Debug, PartialEq)]
enum Wide { Int(u128), Two(u64, u64), Small(u16) }

#[inline(never)]
fn number(i: u64) -> Number {
    match i % 3 { 0 => Number::PosInt(i), 1 => Number::NegInt(-(i as i64)), _ => Number::Float(i as f64 / 4.0) }
}
#[inline(never)]
fn mixed(i: u64) -> Mixed {
    match i % 6 {
        0 => Mixed::None,
        1 => Mixed::Byte(i as u8),
        2 => Mixed::Half(i as u8, !(i as u16)),
        3 => Mixed::Wide(i as u32 ^ 0xdead_beef, i.wrapping_mul(0x9e37_79b9_7f4a_7c15)),
        4 => Mixed::Real(i as u8, i as f32 + 0.5, -(i as f64)),
        _ => Mixed::Flag(i % 4 == 1, char::from(b'a' + (i % 26) as u8)),
    }
}
#[inline(never)]
fn value(i: u64) -> Value {
    match i % 6 {
        0 => Value::Null,
        1 => Value::Bool(i % 4 == 1),
        2 => Value::Number(number(i / 6)),
        3 => Value::Text(format!("text {i}")),
        4 => Value::Array((0..i % 5).map(value).collect()),
        _ => Value::Pair(Box::new(value(i / 2)), Box::new(value(i / 3))),
    }
}
#[inline(never)]
fn nested(i: u64) -> Nested {
    match i % 4 {
        0 => Nested::Left(Some(number(i)), i as u8),
        1 => Nested::Left(None, !(i as u8)),
        2 => Nested::Right(i as u8, (i % 3 == 0).then_some(i as u32)),
        _ => Nested::Both(mixed(i), -(i as i8)),
    }
}
#[inline(never)]
fn slices<'a>(i: usize, text: &'a str, words: &'a [u32]) -> Slices<'a> {
    match i % 4 {
        0 => Slices::Str(&text[i % text.len()..]),
        1 => Slices::Bytes(&text.as_bytes()[..i % text.len()], i),
        2 => Slices::Pointer(&words[i % words.len()]),
        _ => Slices::Empty,
    }
}
#[inline(never)]
fn tagged(i: u64) -> Tagged {
    match i % 4 {
        0 => Tagged::A(i as u32),
        1 => Tagged::B(i as f32),
        2 => Tagged::C { low: i as u8, high: i << 40 },
        _ => Tagged::D,
    }
}
#[inline(never)]
fn wide(i: u64) -> Wide {
    match i % 3 { 0 => Wide::Int(u128::from(i) << 70 | 5), 1 => Wide::Two(i, !i), _ => Wide::Small(i as u16) }
}

// The same value through a join, memory, a call and a comparison.
fn sum(n: Number) -> f64 { match n { Number::PosInt(n) => n as f64, Number::NegInt(n) => n as f64, Number::Float(n) => n } }
fn weigh(m: Mixed) -> u64 {
    match m {
        Mixed::None => 1,
        Mixed::Byte(a) => a.into(),
        Mixed::Half(a, b) => u64::from(a) * 3 + u64::from(b),
        Mixed::Wide(a, b) => b ^ u64::from(a),
        Mixed::Real(a, b, c) => u64::from(a) ^ u64::from(b.to_bits()) ^ c.to_bits(),
        Mixed::Flag(a, b) => u64::from(a) + u64::from(b as u32) * 2,
    }
}
#[inline(never)]
fn replace(slot: &mut Mixed, with: Mixed, test: bool) -> Mixed {
    let old = *slot;
    *slot = if test { with } else { Mixed::Half(1, 2) };
    old
}
#[inline(never)]
fn fallible(i: u64) -> Result<Number, String> { if i % 7 == 0 { Err(format!("bad {i}")) } else { Ok(number(i)) } }
fn convert(i: u64) -> Result<Value, Box<String>> { fallible(i).map(Value::Number).map_err(Box::new) }
const TABLE: [Mixed; 4] = [Mixed::Real(1, 2.5, -3.5), Mixed::None, Mixed::Flag(true, 'é'), Mixed::Wide(7, 1 << 60)];
static NESTED: Nested = Nested::Left(Some(Number::Float(0.25)), 9);

fn main() {
    let text = "a short text with words";
    let words = [10, 20, 30, 40, 50];
    let mut slot = Mixed::None;
    let (mut total, mut hash) = (0.0, 0u64);
    for i in 0..60 {
        let (n, m, v, e, s) = (number(i), mixed(i), value(i), nested(i), slices(i as usize, text, &words));
        println!("{i}: {n:?} {m:?} {v:?} {e:?} {s:?} {:?} {:?}", tagged(i), wide(i));
        total += sum(if i % 2 == 0 { n } else { number(i + 1) });
        hash = hash.rotate_left(5) ^ weigh(m) ^ weigh(replace(&mut slot, m, i % 3 != 0)) ^ weigh(TABLE[i as usize % 4]);
        let array = black_box([m, mixed(i + 1), slot]);
        println!("  {} {} {:?}", array.contains(&mixed(i + 1)), array[0] == array[2], convert(i));
        println!("  {} {} {}", v == value(i), v == value(i + 6), e == nested(i + 4));
        if let Nested::Left(Some(Number::PosInt(n)), _) | Nested::Both(Mixed::Wide(_, n), _) = e.swapped() {
            println!("  found {n}");
        }
    }
    println!("{total} {hash:x} {NESTED:?} {:?}", black_box(TABLE));
    println!("{} {} {}", size_of::<Mixed>(), size_of::<Nested>(), size_of::<Value>());
}
impl Nested {
    fn swapped(self) -> Nested {
        match self {
            Nested::Both(m, b) => Nested::Both(m, b.wrapping_add(1)),
            Nested::Right(a, _) => Nested::Left(Some(Number::PosInt(a.into())), a),
            other => other,
        }
    }
}
