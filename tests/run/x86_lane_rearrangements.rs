#[cfg(target_arch = "x86_64")]
use core::{arch::x86_64::*, mem::transmute};

#[cfg(target_arch = "x86_64")]
fn main() {
    // SAFETY: SSE is guaranteed on x86-64. Both representations have four float lanes.
    let (a, b, low, high): (__m128, __m128, [f32; 4], [f32; 4]) = unsafe {
        let a = _mm_setr_ps(1.0, 2.0, 3.0, 4.0);
        let b = _mm_setr_ps(10.0, 20.0, 30.0, 40.0);
        (a, b, transmute(_mm_unpacklo_ps(a, b)), transmute(_mm_unpackhi_ps(a, b)))
    };
    assert_eq!(low, [1.0, 10.0, 2.0, 20.0]);
    assert_eq!(high, [3.0, 30.0, 4.0, 40.0]);
    // SAFETY: SSE2 is baseline on x86-64 and the arrays cover complete vectors.
    unsafe {
        let shuffled: [f32; 4] = transmute(_mm_shuffle_ps(a, b, 0x1b));
        let halves: [f64; 2] = transmute(_mm_shuffle_pd::<0xc1>(_mm_setr_pd(1.0, 2.0), _mm_setr_pd(10.0, 20.0)));
        let words: [u16; 8] = transmute(_mm_shufflehi_epi16::<0x1b>(transmute([1u16, 2, 3, 4, 5, 6, 7, 8])));
        assert_eq!(shuffled, [4.0, 3.0, 20.0, 10.0]);
        assert_eq!(halves, [2.0, 10.0]);
        assert_eq!(words, [1, 2, 3, 4, 8, 7, 6, 5]);
        let patched = _mm_insert_epi16(transmute(words), -2, 5);
        let extracted = _mm_extract_epi16::<5>(patched);
        assert_eq!(extracted, 65534);
        let mut row0 = a;
        let mut row1 = b;
        let mut row2 = _mm_setr_ps(100.0, 200.0, 300.0, 400.0);
        let mut row3 = _mm_setr_ps(1000.0, 2000.0, 3000.0, 4000.0);
        _MM_TRANSPOSE4_PS(&mut row0, &mut row1, &mut row2, &mut row3);
        assert_eq!(transmute::<_, [f32; 4]>(row0), [1.0, 10.0, 100.0, 1000.0]);
        assert_eq!(transmute::<_, [f32; 4]>(row3), [4.0, 40.0, 400.0, 4000.0]);
        println!("{shuffled:?} {halves:?} {words:?} {extracted}");
    }

    if std::is_x86_feature_detected!("sse3") {
        // SAFETY: SSE3 is available and the array contains all four lanes.
        let sum: [f32; 4] = unsafe { transmute(_mm_hadd_ps(a, b)) };
        assert_eq!(sum, [3.0, 7.0, 30.0, 70.0]);
        let high: [f32; 4] = unsafe { transmute(_mm_movehdup_ps(a)) };
        let low: [f32; 4] = unsafe { transmute(_mm_moveldup_ps(a)) };
        assert_eq!(high, [2.0, 2.0, 4.0, 4.0]);
        assert_eq!(low, [1.0, 1.0, 3.0, 3.0]);
    }
    if std::is_x86_feature_detected!("ssse3") {
        // SAFETY: SSSE3 is available and the arrays match the complete vector layout.
        let sum: [i16; 8] = unsafe {
            let a = transmute::<[i16; 8], __m128i>([32767, 1, -32768, -1, 4, 5, -1, 1]);
            let b = transmute::<[i16; 8], __m128i>([0, 4, -2, 8, 0, 0, 5, 6]);
            transmute(_mm_hadds_epi16(a, b))
        };
        assert_eq!(sum, [32767, -32768, 9, 0, 4, 6, 0, 11]);
    }
    if std::is_x86_feature_detected!("sse4.1") {
        // SAFETY: SSE4.1 is available and the mask lanes accept arbitrary bits.
        unsafe {
            let mask: __m128 = transmute([0x8000_0000u32, 0, 0xffc0_0001, 0x7fc0_0001]);
            let selected: [f32; 4] = transmute(_mm_blendv_ps(a, b, mask));
            let immediate: [f32; 4] = transmute(_mm_blend_ps(a, b, 0b1010));
            let inserted = _mm_insert_ps::<0x62>(a, b);
            let inserted_lanes: [f32; 4] = transmute(inserted);
            assert_eq!(selected, [10.0, 2.0, 30.0, 4.0]);
            assert_eq!(immediate, [1.0, 20.0, 3.0, 40.0]);
            assert_eq!(inserted_lanes, [1.0, 0.0, 20.0, 4.0]);
            assert_eq!(_mm_extract_ps(inserted, 2) as u32, 20.0f32.to_bits());
        }
    }
    if std::is_x86_feature_detected!("avx512f") {
        // SAFETY: AVX-512F is available.
        unsafe { masked_blocks() };
    }
    if std::is_x86_feature_detected!("avx512bw") {
        // SAFETY: AVX-512BW is available.
        unsafe { byte_alignment() };
    }
    if std::is_x86_feature_detected!("avx512vbmi") {
        // SAFETY: AVX-512VBMI is available.
        unsafe { byte_permutations() };
    }
    if std::is_x86_feature_detected!("avx") {
        // SAFETY: AVX is available.
        unsafe { reference_broadcasts() };
    }
    if std::is_x86_feature_detected!("avx512dq") {
        // SAFETY: AVX-512DQ is available.
        unsafe { grouped_broadcasts() };
    }
    println!("{low:?} {high:?}");
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
fn reference_broadcasts() {
    let value = _mm_setr_pd(3.0, -0.0);
    // SAFETY: the arrays contain the complete initialized vectors.
    unsafe {
        let vector: [f64; 4] = transmute(_mm256_broadcast_pd(&value));
        let scalar: [f64; 4] = transmute(_mm256_broadcast_sd(&13.0));
        let values = _mm256_setr_pd(1.0, 2.0, 3.0, 4.0);
        let indices = transmute([2u64, 1, 3, 0]);
        let variable: [f64; 4] = transmute(_mm256_permutevar_pd(values, indices));
        let blocks: [f64; 4] = transmute(_mm256_permute2f128_pd::<0x83>(values, _mm256_setr_pd(5.0, 6.0, 7.0, 8.0)));
        assert_eq!(vector, [3.0, -0.0, 3.0, -0.0]);
        assert_eq!(vector[3].to_bits(), (-0.0f64).to_bits());
        assert_eq!(scalar, [13.0; 4]);
        assert_eq!(variable, [2.0, 1.0, 4.0, 3.0]);
        assert_eq!(blocks, [7.0, 8.0, 0.0, 0.0]);
        println!("{vector:?} {scalar:?} {variable:?} {blocks:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512dq")]
fn grouped_broadcasts() {
    // SAFETY: the arrays contain the complete initialized vectors.
    unsafe {
        let small = _mm_setr_ps(1.0, 3.0, 5.0, 7.0);
        let low_two: [f32; 16] = transmute(_mm512_mask_broadcast_f32x2(_mm512_set1_ps(9.0), 0x8003, small));
        assert_eq!(&low_two[..3], &[1.0, 3.0, 9.0]);
        assert_eq!(low_two[15], 3.0);
        let low_four: [u32; 16] = transmute(_mm512_maskz_broadcast_i32x4(0x8005, transmute([1u32, 3, 5, 7])));
        assert_eq!(&low_four[..4], &[1, 0, 5, 0]);
        assert_eq!(low_four[15], 7);
        println!("{low_two:?} {low_four:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
fn masked_blocks() {
    let mut a = [0i32; 16];
    let mut b = [0i32; 16];
    for i in 0..16 {
        a[i] = i as i32;
        b[i] = 100 + i as i32;
    }
    // SAFETY: all arrays are the exact size of the integer vector.
    let (a, b): (__m512i, __m512i) = unsafe { (transmute(a), transmute(b)) };
    // SAFETY: the result has sixteen initialized words.
    let lanes: [i32; 16] = unsafe { transmute(_mm512_maskz_unpackhi_epi32(0x1111, a, b)) };
    assert_eq!(lanes, [2, 0, 0, 0, 6, 0, 0, 0, 10, 0, 0, 0, 14, 0, 0, 0]);

    // SAFETY: all conversions preserve the full vector layout and its bits.
    unsafe {
        let blocks: [i32; 16] = transmute(_mm512_maskz_shuffle_i32x4::<0b10_01_00_11>(0x8181, a, b));
        assert_eq!([blocks[0], blocks[7], blocks[8], blocks[15]], [12, 3, 104, 111]);
        let replacement = transmute([91i32, 92, 93, 94]);
        let insertion = _mm512_inserti32x4(a, replacement, 2);
        let extracted: [i32; 4] = transmute(_mm512_maskz_extracti32x4_epi32::<2>(0b1001, insertion));
        assert_eq!(extracted, [91, 0, 0, 94]);
        let aligned: [i32; 16] = transmute(_mm512_maskz_alignr_epi32::<19>(0x8001, a, b));
        assert_eq!(aligned[0], 103);
        assert_eq!(aligned[15], 2);
        assert_eq!(&aligned[1..15], &[0; 14]);

        let mut values = [0u32; 16];
        values[..3].copy_from_slice(&[31, 0x8000_0001, 0x4000_0011]);
        let index = transmute::<[u32; 16], __m512i>(values);
        let a: __m512 = transmute(a);
        let b: __m512 = transmute(b);
        let left: [u32; 16] = transmute(_mm512_mask_permutex2var_ps(a, 5, index, b));
        let indices: [u32; 16] = transmute(_mm512_mask2_permutex2var_ps(a, index, 5, b));
        assert_eq!(&left[..3], &[115, 1, 101]);
        assert_eq!(&indices[..3], &[115, 0x8000_0001, 101]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512bw")]
fn byte_alignment() {
    let mut a = [0u8; 64];
    let mut b = [0u8; 64];
    for i in 0..64 {
        a[i] = i as u8;
        b[i] = 100 + i as u8;
    }
    // SAFETY: each array occupies exactly one initialized 512-bit vector.
    unsafe {
        let a: __m512i = transmute(a);
        let b: __m512i = transmute(b);
        let negative: [u8; 64] = transmute(_mm512_alignr_epi8::<{ -1 }>(a, b));
        let overshift: [u8; 64] = transmute(_mm512_alignr_epi8::<256>(a, b));
        let zero_filled: [u8; 64] = transmute(_mm512_maskz_alignr_epi8::<19>(u64::MAX, a, b));
        assert_eq!(&negative[..3], &[115, 0, 1]);
        assert_eq!(&negative[16..19], &[131, 16, 17]);
        assert_eq!(overshift, [0; 64]);
        assert_eq!(&zero_filled[12..18], &[15, 0, 0, 0, 19, 20]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512vbmi")]
fn byte_permutations() {
    let mut index = [0u8; 64];
    index[..3].copy_from_slice(&[127, 130, 255]);
    // SAFETY: each conversion preserves all 512 bits.
    unsafe {
        let index: __m512i = transmute(index);
        let a: __m512i = transmute([3u8; 64]);
        let b: __m512i = transmute([8u8; 64]);
        let switched: [u8; 64] = transmute(_mm512_permutex2var_epi8(a, index, b));
        assert_eq!(&switched[..3], &[8, 3, 8]);
        assert_eq!(&switched[3..], &[3; 61]);
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
