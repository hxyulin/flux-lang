#[cfg(target_arch = "aarch64")]
fn main() {
    use std::arch::aarch64::*;
    use std::mem::transmute;

    unsafe {
        let value: float32x2_t = transmute([-2.5f32, 2.5]);
        let away: [i32; 2] = transmute(vcvta_s32_f32(value));
        let even: [i32; 2] = transmute(vcvtn_s32_f32(value));
        assert_eq!(away, [-3, 3]);
        assert_eq!(even, [-2, 2]);
        let floats: float32x4_t = transmute([f32::NAN, 1.5, f32::INFINITY, f32::NEG_INFINITY]);
        let saturated: [i32; 4] = transmute(vcvtaq_s32_f32(floats));
        assert_eq!(saturated, [0, 2, i32::MAX, i32::MIN]);

        let integers: int32x4_t = transmute([16i32, -12, 32, -20]);
        let floats: [f32; 4] = transmute(vcvtq_n_f32_s32(integers, 3));
        assert_eq!(floats, [2.0, -1.5, 4.0, -2.5]);
        let restored: [i32; 4] = transmute(vcvtq_n_s32_f32::<3>(transmute(floats)));
        assert_eq!(restored, [16, -12, 32, -20]);

        let halves: float16x8_t = transmute([0u16, 0, 0, 0, 0x3c00, 0xc000, 0x3800, 0x4200]);
        let widened: [f32; 4] = transmute(vcvt_high_f32_f16(halves));
        assert_eq!(widened, [1.0, -2.0, 0.5, 3.0]);
        let odd = vcvtxd_f32_f64(f64::from_bits(1.0f64.to_bits() + 1));
        assert_eq!(odd.to_bits(), 1.0f32.to_bits() + 1);
    }
    println!("NEON conversions and fixed-point boundaries");
}

#[cfg(not(target_arch = "aarch64"))]
fn main() {}
