#[cfg(target_arch = "aarch64")]
fn main() {
    use std::arch::aarch64::*;
    use std::arch::is_aarch64_feature_detected;
    use std::mem::transmute;

    // SAFETY: each conversion preserves the size and lane layout. NEON is
    // available on the target, and the optional features are checked below.
    unsafe {
        assert_eq!(vrshld_s64(-9, -2), -2);
        assert_eq!(vqshld_u64(u64::MAX, 1), u64::MAX);
        assert_eq!(vsqaddb_u8(1, -9), 0);
        assert_eq!(vuqaddh_s16(-2, u16::MAX), i16::MAX);
        assert_eq!(vceqd_f64(f64::NAN, f64::NAN), 0);

        let table: poly8x16x2_t = transmute([
            0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
            16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
        ]);
        let indices: uint8x16_t = transmute([0u8, 15, 16, 31, 32, 255, 5, 8, 0, 15, 16, 31, 32, 255, 5, 8]);
        let fallback: poly8x16_t = transmute([7u8; 16]);
        let found: [u8; 16] = transmute(vqtbx2q_p8(fallback, table, indices));
        assert_eq!(found, [0, 15, 16, 31, 7, 7, 5, 8, 0, 15, 16, 31, 7, 7, 5, 8]);
        assert_eq!(vdupb_laneq_u8(indices, 15), 8);

        if is_aarch64_feature_detected!("crc") {
            assert_eq!(__crc32cw(0, 0x0403_0201), 0x6157_c733);
        }
        if is_aarch64_feature_detected!("jsconv") {
            assert_eq!(__jcvt(4_294_967_297.75), 1);
            assert_eq!(__jcvt(f64::INFINITY), 0);
        }
        if is_aarch64_feature_detected!("dotprod") {
            let acc: int32x2_t = transmute([1i32, 2]);
            let a: int8x8_t = transmute([2i8; 8]);
            let b: int8x16_t = transmute([0i8, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4]);
            let dots: [i32; 2] = transmute(vdot_laneq_s32::<3>(acc, a, b));
            assert_eq!(dots, [33, 34]);
        }
        if is_aarch64_feature_detected!("fhm") {
            let acc: float32x4_t = transmute([10.0f32; 4]);
            let a: float16x8_t = transmute([0x3c00u16, 0x3c00, 0x3c00, 0x3c00, 0x4400, 0x4400, 0x4400, 0x4400]);
            let b: float16x8_t = transmute([0x4000u16, 0x4000, 0x4000, 0x4000, 0x4000, 0x4000, 0x4000, 0x4200]);
            let sums: [f32; 4] = transmute(vfmlalq_laneq_high_f16(acc, a, b, 7));
            assert_eq!(sums, [22.0; 4]);
        }
        if is_aarch64_feature_detected!("sha3") {
            let a: uint64x2_t = transmute([8u64, 16]);
            let b: uint64x2_t = transmute([1u64, 2]);
            let rotated: [u64; 2] = transmute(vrax1q_u64(a, b));
            assert_eq!(rotated, [10, 20]);
            let rotated: [u64; 2] = transmute(vxarq_u64::<63>(a, b));
            assert_eq!(rotated, [18, 36]);
        }
    }
    println!("NEON variable shifts, lookup and feature extensions");
}

#[cfg(not(target_arch = "aarch64"))]
fn main() {}
