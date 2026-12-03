#[cfg(target_arch = "aarch64")]
fn main() {
    use std::arch::aarch64::*;
    use std::mem::transmute;

    // SAFETY: the lane types accept every bit pattern and Apple arm64 supports NEON.
    unsafe {
        let bits = [0x7e01u16, 0xfdf2, 0x0001, 0x8000];
        let halves = vreinterpret_f16_u16(transmute::<[u16; 4], uint16x4_t>(bits));
        let poly = vreinterpret_p64_f16(halves);
        assert_eq!(
            transmute::<uint16x4_t, [u16; 4]>(vreinterpret_u16_p64(poly)),
            bits
        );

        let bits = [0xfefdcabb19283746u64, 0x8000000000000000];
        let double = vreinterpretq_f64_s64(transmute::<[u64; 2], int64x2_t>(bits));
        let halves = vreinterpretq_f16_f64(double);
        let signed = vreinterpretq_s64_f16(halves);
        assert_eq!(transmute::<int64x2_t, [u64; 2]>(signed), bits);

        if std::arch::is_aarch64_feature_detected!("aes") {
            let poly = vreinterpretq_p128_p64(vreinterpretq_p64_s64(signed));
            let words = vreinterpretq_u32_p128(poly);
            assert_eq!(transmute::<uint32x4_t, [u64; 2]>(words), bits);
        }
    }
    println!("NEON lane bits match");
}

#[cfg(not(target_arch = "aarch64"))]
fn main() {}
