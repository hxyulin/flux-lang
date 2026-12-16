// Vectors whose bytes are built, copied and read in parts of other sizes.
#[cfg(target_arch = "aarch64")]
mod lanes {
    use std::arch::aarch64::*;
    use std::hint::black_box;
    use std::mem::transmute;

    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    struct Table {
        wide: int32x4_t,
        narrow: int16x8_t,
        words: [u64; 2],
    }

    // Reads one lane of each constant, as digit conversion does.
    #[inline(never)]
    unsafe fn digits(value: int32x4_t, table: &Table) -> uint8x16_t {
        unsafe {
            let high = vqdmulhq_n_s32(value, transmute::<int32x4_t, [i32; 4]>(table.wide)[2]);
            let pairs = vreinterpretq_s16_s32(vmlaq_n_s32(
                value,
                high,
                transmute::<int32x4_t, [i32; 4]>(table.wide)[3],
            ));
            let tens = vqdmulhq_n_s16(pairs, transmute::<int16x8_t, [i16; 8]>(table.narrow)[0]);
            let factor = transmute::<int16x8_t, [i16; 8]>(table.narrow)[1];
            vreinterpretq_u8_s16(vmlaq_n_s16(pairs, tens, factor))
        }
    }

    #[inline(never)]
    unsafe fn from_lanes(a: u32, b: u32, c: u32, d: u32) -> [u8; 16] {
        unsafe {
            let built: uint32x4_t = transmute([a, b, c, d]);
            let repeated: uint32x4_t = transmute([a, a, b, a]);
            transmute(vaddq_u32(built, repeated))
        }
    }

    // A lane changed after the copy must not reach the copy.
    #[inline(never)]
    unsafe fn overwritten(words: &mut [u64; 2], lane: u32) -> ([u8; 16], [u32; 4]) {
        unsafe {
            let before: uint8x16_t = transmute(*words);
            words[1] ^= 0xFF00;
            let mut parts: [u32; 4] = transmute(*words);
            parts[2] = lane;
            let after: uint8x16_t = transmute(parts);
            (transmute(veorq_u8(before, after)), parts)
        }
    }

    // The middle of one vector and the halves of two others.
    #[inline(never)]
    unsafe fn straddling(low: uint8x16_t, high: uint8x16_t) -> (u64, [u8; 16], u16) {
        unsafe {
            let both: [u8; 32] = transmute([low, high]);
            let middle = u64::from_le_bytes(both[12..20].try_into().unwrap());
            let halves: [u64; 4] = transmute(both);
            let mixed: uint8x16_t = transmute([halves[1], halves[2]]);
            let last = u16::from_le_bytes([both[30], both[31]]);
            (middle, transmute(vaddq_u8(mixed, low)), last)
        }
    }

    // The slot is written again in each turn, and on one path only in part.
    #[inline(never)]
    unsafe fn in_a_loop(bytes: &[u8], flip: u64) -> [u64; 2] {
        unsafe {
            let mut sum: [u64; 2] = [flip, 1];
            for part in bytes.chunks_exact(16) {
                let mut words: [u64; 2] = transmute(vld1q_u8(part.as_ptr()));
                if words[0] & 1 == flip {
                    words[1] = words[0];
                }
                sum = transmute(veorq_u8(transmute(sum), transmute(words)));
                sum[0] = sum[0].wrapping_mul(31);
            }
            sum
        }
    }

    #[inline(never)]
    unsafe fn floats(a: f32, b: f32, all: float32x4_t) -> [f32; 4] {
        unsafe {
            let picked: [f32; 4] = transmute(all);
            let built: float32x4_t = transmute([a, b, picked[3], picked[0]]);
            transmute(vaddq_f32(built, all))
        }
    }

    pub fn run() {
        unsafe {
            let table = Table {
                wide: transmute([0x147b000i32, 0x10000 - 100, 0xce0, 0x10000 - 100]),
                narrow: transmute([0xce0i16, 0x100 - 10, 1, 2, 3, 4, 5, 6]),
                words: [0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210],
            };
            let table = black_box(&table);
            let value: int32x4_t = transmute(black_box([1234i32, 5678, 9012, 3456]));
            println!("{:?}", transmute::<uint8x16_t, [u8; 16]>(digits(value, table)));
            println!("{:?}", from_lanes(black_box(1), 2, black_box(0xFFFF_FFFF), 7));
            let mut words = table.words;
            println!("{:?} {words:x?}", overwritten(&mut words, black_box(77)));
            let low: uint8x16_t = transmute(table.words);
            let high: uint8x16_t = transmute(black_box([3u64, 1 << 63]));
            println!("{:x?}", straddling(low, high));
            let bytes: Vec<u8> = (0..80).map(|i| (i * 37) as u8).collect();
            println!("{:x?} {:x?}", in_a_loop(&bytes, 0), in_a_loop(&bytes, 1));
            let all: float32x4_t = transmute(black_box([1.5f32, 2.5, -3.0, 0.25]));
            println!("{:?}", floats(black_box(8.0), black_box(-1.0), all));
        }
    }
}

fn main() {
    #[cfg(target_arch = "aarch64")]
    lanes::run();
}
