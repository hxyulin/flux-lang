#[cfg(not(target_arch = "aarch64"))]
fn main() {}

#[cfg(target_arch = "aarch64")]
fn main() {
    use core::arch::aarch64::*;
    use core::mem::transmute;

    // SAFETY: the host has NEON. Vector and array sizes match and lane types accept every bit pattern.
    unsafe {
        let positive: float32x4_t = transmute([0.125f32, 1.2, 7.0, 12345.0]);
        let special: float32x4_t = transmute([0.0f32, -0.0, -4.0, f32::INFINITY]);
        for input in [positive, special] {
            let estimate = vrecpeq_f32(input);
            let reciprocal: [u32; 4] = transmute(estimate);
            let step: [u32; 4] = transmute(vrecpsq_f32(input, estimate));
            let estimate = vrsqrteq_f32(input);
            let root: [u32; 4] = transmute(estimate);
            let root_step: [u32; 4] = transmute(vrsqrtsq_f32(input, estimate));
            println!("{reciprocal:08x?} {step:08x?} {root:08x?} {root_step:08x?}");
        }
        let a: uint16x8_t = transmute([0u16, 17, 7, 47, 255, 65535, 47, 5]);
        let b: uint16x8_t = transmute([0u16, 7, 17, 0, 65535, 65535, 46, 6]);
        let comparison: [u16; 8] = transmute(vcleq_u16(a, b));
        println!("{comparison:?}");
        let i: int32x4_t = transmute([-7i32, 47, i32::MAX, i32::MIN]);
        let u: uint32x4_t = transmute([0u32, u32::MAX, 7, 47]);
        println!("{positive:?} {i:?} {u:?}");
    }
}
