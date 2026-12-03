#[cfg(target_arch = "aarch64")]
fn main() {
    use std::arch::aarch64::*;
    use std::mem::transmute;

    unsafe {
        let a: uint16x4_t = transmute([1u16, 2, 3, 4]);
        let b: uint16x8_t = transmute([0u16, 3, 4, 5, 6, 7, 8, 12]);
        let product: [u16; 4] = transmute(vmul_laneq_u16(a, b, 7));
        assert_eq!(product, [12, 24, 36, 48]);
        let acc: int32x4_t = transmute([100i32; 4]);
        let a: int16x8_t = transmute([99i16, 99, 99, 99, 1, -2, 3, -4]);
        let b: int16x8_t = transmute([1i16, 2, 3, 4, 5, 6, 7, 8]);
        let subtracted: [i32; 4] = transmute(vmlsl_high_laneq_s16::<7>(acc, a, b));
        assert_eq!(subtracted, [92, 116, 76, 132]);

        let a: float32x2_t = transmute([-1.0f32; 2]);
        let b: float32x2_t = transmute([1.0f32 + f32::EPSILON; 2]);
        let c: float32x2_t = transmute([1.0f32 - f32::EPSILON; 2]);
        let separate: [f32; 2] = transmute(vmla_f32(a, b, c));
        let fused: [f32; 2] = transmute(vfma_f32(a, b, c));
        assert_eq!(separate, [0.0, 0.0]);
        assert_eq!(fused, [-(f32::EPSILON * f32::EPSILON); 2]);

        let high: int16x8_t = transmute([0i16, 1, 2, 3, 4, 5, 6, i16::MAX]);
        assert_eq!(vqrdmlahh_laneq_s16(i16::MAX, i16::MAX, high, 7), i16::MAX);
    }
    println!("NEON multiply and multiply-accumulate");
}

#[cfg(not(target_arch = "aarch64"))]
fn main() {}
