// Integers to and from bytes in each order, and arrays from slices.
macro_rules! check {
    ($($t:ident)*) => {$({
        let mut hash = 0u64;
        let mut x: $t = 1;
        for i in 0..300u32 {
            x = x.wrapping_mul(0x6d as $t).wrapping_add(i as $t).rotate_left(3);
            for bytes in [x.to_le_bytes(), x.to_be_bytes(), x.to_ne_bytes()] {
                for b in bytes { hash = hash.wrapping_mul(31).wrapping_add(b as u64); }
            }
            assert_eq!($t::from_le_bytes(x.to_le_bytes()), x);
            assert_eq!($t::from_be_bytes(x.to_be_bytes()), x);
            let buffer: Vec<u8> = [7u8].into_iter().chain(x.to_le_bytes()).collect();
            assert_eq!($t::from_le_bytes(buffer[1..].try_into().unwrap()), x);
        }
        println!("{} {hash}", stringify!($t));
    })*};
}
const BYTES: [u8; 4] = 0x01020384u32.to_le_bytes();
const WORD: i64 = i64::from_le_bytes([1, 2, 3, 4, 5, 6, 7, 0x88]);

fn main() {
    check!(u8 i8 u16 i16 u32 i32 u64 i64 u128 i128 usize isize);
    println!("{BYTES:?} {WORD}");
    let words = [String::from("a"), String::from("b"), String::from("c")];
    let two: Result<&[String; 2], _> = words[1..].try_into();
    println!("{two:?} {}", <[u16; 3]>::try_from(&[1u16, 2][..]).is_err());
}
