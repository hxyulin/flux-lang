#[cfg(target_arch = "aarch64")]
fn main() {
    use std::arch::aarch64::*;
    use std::mem::transmute;

    unsafe {
        let left: float32x2_t = transmute([f32::NAN, 3.0f32]);
        let right: float32x2_t = transmute([-2.0f32, f32::NAN]);
        let max_numbers: [f32; 2] = transmute(vmaxnm_f32(left, right));
        assert_eq!(max_numbers, [-2.0, 3.0]);

        let left: float32x2_t = transmute([7.0f32, 3.0]);
        let right: float32x2_t = transmute([-2.0f32, -8.0]);
        let pairwise: [f32; 2] = transmute(vpmin_f32(left, right));
        assert_eq!(pairwise, [3.0, -8.0]);
        let ints: int32x2_t = transmute([-7i32, -2]);
        assert_eq!(vmaxv_s32(ints), -2);
        let floats: float64x2_t = transmute([0.0f64, f64::NAN]);
        assert!(vminvq_f64(floats).is_nan());

        let floats: float64x2_t = transmute([1.5f64, -2.5]);
        let rounded: [f64; 2] = transmute(vrndaq_f64(floats));
        assert_eq!(rounded, [2.0, -3.0]);
        let float: float64x1_t = transmute([-2.5f64]);
        let nearest: [f64; 1] = transmute(vrndi_f64(float));
        assert_eq!(nearest, [-2.0]);
        assert_eq!(vceqzs_f32(-0.0), u32::MAX);
        assert_eq!(vceqzs_f32(f32::NAN), 0);
        println!("NEON reductions and rounding {:x}", vrecpxs_f32(3.0).to_bits());
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn main() {}
