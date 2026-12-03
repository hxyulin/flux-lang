#[cfg(target_arch = "aarch64")]
fn main() {
    use std::arch::aarch64::*;
    use std::mem::transmute;

    unsafe {
        let a: int16x8_t = transmute([1i16, 2, 3, 4, 5, 6, 7, 8]);
        let b: int16x8_t = transmute([11i16, 12, 13, 14, 15, 16, 17, 18]);
        let even: [i16; 8] = transmute(vtrn1q_s16(a, b));
        let odd: [i16; 8] = transmute(vtrn2q_s16(a, b));
        assert_eq!(even, [1, 11, 3, 13, 5, 15, 7, 17]);
        assert_eq!(odd, [2, 12, 4, 14, 6, 16, 8, 18]);

        let a: float32x2_t = transmute([1.0f32, 2.0]);
        let b: float32x2_t = transmute([3.0f32, 4.0]);
        let zip: [[f32; 2]; 2] = transmute(vzip_f32(a, b));
        assert_eq!(zip, [[1.0, 3.0], [2.0, 4.0]]);
        let combined: [f32; 4] = transmute(vcombine_f32(a, b));
        assert_eq!(combined, [1.0, 2.0, 3.0, 4.0]);
        let reversed: [f32; 2] = transmute(vrev64_f32(a));
        assert_eq!(reversed, [2.0, 1.0]);

        let mask: uint16x4_t = transmute([0xffffu16, 0, 0xf0, 0x0f]);
        let a: uint16x4_t = transmute([0xaaaau16; 4]);
        let b: uint16x4_t = transmute([0x5555u16; 4]);
        let select: [u16; 4] = transmute(vbsl_u16(mask, a, b));
        assert_eq!(select, [0xaaaa, 0x5555, 0x55a5, 0x555a]);

        let a: int64x1_t = transmute([0x80i64]);
        let b: int64x1_t = transmute([0xffi64]);
        let zero: int64x1_t = transmute([0i64]);
        let shared: [u64; 1] = transmute(vtst_s64(a, b));
        let unique: [u64; 1] = transmute(vtst_s64(a, zero));
        assert_eq!(shared, [u64::MAX]);
        assert_eq!(unique, [0]);
    }
    println!("NEON lane permutations and bit tests");
}

#[cfg(not(target_arch = "aarch64"))]
fn main() {}
