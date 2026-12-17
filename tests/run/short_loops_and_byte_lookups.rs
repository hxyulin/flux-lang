// Loops over short arrays, which an optimized build unrolls or turns into
// vector operations, byte lookups with constant indexes, which it turns into
// shifts and byte swaps, and records copied through 16-byte slots.
use std::hint::black_box;

#[inline(never)]
fn xor_block(a: &mut [u8; 16], b: &[u8; 16]) {
    for i in 0..16 {
        a[i] ^= b[i];
    }
}

#[inline(never)]
fn xor_zipped(a: &mut [u32; 8], b: &[u32; 8]) {
    a.iter_mut().zip(b).for_each(|(x, y)| *x ^= y.rotate_left(7));
}

#[inline(never)]
fn zeroed_then_set(n: usize) -> u32 {
    let mut words = [0u32; 8];
    for word in words.iter_mut() {
        *word = 0;
    }
    for i in 0..n.min(8) {
        words[i] = (i as u32 + 1) * 3;
    }
    words.iter().fold(0, |sum, &w| sum.wrapping_mul(31).wrapping_add(w))
}

// The rows and columns of a 4 by 4 state, as a block cipher keeps them.
#[inline(never)]
fn rounds(input: [u8; 16], key: [u8; 16]) -> [u8; 16] {
    let mut state = [[0u8; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            state[c][r] = input[c * 4 + r] ^ key[c * 4 + r];
        }
    }
    for round in 0..3u8 {
        let mut shifted = [[0u8; 4]; 4];
        for c in 0..4 {
            for r in 0..4 {
                shifted[c][r] = state[(c + r) % 4][r];
            }
        }
        for c in 0..4 {
            let column = shifted[c];
            let all = column[0] ^ column[1] ^ column[2] ^ column[3];
            for r in 0..4 {
                let next = column[(r + 1) % 4];
                let doubled = (column[r] ^ next) << 1 ^ (((column[r] ^ next) >> 7) * 0x1b);
                state[c][r] = column[r] ^ all ^ doubled ^ round;
            }
        }
    }
    let mut out = [0u8; 16];
    for c in 0..4 {
        for r in 0..4 {
            out[c * 4 + r] = state[c][r];
        }
    }
    out
}

#[inline(never)]
fn touch(words: &mut [u64; 4], at: usize) {
    words[at % 4] = words[at % 4].wrapping_add(1000);
}

// A call in the loop can change the array between iterations.
#[inline(never)]
fn with_a_call(seed: u64) -> u64 {
    let mut words = [seed, seed * 2, seed * 3, seed * 4];
    let mut sum = 0u64;
    for i in 0..4 {
        sum = sum.wrapping_add(words[(i + 1) % 4]);
        touch(&mut words, i + 1);
    }
    sum ^ words[0] ^ words[3]
}

// The value of the last iteration is read after the loop.
#[inline(never)]
fn last_and_break(values: &[i32; 8], stop: i32) -> (i32, usize) {
    let mut last = 0;
    let mut seen = 0;
    for i in 0..8 {
        if values[i] == stop {
            break;
        }
        last = values[i] * 3 - 1;
        seen += 1;
    }
    (last, seen)
}

#[inline(never)]
fn down(values: &mut [u16; 6]) {
    let mut carry = 1u16;
    for i in (0..6).rev() {
        let (sum, over) = values[i].overflowing_add(carry);
        values[i] = sum;
        carry = over as u16;
    }
}

#[derive(Clone, Copy, Debug)]
struct Pair {
    low: u64,
    high: u64,
}

// A record copied as a whole and then changed field by field.
#[inline(never)]
fn copied(pairs: &[Pair], pick: usize, change: bool) -> Pair {
    let mut pair = pairs[pick % pairs.len()];
    if change {
        pair.high = pair.high.wrapping_mul(3);
    } else {
        pair.low ^= 0xff;
    }
    let other = pair;
    Pair {
        low: other.high,
        high: other.low.wrapping_add(other.high),
    }
}

static BYTES: [u8; 40] = {
    let mut bytes = [0u8; 40];
    let mut i = 0;
    while i < 40 {
        bytes[i] = (i as u8).wrapping_mul(29) ^ 0x5a;
        i += 1;
    }
    bytes
};

#[cfg(target_arch = "aarch64")]
mod lookups {
    use std::arch::aarch64::*;
    use std::hint::black_box;
    use std::mem::transmute;

    #[inline(never)]
    unsafe fn lookup(value: [u32; 4], index: [u8; 16]) -> [u32; 4] {
        unsafe {
            let index = vld1q_u8(index.as_ptr());
            transmute(vqtbl1q_u8(transmute::<[u32; 4], uint8x16_t>(value), index))
        }
    }

