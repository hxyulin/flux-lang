#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "aes")]
fn check() {
    use core::arch::aarch64::*;

    let mut seed = 0xf37a_2120_224c_5021u64;
    let mut left = [0u8; 16];
    let mut right = [0u8; 16];
    for _ in 0..8 {
        for i in 0..16 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            left[i] = seed as u8;
            right[i] = (seed >> 39) as u8;
        }
        // SAFETY: the arrays contain sixteen bytes, and the function enables AES.
        unsafe {
            let state = vld1q_u8(left.as_ptr());
            let key = vld1q_u8(right.as_ptr());
            let encrypted = vaeseq_u8(state, key);
            let decrypted = vaesdq_u8(state, key);
            let mixed = vaesmcq_u8(encrypted);
            let restored = vaesimcq_u8(mixed);
            let mut bytes = [0u8; 16];
            let mut expected = [0u8; 16];
            vst1q_u8(expected.as_mut_ptr(), encrypted);
            vst1q_u8(bytes.as_mut_ptr(), restored);
            assert_eq!(bytes, expected);
            for output in [encrypted, decrypted, mixed, restored] {
                vst1q_u8(bytes.as_mut_ptr(), output);
                println!("{bytes:?}");
            }
        }
    }
}

fn main() {
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("aes") {
        // SAFETY: runtime detection established the AES feature.
        unsafe { check() };
    }
}
