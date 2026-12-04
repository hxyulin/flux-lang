// SipHash fed in pieces of every size: the hashes are rustc's, whatever way
// the bytes are cut up.
#![allow(deprecated)]

use std::hash::{DefaultHasher, Hash, Hasher, SipHasher};

fn pieces<H: Hasher>(mut hasher: H) {
    let bytes: Vec<u8> = (0..64u8).map(|i| i.wrapping_mul(37) ^ 0x5a).collect();
    for round in 0..4 {
        for size in 0..24 {
            hasher.write(&bytes[round..round + size]);
            match size % 7 {
                0 => hasher.write_u8(0xfe),
                1 => hasher.write_u16(0xfedc),
                2 => hasher.write_u32(0xfedc_ba98),
                3 => hasher.write_u64(0xfedc_ba98_7654_3210),
                4 => hasher.write_i128(-0x1234_5678_9abc_def0_1122),
                5 => hasher.write_isize(-5),
                _ => hasher.write_i16(-2),
            }
            print!("{:x} ", hasher.finish());
        }
        println!();
    }
}

fn main() {
    pieces(DefaultHasher::new());
    pieces(SipHasher::new_with_keys(3, u64::MAX));
    let mut hasher = DefaultHasher::new();
    (1u8, "text", 'c', [1u16, 2, 3], vec![(true, -1i64)], Some(2.5f32.to_bits())).hash(&mut hasher);
    println!("{:x} {hasher:?}", hasher.finish());
}
