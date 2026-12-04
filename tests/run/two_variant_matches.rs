//! Matches on enums whose variant is a flag, a niche or a written number.
use std::hint::black_box;
use std::num::NonZeroU32;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Reversed {
    First = 1,
    Second = 0,
}

#[derive(Clone, Copy)]
enum Apart {
    Low = -3,
    High = 70,
}

enum Nested {
    Text(Option<String>),
    Flag(Option<Option<bool>>),
}

fn reversed(value: Reversed) -> u32 {
    match value {
        Reversed::First => 10,
        Reversed::Second => 20,
    }
}

fn apart(value: Apart) -> i32 {
    match value {
        Apart::Low => value as i32,
        Apart::High => value as i32 * 2,
    }
}

fn flag(value: Option<Option<bool>>) -> u32 {
    match value {
        None => 0,
        Some(None) => 1,
        Some(Some(false)) => 2,
        Some(Some(true)) => 3,
    }
}

fn nested(value: &Nested) -> usize {
    match value {
        Nested::Text(None) => 100,
        Nested::Text(Some(text)) => text.len(),
        Nested::Flag(inner) => 200 + flag(*inner) as usize,
    }
}

fn never(value: Result<u32, std::convert::Infallible>) -> u32 {
    match value {
        Ok(value) => value,
        Err(error) => match error {},
    }
}

fn main() {
    println!("{} {}", reversed(black_box(Reversed::First)), reversed(black_box(Reversed::Second)));
    println!("{} {}", apart(black_box(Apart::Low)), apart(black_box(Apart::High)));
    for value in [None, Some(None), Some(Some(false)), Some(Some(true))] {
        println!("{} {}", flag(black_box(value)), black_box(value).is_some());
    }
    for value in [Nested::Text(None), Nested::Text(Some("text".into())), Nested::Flag(None), Nested::Flag(Some(Some(true)))] {
        println!("{}", nested(black_box(&value)));
    }
    let numbers = [NonZeroU32::new(0), NonZeroU32::new(1), NonZeroU32::new(u32::MAX)];
    println!("{:?}", numbers.map(|n| match black_box(n) { Some(n) => n.get(), None => 7 }));
    let characters = [None, Some('\0'), Some(char::MAX)];
    println!("{:?}", characters.map(|c| black_box(c).map_or(1, |c| c as u32)));
    println!("{}", never(black_box(Ok(5))));
    println!("{:?}", black_box(Some(Reversed::Second)) == Some(Reversed::Second));
}