    // The lookups that ChaCha and SHA use, with indexes that are constants.
    #[inline(never)]
    unsafe fn constant_lookups(value: [u32; 4]) -> [[u32; 4]; 6] {
        unsafe {
            let bytes: uint8x16_t = transmute(value);
            let rot8: [u8; 16] = [3, 0, 1, 2, 7, 4, 5, 6, 11, 8, 9, 10, 15, 12, 13, 14];
            let rot16: [u8; 16] = [2, 3, 0, 1, 6, 7, 4, 5, 10, 11, 8, 9, 14, 15, 12, 13];
            let rev32: [u8; 16] = [3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8, 15, 14, 13, 12];
            let rev64: [u8; 16] = [7, 6, 5, 4, 3, 2, 1, 0, 15, 14, 13, 12, 11, 10, 9, 8];
            let rev16: [u8; 16] = [1, 0, 3, 2, 5, 4, 7, 6, 9, 8, 11, 10, 13, 12, 15, 14];
            // Not a rotation: a byte out of range reads as 0.
            let other: [u8; 16] = [0, 0, 1, 1, 2, 2, 3, 3, 16, 255, 4, 5, 15, 15, 7, 8];
            [
                transmute(vqtbl1q_u8(bytes, vld1q_u8(rot8.as_ptr()))),
                transmute(vqtbl1q_u8(bytes, vld1q_u8(rot16.as_ptr()))),
                transmute(vqtbl1q_u8(bytes, vld1q_u8(rev32.as_ptr()))),
                transmute(vqtbl1q_u8(bytes, vld1q_u8(rev64.as_ptr()))),
                transmute(vqtbl1q_u8(bytes, vld1q_u8(rev16.as_ptr()))),
                transmute(vqtbl1q_u8(bytes, vld1q_u8(other.as_ptr()))),
            ]
        }
    }

    // A rotation in a loop that adds and mixes, as a ChaCha quarter round.
    #[inline(never)]
    unsafe fn quarter_rounds(mut a: [u32; 4], mut b: [u32; 4], rounds: usize) -> [u32; 4] {
        unsafe {
            let rot8: [u8; 16] = [3, 0, 1, 2, 7, 4, 5, 6, 11, 8, 9, 10, 15, 12, 13, 14];
            let index = vld1q_u8(rot8.as_ptr());
            for _ in 0..rounds {
                let sum = vaddq_u32(transmute(a), transmute(b));
                let mixed = veorq_u32(sum, transmute(b));
                b = transmute(vqtbl1q_u8(transmute(mixed), index));
                a = transmute(sum);
            }
            transmute(veorq_u32(transmute(a), transmute(b)))
        }
    }

    #[inline(never)]
    unsafe fn windows(bytes: &[u8; 40]) -> u32 {
        unsafe {
            let mut sum = vdupq_n_u32(0);
            for start in [0usize, 3, 16, 24] {
                let wide = vmovl_u8(vget_low_u8(vld1q_u8(bytes.as_ptr().add(start))));
                sum = vaddq_u32(sum, vmovl_u16(vget_low_u16(wide)));
            }
            vaddvq_u32(sum)
        }
    }

    // `vxarq_u64` gives its assembly constants that it computes from the
    // rotation, which the optimized build reads as numbers.
    #[target_feature(enable = "sha3")]
    unsafe fn rotations(a: [u64; 2], b: [u64; 2]) -> [[u64; 2]; 4] {
        unsafe {
            let (a, b): (uint64x2_t, uint64x2_t) = (transmute(a), transmute(b));
            [
                transmute(vxarq_u64::<0>(a, b)),
                transmute(vxarq_u64::<1>(a, b)),
                transmute(vxarq_u64::<32>(a, b)),
                transmute(vxarq_u64::<63>(a, b)),
            ]
        }
    }

    pub fn run(bytes: &[u8; 40]) {
        unsafe {
            if std::arch::is_aarch64_feature_detected!("sha3") {
                let a = black_box([0x0123_4567_89ab_cdefu64, 1]);
                println!("{:016x?}", rotations(a, black_box([0xff, 1 << 63])));
            }
            let value = black_box([0x0102_0304u32, 0x1122_3344, 0xa0b0_c0d0, 0xdead_beef]);
            for row in constant_lookups(value) {
                println!("{row:08x?}");
            }
            let rot8 = black_box([3u8, 0, 1, 2, 7, 4, 5, 6, 11, 8, 9, 10, 15, 12, 13, 14]);
            println!("{:08x?}", lookup(value, rot8));
            let b = black_box([7u32, 0x8000_0001, 12345, 0xffff_0000]);
            println!("{:08x?}", quarter_rounds(value, b, black_box(10)));
            println!("{}", windows(bytes));
        }
    }
}

fn main() {
    let mut a: [u8; 16] = black_box(std::array::from_fn(|i| i as u8 * 17));
    let b: [u8; 16] = black_box(std::array::from_fn(|i| (i as u8).wrapping_mul(91) ^ 0x3c));
    xor_block(&mut a, &b);
    println!("{a:?}");

    let mut words: [u32; 8] = black_box(std::array::from_fn(|i| i as u32 * 0x0101_0101));
    let other: [u32; 8] = black_box(std::array::from_fn(|i| 0x8000_0000 >> i));
    xor_zipped(&mut words, &other);
    println!("{words:08x?}");

    for n in [0, 3, 8, 20] {
        print!("{} ", zeroed_then_set(black_box(n)));
    }
    println!();

    println!("{:?}", rounds(black_box(a), black_box(b)));
    println!("{}", with_a_call(black_box(5)));
    let values = black_box([4, -2, 9, 7, 1, 7, 3, 8]);
    println!("{:?} {:?}", last_and_break(&values, 7), last_and_break(&values, 100));

    let mut counter = black_box([1u16, 0, 65535, 2, 65535, 65535]);
    down(&mut counter);
    println!("{counter:?}");

    let pairs = black_box([Pair { low: 1, high: 2 }, Pair { low: u64::MAX, high: 1 << 40 }]);
    println!("{:?} {:?}", copied(&pairs, 1, true), copied(&pairs, 3, false));

    #[cfg(target_arch = "aarch64")]
    lookups::run(black_box(&BYTES));
    #[cfg(not(target_arch = "aarch64"))]
    println!("{}", BYTES.iter().map(|&b| b as u32).sum::<u32>());
}
