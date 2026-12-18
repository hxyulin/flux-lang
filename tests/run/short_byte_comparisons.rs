// Strings and arrays compared with ones whose length is known: an optimized
// build compares up to 32 bytes in place. Every length is tried with a
// difference at each position, and the bytes next to it never count.

use std::hint::black_box;

const TEXT: &str = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJ";

macro_rules! literals {
    ($count:ident, $($text:literal)*) => { $({
        const LEN: usize = $text.len();
        assert!(TEXT.starts_with(black_box($text)));
        // Inside a longer buffer, so that a read too far sees other bytes.
        for at in 0..LEN + 2 {
            let mut bytes = *b"#0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJ";
            bytes[at] ^= 0x41;
            let text = black_box(std::str::from_utf8(&bytes).unwrap());
            let same = at == 0 || at > LEN;
            assert_eq!(&text[1..=LEN] == $text, same, "{at} of {LEN}");
            assert_eq!(&text[1..=LEN] != $text, !same);
            assert_eq!(text[1..].starts_with($text), same);
            assert_eq!(text[..=LEN].ends_with($text), same);
            assert_eq!(text[1..].strip_prefix($text).is_some(), same);
            assert_eq!(text.contains($text), same);
            assert_eq!(&bytes[1..=LEN] == $text.as_bytes(), same);
            let order = text[1..=LEN].cmp($text);
            assert_eq!(order.is_eq(), same);
            assert_eq!(text[1..=LEN].lt($text), order.is_lt());
            $count = $count * 3 + order as i64 + 1;
            $count %= 1_000_000_007;
        }
    })* };
}

macro_rules! arrays {
    ($count:ident, $t:ty, $($len:literal)*) => { $({
        let a: [$t; $len] = black_box(std::array::from_fn(|i| i as $t));
        for at in 0..$len {
            let mut b = a;
            assert!(a == black_box(b));
            b[at] = b[at].wrapping_add(1);
            assert!(a != black_box(b) && a[..] != b[..] && a < b);
            $count += at as i64;
        }
    })* };
}

#[inline(never)]
fn keyword(word: &str) -> u32 {
    match word {
        "" => 1,
        "if" => 2,
        "fn" => 3,
        "for" => 4,
        "let" => 5,
        "else" => 6,
        "enum" => 7,
        "match" => 8,
        "while" => 9,
        "struct" => 10,
        "continue" => 11,
        "unsafe_op_in_unsafe_fn" => 12,
        "unsafe_op_in_unsafe_fm" => 13,
        _ => 0,
    }
}

fn main() {
    for (a, b) in [
        ("12345678", "12345678z"),
        ("12345678a", "12345678b"),
        ("1234567z", "1234567é"),
        ("a9999999", "b0000000"),
    ] {
        let (a, b) = black_box((a, b));
        assert!(a.lt(b) && !b.lt(a));
    }

    let mut count = 0i64;
    literals!(count, "" "0" "01" "012" "0123" "01234" "012345" "0123456" "01234567" "012345678"
        "0123456789a" "0123456789abcde" "0123456789abcdef" "0123456789abcdefg"
        "0123456789abcdefghijklmnopqrstu" "0123456789abcdefghijklmnopqrstuv"
        "0123456789abcdefghijklmnopqrstuvw" "0123456789abcdefghijklmnopqrstuvwxyzABCD");
    arrays!(count, u8, 1 2 3 4 5 7 8 9 16 31 32 33 64);
    arrays!(count, u16, 1 2 3 4 15 16 17);
    arrays!(count, i32, 1 2 3 8 9);
    arrays!(count, u64, 1 2 4 5);
    println!("{count}");
    let words = "if fn for let else enum match while struct continue unsafe_op_in_unsafe_fn \
                 unsafe_op_in_unsafe_fm ig f elsewhere Enum matcH";
    for word in black_box(words).split(' ').chain([""]) {
        print!("{} ", keyword(word));
    }
    println!();
}
