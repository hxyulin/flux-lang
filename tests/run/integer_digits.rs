// The decimal digits of integers of every length, and the pieces in which a
// writer receives them.

use std::fmt::{self, Write};

/// Keeps each call's text apart.
struct Pieces {
    calls: Vec<String>,
    room: usize,
}

impl Write for Pieces {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.calls.len() == self.room {
            return Err(fmt::Error);
        }
        self.calls.push(format!("str {s:?}"));
        Ok(())
    }

    fn write_char(&mut self, c: char) -> fmt::Result {
        if self.calls.len() == self.room {
            return Err(fmt::Error);
        }
        self.calls.push(format!("char {c:?}"));
        Ok(())
    }
}

fn pieces(room: usize, args: fmt::Arguments) {
    let mut out = Pieces { calls: Vec::new(), room };
    let result = out.write_fmt(args);
    println!("{:?} {}", result, out.calls.join(", "));
}

/// The digits one at a time, to compare with.
fn slow(mut n: u128) -> String {
    let mut digits = Vec::new();
    loop {
        digits.push(char::from(b'0' + (n % 10) as u8));
        n /= 10;
        if n == 0 {
            break;
        }
    }
    digits.iter().rev().collect()
}

fn main() {
    // Every length, on both sides of each power of ten.
    let mut power = 1u128;
    let mut checked = 0;
    for digits in 1..40 {
        for n in [power - 1, power, power + 1, power.wrapping_mul(5) / 3, power * 2 - 1] {
            assert_eq!(n.to_string(), slow(n));
            assert_eq!((n as u64).to_string(), slow(n as u64 as u128));
            assert_eq!((n as u32).to_string(), slow(n as u32 as u128));
            assert_eq!((n as u16).to_string(), slow(n as u16 as u128));
            assert_eq!((n as u8).to_string(), slow(n as u8 as u128));
            if n > 0 && n <= i128::MAX as u128 {
                assert_eq!((-(n as i128)).to_string(), format!("-{}", slow(n)));
                assert_eq!(format!("{:+}", n as i128), format!("+{}", slow(n)));
            }
            checked += 1;
        }
        println!("{digits}: {power}");
        if digits < 39 {
            power *= 10;
        }
    }
    println!("{checked}");
    for n in 0..=u16::MAX {
        assert_eq!(n.to_string(), slow(n as u128));
    }

    // Zeros inside the pieces that a `u128` is written in.
    println!("{}", 10_000_000_000_000_000_000u128 * 7);
    println!("{}", 10_000_000_000_000_000_000u128 * 7 + 5);
    println!("{}", 100_000_000_000_000_000_000_000_000_000_000_000_000u128);
    println!("{}", 100_000_000_000_000_000_000_000_000_000_000_000_001u128);
    println!("{} {}", u64::MAX as u128, u64::MAX as u128 + 1);

    println!("{} {} {} {} {} {}", i8::MIN, i16::MIN, i32::MIN, i64::MIN, i128::MIN, isize::MIN);
    println!("{} {} {} {} {} {}", i8::MAX, i16::MAX, i32::MAX, i64::MAX, i128::MAX, isize::MAX);
    println!("{} {} {} {} {} {}", u8::MAX, u16::MAX, u32::MAX, u64::MAX, u128::MAX, usize::MAX);

    for room in 0..4 {
        pieces(room, format_args!("{}", 1234567));
        pieces(room, format_args!("{}", -1234567));
        pieces(room, format_args!("{:+}", 42));
        pieces(room, format_args!("{:5}", -42));
        pieces(room, format_args!("{:<5}", 42));
        pieces(room, format_args!("{:05}", -42));
        pieces(room, format_args!("{:#x}", 42));
        pieces(room, format_args!("{:#?}", -42));
        pieces(room, format_args!("{:0}", -42));
    }
}
