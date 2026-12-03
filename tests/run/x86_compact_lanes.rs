#[cfg(target_arch = "x86_64")]
fn main() {
    if std::is_x86_feature_detected!("avx512vbmi2") {
        // SAFETY: the target feature was detected.
        unsafe { compact_bytes() };
    }
    if std::is_x86_feature_detected!("avx512f") && std::is_x86_feature_detected!("avx512vl") {
        // SAFETY: both target features were detected.
        unsafe { expand_words() };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512vbmi2")]
fn compact_bytes() {
    use core::{arch::x86_64::*, mem::transmute};

    let mut input = [5i8; 64];
    input[0] = 11;
    input[63] = -3;
    let mask = (1 << 63) | 1;

    // SAFETY: all lane arrays have exactly the vector's initialized layout.
    let (value, fallback) = unsafe {
        (transmute::<[i8; 64], __m512i>(input), transmute::<[i8; 64], __m512i>([7; 64]))
    };
    // SAFETY: this result contains one complete vector of initialized bytes.
    let compacted: [i8; 64] = unsafe { transmute(_mm512_mask_compress_epi8(fallback, mask, value)) };
    assert_eq!(&compacted[..2], &[11, -3]);
    assert_eq!(&compacted[2..], &[7; 62]);

    let mut storage = [42; 3];
    // SAFETY: exactly two bytes are written and read. The zero mask has no memory access.
    unsafe {
        _mm512_mask_compressstoreu_epi8(storage.as_mut_ptr(), mask, value);
        _mm512_mask_compressstoreu_epi8(core::ptr::null_mut(), 0, value);
        assert_eq!(storage, [11, -3, 42]);
        let expanded: [i8; 64] = transmute(_mm512_maskz_expandloadu_epi8(mask, storage.as_ptr()));
        let empty: [i8; 64] = transmute(_mm512_maskz_expandloadu_epi8(0, core::ptr::null()));
        assert_eq!(expanded[0], 11);
        assert_eq!(expanded[63], -3);
        assert_eq!(&expanded[1..63], &[0; 62]);
        assert_eq!(empty, [0; 64]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl")]
fn expand_words() {
    use core::{arch::x86_64::*, mem::transmute};

    let data = [101, 102, 103, 104];
    let mask = 0xf5;
    // SAFETY: each integer array preserves all sixteen vector bytes.
    let (source, values): (__m128i, __m128i) = unsafe { (transmute([8i32; 4]), transmute(data)) };
    // SAFETY: the output contains four initialized words.
    let lanes: [i32; 4] = unsafe { transmute(_mm_mask_expand_epi32(source, mask, values)) };
    assert_eq!(lanes, [101, 8, 102, 8]);
    // SAFETY: only two words are read. Mask bits above lane three are ignored.
    let loaded: [i32; 4] = unsafe { transmute(_mm_mask_expandloadu_epi32(source, mask, data.as_ptr())) };
    assert_eq!(loaded, lanes);
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
