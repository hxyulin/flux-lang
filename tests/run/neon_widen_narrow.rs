#[cfg(target_arch = "aarch64")]
fn main() {
    use std::arch::aarch64::*;
    use std::mem::transmute;

    unsafe {
        let a: int16x8_t = transmute([0i16, 0, 0, 0, 2, 4, -6, i16::MAX]);
        let b: int16x8_t = transmute([9i16, 9, 9, 9, 3, -5, 6, i16::MAX]);
        let wide: [i32; 4] = transmute(vaddl_high_s16(a, b));
        assert_eq!(wide, [5, -1, 0, 65534]);
        let initial: int32x4_t = transmute([10i32; 4]);
        let differences: [i32; 4] = transmute(vabal_high_s16(initial, a, b));
        assert_eq!(differences, [11, 19, 22, 10]);

        let low: int8x8_t = transmute([42i8; 8]);
        let a: int16x8_t = transmute([256i16, 512, -1, 0, 256, 512, -1, 0]);
        let b: int16x8_t = transmute([256i16, 512, -1, 0, 256, 512, -1, 0]);
        let high_byte: [i8; 16] = transmute(vaddhn_high_s16(low, a, b));
        assert_eq!(
            high_byte,
            [42, 42, 42, 42, 42, 42, 42, 42, 2, 4, -1, 0, 2, 4, -1, 0]
        );
        let a: int16x4_t = transmute([i16::MIN, i16::MAX, 100, -100]);
        let b: int16x4_t = transmute([-5i16, 5, -100, 100]);
        let saturated: [i16; 4] = transmute(vqadd_s16(a, b));
        assert_eq!(saturated, [i16::MIN, i16::MAX, 0, 0]);
        assert_eq!(vqsubb_s8(i8::MIN, 7), i8::MIN);

        let a: int8x8_t = transmute([1i8, 2, -3, 4, 5, -6, 7, 8]);
        let pairwise: [i16; 4] = transmute(vpaddl_s8(a));
        assert_eq!(pairwise, [3, 1, -1, 15]);
        let a: int32x2_t = transmute([i32::MIN, i32::MAX]);
        assert_eq!(vaddlv_s32(a), -1);
        assert_eq!(vabdd_f64(3.0, -1.0), 4.0);
    }
    println!("NEON widening, narrowing, saturation, and sums");
}

#[cfg(not(target_arch = "aarch64"))]
fn main() {}
