#[cfg(target_arch = "x86_64")]
use core::{arch::x86_64::*, mem::transmute};

#[cfg(target_arch = "x86_64")]
fn main() {
    // SAFETY: SSE2 is available on x86-64 and every array fills its vector exactly.
    unsafe {
        let value = _mm_setr_ps(1.5, 2.5, -1.5, f32::NAN);
        let rounded: [i32; 4] = transmute(_mm_cvtps_epi32(value));
        let truncated: [i32; 4] = transmute(_mm_cvttps_epi32(value));
        assert_eq!(rounded, [2, 2, -2, i32::MIN]);
        assert_eq!(truncated, [1, 2, -1, i32::MIN]);
        assert_eq!(_mm_cvtss_si32(_mm_set_ss(2_147_483_648.0)), i32::MIN);
        assert_eq!(_mm_cvtsd_si64(_mm_set_sd(-3.5)), -4);
        assert_eq!(_mm_cvttsd_si64(_mm_set_sd(-3.5)), -3);

        let value = transmute::<[i32; 4], __m128i>([16_777_217, -3, 11, i32::MIN]);
        let singles: [f32; 4] = transmute(_mm_cvtepi32_ps(value));
        assert_eq!(singles, [16_777_216.0, -3.0, 11.0, -2_147_483_648.0]);
        let smaller: [u32; 4] = transmute(_mm_cvtpd_ps(_mm_setr_pd(1.25, -0.0)));
        let larger: [u64; 2] = transmute(_mm_cvtps_pd(_mm_setr_ps(1.25, -0.0, 5.0, 7.0)));
        assert_eq!(smaller, [1.25f32.to_bits(), 0x8000_0000, 0, 0]);
        assert_eq!(larger, [1.25f64.to_bits(), 0x8000_0000_0000_0000]);
        let scalar: [f32; 4] = transmute(_mm_cvtsd_ss(_mm_set1_ps(7.0), _mm_set_sd(3.5)));
        assert_eq!(scalar, [3.5, 7.0, 7.0, 7.0]);
        let scalar: [f32; 4] = transmute(_mm_cvtsi32_ss(_mm_set1_ps(7.0), 16_777_217));
        assert_eq!(scalar, [16_777_216.0, 7.0, 7.0, 7.0]);
        println!("{rounded:?} {truncated:?} {smaller:?} {larger:?}");
    }

    if std::is_x86_feature_detected!("avx512dq") && std::is_x86_feature_detected!("avx512vl") {
        // SAFETY: both target features are available.
        unsafe { unsigned_conversions() };
    }
    if std::is_x86_feature_detected!("avx512f") {
        // SAFETY: AVX-512F is available.
        unsafe { explicit_rounding() };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512dq,avx512vl")]
fn unsigned_conversions() {
    // SAFETY: every conversion between arrays and vectors preserves a full initialized layout.
    unsafe {
        let value = _mm_setr_pd(-1.0, 3.5);
        let rounded: [u64; 2] = transmute(_mm_cvtpd_epu64(value));
        let truncated: [u64; 2] = transmute(_mm_cvttpd_epu64(value));
        assert_eq!(rounded, [u64::MAX, 4]);
        assert_eq!(truncated, [u64::MAX, 3]);
        let fallback = transmute::<[u64; 2], __m128i>([99, 101]);
        let merged: [u64; 2] = transmute(_mm_mask_cvtpd_epu64(fallback, 0xfe, value));
        assert_eq!(merged, [99, 4]);
        let value = transmute::<[u64; 2], __m128i>([u64::MAX, 5]);
        let floating: [f64; 2] = transmute(_mm_cvtepu64_pd(value));
        assert_eq!(floating, [18_446_744_073_709_551_616.0, 5.0]);
        assert_eq!(_mm_cvttsd_u64(_mm_set_sd(-1.0)), u64::MAX);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
fn explicit_rounding() {
    const UP: i32 = _MM_FROUND_TO_POS_INF | _MM_FROUND_NO_EXC;
    const NEAREST: i32 = _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC;
    assert_eq!(_mm_cvt_roundsd_i32(_mm_set_sd(2.5), UP), 3);
    assert_eq!(_mm_cvt_roundsd_i32::<NEAREST>(_mm_set_sd(2.5)), 2);
    assert_eq!(_mm_cvtt_roundsd_i32::<_MM_FROUND_NO_EXC>(_mm_set_sd(-3.5)), -3);

    // SAFETY: each lane array preserves one complete vector of initialized bits.
    unsafe {
        let a = _mm_set1_ps(7.0);
        let value: [f32; 4] = transmute(_mm_cvt_roundi64_ss::<UP>(a, 16_777_217));
        assert_eq!(value, [16_777_218.0, 7.0, 7.0, 7.0]);

        let halfway = _mm_set_sd(f64::from_bits(0x3ff0_0000_1000_0000));
        let resized: [f32; 4] = transmute(_mm_cvt_roundsd_ss::<UP>(a, halfway));
        assert_eq!(resized[0].to_bits(), 1.0f32.to_bits() + 1);
        assert_eq!(&resized[1..], &[7.0; 3]);

        let source = _mm_setr_pd(11.0, 19.0);
        let a = _mm_setr_pd(3.0, 7.0);
        let widened: [f64; 2] =
            transmute(_mm_mask_cvt_roundss_sd::<_MM_FROUND_NO_EXC>(source, 0xfe, a, _mm_set_ss(9.0)));
        assert_eq!(widened, [11.0, 7.0]);

        let rounded: [i32; 8] = transmute(_mm512_maskz_cvt_roundpd_epi32::<UP>(1, _mm512_set1_pd(2.5)));
        assert_eq!(rounded, [3, 0, 0, 0, 0, 0, 0, 0]);
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
