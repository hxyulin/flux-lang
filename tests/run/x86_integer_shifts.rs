#[cfg(target_arch = "x86_64")]
use core::{arch::x86_64::*, mem::transmute};

#[cfg(target_arch = "x86_64")]
fn main() {
    // SAFETY: SSE2 is guaranteed on x86-64, and each conversion preserves all bits.
    unsafe {
        let value = transmute::<[u16; 8], __m128i>([65535, 0x4000, 2, 1, 8, 0, 0, 0]);
        let count = transmute::<[u64; 2], __m128i>([2, u64::MAX]);
        let overshift = transmute::<[u64; 2], __m128i>([1 << 32, 0]);
        let left: [u16; 8] = transmute(_mm_sll_epi16(value, count));
        let right: [u16; 8] = transmute(_mm_srl_epi16(value, overshift));
        assert_eq!(left, [65532, 0, 8, 4, 32, 0, 0, 0]);
        assert_eq!(right, [0; 8]);

        let signs = transmute::<[i16; 8], __m128i>([-32768, 32767, -1, 0, -16, 16, 0, 1]);
        let arithmetic: [i16; 8] = transmute(_mm_sra_epi16(signs, count));
        let saturated: [i16; 8] = transmute(_mm_srai_epi16(signs, 255));
        assert_eq!(arithmetic, [-8192, 8191, -1, 0, -4, 4, 0, 0]);
        assert_eq!(saturated, [-1, 0, -1, 0, -1, 0, 0, 0]);
        println!("{left:?} {arithmetic:?} {saturated:?}");
    }

    if std::is_x86_feature_detected!("avx512f") && std::is_x86_feature_detected!("avx512vl") {
        // SAFETY: both target features were detected.
        unsafe { masked_rotations() };
    }
    if std::is_x86_feature_detected!("avx512vbmi2") && std::is_x86_feature_detected!("avx512vl") {
        // SAFETY: VBMI2 and vector-length instructions are available.
        unsafe { funnel_shifts() };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl")]
fn masked_rotations() {
    // SAFETY: 128-bit integer vector and array representations preserve every bit.
    unsafe {
        let value = transmute::<[u64; 2], __m128i>([1, 8]);
        let count = transmute::<[u64; 2], __m128i>([64, (1 << 32) + 1]);
        let shifted: [u64; 2] = transmute(_mm_srlv_epi64(value, count));
        let rotated: [u64; 2] = transmute(_mm_rorv_epi64(value, count));
        let masked: [u64; 2] = transmute(_mm_maskz_rol_epi64::<255>(0x81, value));
        assert_eq!(shifted, [0; 2]);
        assert_eq!(rotated, [1, 4]);
        assert_eq!(masked, [1 << 63, 0]);
        println!("{rotated:?} {masked:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512vbmi2,avx512vl")]
fn funnel_shifts() {
    // SAFETY: all arrays initialize exactly one full vector.
    unsafe {
        let a = transmute([0x8001u16, 1, 2, 3, 4, 5, 6, 7]);
        let b = transmute([0x8000u16; 8]);
        let counts = transmute([1u16, 16, 17, 0, 1, 1, 1, 1]);
        let left: [u16; 8] = transmute(_mm_shldv_epi16(a, b, counts));
        let right: [u16; 8] = transmute(_mm_mask_shrdv_epi16(a, 0x05, b, counts));
        let wrapped: [u16; 8] = transmute(_mm_maskz_shldi_epi16(0x07, a, b, 32));
        assert_eq!(&left[..4], &[3, 1, 5, 3]);
        assert_eq!(&right[..4], &[0x4000, 1, 1, 3]);
        assert_eq!(wrapped, [0x8001, 1, 2, 0, 0, 0, 0, 0]);
        println!("{left:?} {right:?} {wrapped:?}");
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
