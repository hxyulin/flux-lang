#[cfg(target_arch = "x86_64")]
use core::{arch::x86_64::*, mem::transmute};

#[cfg(target_arch = "x86_64")]
fn main() {
    if std::is_x86_feature_detected!("sse4.1") {
        // SAFETY: SSE4.1 is available and every array is exactly sixteen bytes.
        unsafe {
            let source = transmute::<[i16; 8], __m128i>([-32768, -1, 42, 123, 99, 98, 97, 96]);
            let signed: [i64; 2] = transmute(_mm_cvtepi16_epi64(source));
            let unsigned: [i32; 4] = transmute(_mm_cvtepu16_epi32(source));
            assert_eq!(signed, [-32768, -1]);
            assert_eq!(unsigned, [32768, 65535, 42, 123]);
            println!("{signed:?} {unsigned:?}");
        }
    }
    if std::is_x86_feature_detected!("avx512f") && std::is_x86_feature_detected!("avx512vl") {
        // SAFETY: both target features were detected.
        unsafe { masked_narrowing() };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl")]
fn masked_narrowing() {
    // SAFETY: all arrays and vectors have sixteen bytes, and masked stores
    // only address the selected bytes in output.
    unsafe {
        let words = transmute::<[u32; 4], __m128i>([1, 300, u32::MAX, 10]);
        let fallback = transmute::<[u8; 16], __m128i>([85; 16]);
        let merged: [u8; 16] = transmute(_mm_mask_cvtusepi32_epi8(fallback, 0xf6, words));
        assert_eq!(&merged[..4], &[85, 255, 255, 85]);
        assert_eq!(&merged[4..], &[0; 12]);

        let signed = transmute::<[i32; 4], __m128i>([i32::MIN, -130, 180, -1]);
        let saturated: [i8; 16] = transmute(_mm_maskz_cvtsepi32_epi8(0xff, signed));
        let truncated: [i8; 16] = transmute(_mm_cvtepi32_epi8(signed));
        assert_eq!(&saturated[..4], &[-128, -128, 127, -1]);
        assert_eq!(&truncated[..4], &[0, 126, -76, -1]);
        assert_eq!(&saturated[4..], &[0; 12]);

        let mut output = [33i8, 44, 55];
        _mm_mask_cvtusepi32_storeu_epi8(output.as_mut_ptr(), 0xf5, words);
        _mm_mask_cvtusepi32_storeu_epi8(core::ptr::null_mut(), 0xf0, words);
        assert_eq!(output, [1, 44, -1]);
        println!("{merged:?} {saturated:?}");
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
