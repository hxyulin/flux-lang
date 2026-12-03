#[cfg(target_arch = "x86_64")]
use core::{arch::x86_64::*, mem::transmute};

#[cfg(target_arch = "x86_64")]
fn main() {
    let a = [-1i8, 4, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let b = [1i8, 3, 5, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

    // SAFETY: SSE2 is guaranteed on x86-64. Both lane arrays preserve every vector bit.
    let (a, b, lanes): (__m128i, __m128i, [i8; 16]) = unsafe {
        let a = transmute(a);
        let b = transmute(b);
        (a, b, transmute(_mm_cmplt_epi8(a, b)))
    };
    assert_eq!(&lanes[..4], &[-1, 0, 0, -1]);
    assert_eq!(&lanes[4..], &[0; 12]);
    println!("{:?}", &lanes[..4]);

    if std::is_x86_feature_detected!("avx512bw") && std::is_x86_feature_detected!("avx512vl") {
        // SAFETY: both of the target features were detected.
        unsafe {
            mask_comparisons(a, b);
            masked_memory();
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512bw,avx512vl")]
fn mask_comparisons(a: __m128i, b: __m128i) {
    let signed = _mm_cmp_epi8_mask::<_MM_CMPINT_LT>(a, b);
    let unsigned = _mm_cmp_epu8_mask(a, b, _MM_CMPINT_LT);
    assert_eq!(signed, 0b1001);
    assert_eq!(unsigned, 0b1000);
    assert_eq!(_mm_cmp_epi8_mask::<_MM_CMPINT_TRUE>(a, b), u16::MAX);
    assert_eq!(_mm_cmp_epi8_mask::<_MM_CMPINT_FALSE>(a, b), 0);
    assert_eq!(_mm_mask_cmpeq_epi8_mask(0b0111, a, b), 0b0100);
    assert_eq!(_mm_mask_cmp_epi8_mask(0b1010, a, b, _MM_CMPINT_LT), 0b1000);
    assert_eq!(_mm_test_epi8_mask(a, b), 0b0101);
    assert_eq!(_mm_mask_testn_epi8_mask(0b1110, a, b), 0b1010);
    println!("{signed} {unsigned}");
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512bw,avx512vl")]
fn masked_memory() {
    let input = [0u8, 0x34, 0x12];
    let mut output = [0xffu8; 4];
    // SAFETY: the selected lane consists of two valid bytes at offset one.
    let lane = unsafe { _mm_maskz_loadu_epi16(1, input.as_ptr().wrapping_add(1).cast()) };
    let lane = _mm_mask_mov_epi16(_mm_setzero_si128(), 1, lane);
    // SAFETY: the selected lane consists of two writable bytes at offset one.
    unsafe { _mm_mask_storeu_epi16(output.as_mut_ptr().wrapping_add(1).cast(), 1, lane) };
    assert_eq!(output, [0xff, 0x34, 0x12, 0xff]);

    #[repr(align(16))]
    struct Aligned([i64; 2]);

    let input = Aligned([-3, 0x1234_5678]);
    let mut output = [0i64; 2];
    // SAFETY: the input is aligned, and both regions hold two full lanes.
    unsafe { _mm_storeu_epi64(output.as_mut_ptr(), _mm_load_epi64(input.0.as_ptr())) };
    assert_eq!(output, input.0);
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
