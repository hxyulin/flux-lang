//! Bitwise conversions between packed x86 vector representations.
use super::{
    __m128, __m128d, __m128h, __m128i, __m256, __m256d, __m256h, __m256i, __m512,
    __m512d, __m512h, __m512i,
};

macro_rules! equal_width {
    ($($name:ident: $from:ty => $to:ty, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(value: $from) -> $to {
            // SAFETY: both types have the same size and accept every lane bit pattern.
            unsafe { crate::mem::transmute(value) }
        }
    )+};
}

macro_rules! extend {
    ($($name:ident: $from:ty => $to:ident, $feature:literal, $len:literal, $zero:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(value: $from) -> $to {
            // The upper lanes of a widening cast may be zero. Zero
            // extension explicitly requires that choice.
            let mut lanes = [$zero; $len];
            lanes[..value.0.len()].copy_from_slice(&value.0);
            $to(lanes)
        }
    )+};
}

macro_rules! truncate {
    ($($name:ident: $from:ty => $to:ident, $feature:literal, $len:literal, $zero:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(value: $from) -> $to {
            let mut lanes = [$zero; $len];
            lanes.copy_from_slice(&value.0[..$len]);
            $to(lanes)
        }
    )+};
}

equal_width! {
    _mm256_castpd_ph: __m256d => __m256h, "avx512fp16";
    _mm256_castpd_ps: __m256d => __m256, "avx";
    _mm256_castpd_si256: __m256d => __m256i, "avx";
    _mm256_castph_pd: __m256h => __m256d, "avx512fp16";
    _mm256_castph_ps: __m256h => __m256, "avx512fp16";
    _mm256_castph_si256: __m256h => __m256i, "avx512fp16";
    _mm256_castps_pd: __m256 => __m256d, "avx";
    _mm256_castps_ph: __m256 => __m256h, "avx512fp16";
    _mm256_castps_si256: __m256 => __m256i, "avx";
    _mm256_castsi256_pd: __m256i => __m256d, "avx";
    _mm256_castsi256_ph: __m256i => __m256h, "avx512fp16";
    _mm256_castsi256_ps: __m256i => __m256, "avx";
    _mm512_castpd_ph: __m512d => __m512h, "avx512fp16";
    _mm512_castpd_ps: __m512d => __m512, "avx512f";
    _mm512_castpd_si512: __m512d => __m512i, "avx512f";
    _mm512_castph_pd: __m512h => __m512d, "avx512fp16";
    _mm512_castph_ps: __m512h => __m512, "avx512fp16";
    _mm512_castph_si512: __m512h => __m512i, "avx512fp16";
    _mm512_castps_pd: __m512 => __m512d, "avx512f";
    _mm512_castps_ph: __m512 => __m512h, "avx512fp16";
    _mm512_castps_si512: __m512 => __m512i, "avx512f";
    _mm512_castsi512_pd: __m512i => __m512d, "avx512f";
    _mm512_castsi512_ph: __m512i => __m512h, "avx512fp16";
    _mm512_castsi512_ps: __m512i => __m512, "avx512f";
    _mm_castpd_ph: __m128d => __m128h, "avx512fp16";
    _mm_castpd_ps: __m128d => __m128, "sse2";
    _mm_castpd_si128: __m128d => __m128i, "sse2";
    _mm_castph_pd: __m128h => __m128d, "avx512fp16";
    _mm_castph_ps: __m128h => __m128, "avx512fp16";
    _mm_castph_si128: __m128h => __m128i, "avx512fp16";
    _mm_castps_pd: __m128 => __m128d, "sse2";
    _mm_castps_ph: __m128 => __m128h, "avx512fp16";
    _mm_castps_si128: __m128 => __m128i, "sse2";
    _mm_castsi128_pd: __m128i => __m128d, "sse2";
    _mm_castsi128_ph: __m128i => __m128h, "avx512fp16";
    _mm_castsi128_ps: __m128i => __m128, "sse2";
}

extend! {
    _mm256_castpd128_pd256: __m128d => __m256d, "avx", 4, 0.0;
    _mm256_castph128_ph256: __m128h => __m256h, "avx512fp16", 16, 0;
    _mm256_castps128_ps256: __m128 => __m256, "avx", 8, 0.0;
    _mm256_zextpd128_pd256: __m128d => __m256d, "avx", 4, 0.0;
    _mm256_zextph128_ph256: __m128h => __m256h, "avx512fp16", 16, 0;
    _mm256_zextps128_ps256: __m128 => __m256, "avx", 8, 0.0;
    _mm256_zextsi128_si256: __m128i => __m256i, "avx", 32, 0;
    _mm512_castpd128_pd512: __m128d => __m512d, "avx512f", 8, 0.0;
    _mm512_castpd256_pd512: __m256d => __m512d, "avx512f", 8, 0.0;
    _mm512_castph128_ph512: __m128h => __m512h, "avx512fp16", 32, 0;
    _mm512_castph256_ph512: __m256h => __m512h, "avx512fp16", 32, 0;
    _mm512_castps128_ps512: __m128 => __m512, "avx512f", 16, 0.0;
    _mm512_castps256_ps512: __m256 => __m512, "avx512f", 16, 0.0;
    _mm512_castsi256_si512: __m256i => __m512i, "avx512f", 64, 0;
    _mm512_zextpd128_pd512: __m128d => __m512d, "avx512f", 8, 0.0;
    _mm512_zextpd256_pd512: __m256d => __m512d, "avx512f", 8, 0.0;
    _mm512_zextph128_ph512: __m128h => __m512h, "avx512fp16", 32, 0;
    _mm512_zextph256_ph512: __m256h => __m512h, "avx512fp16", 32, 0;
    _mm512_zextps128_ps512: __m128 => __m512, "avx512f", 16, 0.0;
    _mm512_zextps256_ps512: __m256 => __m512, "avx512f", 16, 0.0;
    _mm512_zextsi128_si512: __m128i => __m512i, "avx512f", 64, 0;
    _mm512_zextsi256_si512: __m256i => __m512i, "avx512f", 64, 0;
}

truncate! {
    _mm256_castpd256_pd128: __m256d => __m128d, "avx", 2, 0.0;
    _mm256_castph256_ph128: __m256h => __m128h, "avx512fp16", 8, 0;
    _mm256_castps256_ps128: __m256 => __m128, "avx", 4, 0.0;
    _mm512_castpd512_pd128: __m512d => __m128d, "avx512f", 2, 0.0;
    _mm512_castpd512_pd256: __m512d => __m256d, "avx512f", 4, 0.0;
    _mm512_castph512_ph128: __m512h => __m128h, "avx512fp16", 8, 0;
    _mm512_castph512_ph256: __m512h => __m256h, "avx512fp16", 16, 0;
    _mm512_castps512_ps128: __m512 => __m128, "avx512f", 4, 0.0;
    _mm512_castps512_ps256: __m512 => __m256, "avx512f", 8, 0.0;
    _mm512_castsi512_si256: __m512i => __m256i, "avx512f", 32, 0;
}
