#[cfg(target_arch = "aarch64")]
fn main() {
    use std::arch::aarch64::*;
    use std::mem::transmute;

    unsafe {
        let source: int16x8_t = transmute([7i16, 7, 7, 7, -1, 1, i16::MAX, i16::MIN]);
        let widened: [i32; 4] = transmute(vshll_high_n_s16(source, 16));
        assert_eq!(widened, [-65536, 65536, 2147418112, i32::MIN]);
        let source: int16x4_t = transmute([-1i16, -128, 1, 32]);
        let signs: [i16; 4] = transmute(vshr_n_s16::<16>(source));
        assert_eq!(signs, [-1, -1, 0, 0]);
        let left: [i16; 4] = transmute(vshl_n_s16(source, 4));
        assert_eq!(left, [-16, -2048, 16, 512]);

        let low: int16x4_t = transmute([12i16; 4]);
        let high: int32x4_t = transmute([-1024i32, 128000, i32::MAX, -2]);
        let narrowed: [i16; 8] = transmute(vqshrn_high_n_s32(low, high, 3));
        assert_eq!(narrowed, [12, 12, 12, 12, -128, 16000, i16::MAX, -1]);

        let dest: uint8x8_t = transmute([0x5au8; 8]);
        let source: uint8x8_t = transmute([0xa3u8; 8]);
        let inserted: [u8; 8] = transmute(vsli_n_u8(dest, source, 4));
        assert_eq!(inserted, [0x3a; 8]);
        let preserved: [u8; 8] = transmute(vsri_n_u8::<8>(dest, source));
        assert_eq!(preserved, [0x5a; 8]);
    }
    println!("NEON immediate shift boundaries");
}

#[cfg(not(target_arch = "aarch64"))]
fn main() {}
