use std::arch::aarch64::*;

fn main() {
    // SAFETY: The native test target provides NEON, and every half-float
    // bit pattern is valid in a vector lane.
    unsafe {
        let half: float16x4_t = std::mem::transmute([1_u16, 0x3555, 0x8000, 0x7c01]);
        let other: float16x4_t = std::mem::transmute([0x7c00_u16, 0xfc00, 0x7bff, 0x068e]);
        println!("{half:?} {other:?}");
        println!("{:#?}", float16x4x2_t(half, other));
        let integers = int16x4x2_t(vdup_n_s16(7), vdup_n_s16(-2));
        println!("{integers:?}");
        println!("{:#?}", vdupq_n_f32(-0.0));
    }
}
