#[cfg(target_arch = "aarch64")]
fn check() {
    use core::arch::aarch64::*;
    use core::mem::transmute;

    // SAFETY: NEON is present on arm64 macOS. The lane arrays match
    // their vector types in size, and every lane bit pattern is valid.
    unsafe {
        let bytes: int8x16_t = transmute([
            127i8, -128, 9, -12, 1, -1, 0, 22, 127, -128, 9, -12, 1, -1, 0, 22,
        ]);
        let byte_rhs: int8x16_t = transmute([1i8; 16]);
        let byte_mask: uint8x16_t = transmute([0x55u8; 16]);
        let byte_vectors = [
            vaddq_s8(bytes, byte_rhs),
            vsubq_s8(bytes, byte_rhs),
            vandq_s8(bytes, byte_rhs),
            vorrq_s8(bytes, byte_rhs),
            veorq_s8(bytes, byte_rhs),
            vbslq_s8(byte_mask, bytes, byte_rhs),
        ];
        let byte_rows: [[i8; 16]; 6] = transmute(byte_vectors);
        println!("{byte_rows:?}");

        let left: int16x8_t = transmute([i16::MAX, 2, -3, 4, 5, 6, 7, 8]);
        let right: int16x8_t = transmute([11i16, 12, 13, 14, -15, 16, 17, 18]);
        let half_mask: uint16x8_t = transmute([0xAAAAu16; 8]);
        let halves: [[i16; 8]; 4] = transmute([
            vandq_s16(left, right),
            vorrq_s16(left, right),
            veorq_s16(left, right),
            vbslq_s16(half_mask, left, right),
        ]);
        let transposed = vtrnq_s16(left, right);
        let even: [i16; 8] = transmute(transposed.0);
        let odd: [i16; 8] = transmute(transposed.1);
        assert_eq!(even, [i16::MAX, 11, -3, 13, 5, -15, 7, 17]);
        assert_eq!(odd, [2, 12, 4, 14, 6, 16, 8, 18]);
        let reinterpreted: [i32; 4] = transmute(vreinterpretq_s32_s16(left));
        println!(
            "{halves:?} {even:?} {odd:?} {} {reinterpreted:?}",
            vaddvq_s16(left)
        );

        let left: int32x4_t = transmute([-3i32, i32::MAX, 0, 23]);
        let right: int32x4_t = transmute([11i32, 23, 14, -15]);
        let word_mask: uint32x4_t = transmute([0x5555_AAAAu32; 4]);
        let words: [[i32; 4]; 3] = transmute([
            vandq_s32(left, right),
            veorq_s32(left, right),
            vbslq_s32(word_mask, left, right),
        ]);
        println!("{words:?}");

        let left: int64x2_t = transmute([i64::MAX, i64::MIN]);
        let right: int64x2_t = transmute([1i64, i64::MIN]);
        let long_mask: uint64x2_t = transmute([0xAAAA_5555_AAAA_5555u64, 0x5555_AAAA_5555_AAAA]);
        let longs: [[i64; 2]; 6] = transmute([
            vaddq_s64(left, right),
            vsubq_s64(left, right),
            vandq_s64(left, right),
            vorrq_s64(left, right),
            veorq_s64(left, right),
            vbslq_s64(long_mask, left, right),
        ]);
        let equal: [u64; 2] = transmute(vceqq_s64(left, right));
        let reinterpreted: [u64; 2] = transmute(vreinterpretq_u64_s64(left));
        assert_eq!(equal, [0, u64::MAX]);
        println!("{longs:?} {equal:?} {reinterpreted:?}");
    }
}

fn main() {
    #[cfg(target_arch = "aarch64")]
    check();
}
