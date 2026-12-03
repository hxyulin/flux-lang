//! Repeat low register lanes and 128- or 256-bit lane groups.
use super::{
    __m128, __m128d, __m128i, __m256, __m256d, __m256i, __m512, __m512d, __m512i,
    __mmask8, __mmask16, __mmask32, __mmask64,
};
use crate::mem::transmute;

macro_rules! broadcast_into {
    ($input:ty, $lanes:literal, $output:ty, $count:literal, $lane:ty, $repeat:literal;
        $value:expr, $fallback:expr, $mask:expr) => {{
        // SAFETY: the input lane array contains exactly the bytes of the vector.
        let values = unsafe { transmute::<$input, [$lane; $lanes]>($value) };
        let mut result: [$lane; $count] = $fallback;
        for i in 0..$count {
            if ($mask >> i) & 1 != 0 {
                result[i] = values[i % $repeat];
            }
        }
        // SAFETY: the result has the complete initialized output layout.
        unsafe { transmute::<[$lane; $count], $output>(result) }
    }};
}

macro_rules! register_broadcasts {
    ($($input:ty, $lanes:literal, $output:ty, $count:literal, $lane:ty, $period:literal, $mask:ty;
        [$($plain:ident, $feature:literal)?] [$($merge:ident, $merge_feature:literal)?]
        [$($zero:ident, $zero_feature:literal)?];)+) => {$(
        $(
            #[target_feature(enable = $feature)]
            pub fn $plain(value: $input) -> $output {
                broadcast_into!($input, $lanes, $output, $count, $lane, $period;
                    value, [0 as $lane; $count], u64::MAX)
            }
        )?

        $(
            #[target_feature(enable = $merge_feature)]
            pub fn $merge(source: $output, mask: $mask, value: $input) -> $output {
                // SAFETY: the source lane array has exactly the bytes of the output vector.
                let fallback = unsafe { transmute(source) };
                broadcast_into!($input, $lanes, $output, $count, $lane, $period;
                    value, fallback, mask as u64)
            }
        )?

        $(
            #[target_feature(enable = $zero_feature)]
            pub fn $zero(mask: $mask, value: $input) -> $output {
                broadcast_into!($input, $lanes, $output, $count, $lane, $period;
                    value, [0 as $lane; $count], mask as u64)
            }
        )?
    )+};
}

macro_rules! numeric_mask_broadcasts {
    ($($name:ident, $mask:ty, $vec:ty, $lane:ty, $count:literal, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(mask: $mask) -> $vec {
            // SAFETY: the lane array initializes every byte of the output vector.
            unsafe { transmute::<[$lane; $count], $vec>([mask as $lane; $count]) }
        }
    )+};
}

numeric_mask_broadcasts! {
    _mm_broadcastmb_epi64, __mmask8, __m128i, u64, 2, "avx512cd,avx512vl";
    _mm256_broadcastmb_epi64, __mmask8, __m256i, u64, 4, "avx512cd,avx512vl";
    _mm512_broadcastmb_epi64, __mmask8, __m512i, u64, 8, "avx512cd";
    _mm_broadcastmw_epi32, __mmask16, __m128i, u32, 4, "avx512cd,avx512vl";
    _mm256_broadcastmw_epi32, __mmask16, __m256i, u32, 8, "avx512cd,avx512vl";
    _mm512_broadcastmw_epi32, __mmask16, __m512i, u32, 16, "avx512cd";
}

#[target_feature(enable = "avx")]
pub fn _mm_broadcast_ss(value: &f32) -> __m128 {
    __m128([*value; 4])
}

#[target_feature(enable = "avx")]
pub fn _mm256_broadcast_ss(value: &f32) -> __m256 {
    __m256([*value; 8])
}

#[target_feature(enable = "avx")]
pub fn _mm256_broadcast_sd(value: &f64) -> __m256d {
    __m256d([*value; 4])
}

#[target_feature(enable = "avx")]
pub fn _mm256_broadcast_ps(value: &__m128) -> __m256 {
    let [a, b, c, d] = value.0;
    __m256([a, b, c, d, a, b, c, d])
}

#[target_feature(enable = "avx")]
pub fn _mm256_broadcast_pd(value: &__m128d) -> __m256d {
    let [a, b] = value.0;
    __m256d([a, b, a, b])
}

register_broadcasts! {
    __m128i, 4, __m128i, 4, u32, 2, __mmask8;
    [_mm_broadcast_i32x2, "avx512dq,avx512vl"] [_mm_mask_broadcast_i32x2, "avx512dq,avx512vl"] [_mm_maskz_broadcast_i32x2, "avx512dq,avx512vl"];
    __m128i, 16, __m128i, 16, u8, 1, __mmask16;
    [_mm_broadcastb_epi8, "avx2"] [_mm_mask_broadcastb_epi8, "avx512bw,avx512vl"] [_mm_maskz_broadcastb_epi8, "avx512bw,avx512vl"];
    __m128i, 4, __m128i, 4, u32, 1, __mmask8;
    [_mm_broadcastd_epi32, "avx2"] [_mm_mask_broadcastd_epi32, "avx512f,avx512vl"] [_mm_maskz_broadcastd_epi32, "avx512f,avx512vl"];
    __m128i, 2, __m128i, 2, u64, 1, __mmask8;
    [_mm_broadcastq_epi64, "avx2"] [_mm_mask_broadcastq_epi64, "avx512f,avx512vl"] [_mm_maskz_broadcastq_epi64, "avx512f,avx512vl"];
    __m128d, 2, __m128d, 2, f64, 1, __mmask8;
    [_mm_broadcastsd_pd, "avx2"] [] [];
    __m128i, 2, __m256i, 4, u64, 2, __mmask8;
    [_mm_broadcastsi128_si256, "avx2"] [] [];
    __m128, 4, __m128, 4, f32, 1, __mmask8;
    [_mm_broadcastss_ps, "avx2"] [_mm_mask_broadcastss_ps, "avx512f,avx512vl"] [_mm_maskz_broadcastss_ps, "avx512f,avx512vl"];
    __m128i, 8, __m128i, 8, u16, 1, __mmask8;
    [_mm_broadcastw_epi16, "avx2"] [_mm_mask_broadcastw_epi16, "avx512bw,avx512vl"] [_mm_maskz_broadcastw_epi16, "avx512bw,avx512vl"];
    __m128, 4, __m256, 8, f32, 2, __mmask8;
    [_mm256_broadcast_f32x2, "avx512dq,avx512vl"] [_mm256_mask_broadcast_f32x2, "avx512dq,avx512vl"] [_mm256_maskz_broadcast_f32x2, "avx512dq,avx512vl"];
    __m128, 4, __m256, 8, f32, 4, __mmask8;
    [_mm256_broadcast_f32x4, "avx512f,avx512vl"] [_mm256_mask_broadcast_f32x4, "avx512f,avx512vl"] [_mm256_maskz_broadcast_f32x4, "avx512f,avx512vl"];
    __m128d, 2, __m256d, 4, f64, 2, __mmask8;
    [_mm256_broadcast_f64x2, "avx512dq,avx512vl"] [_mm256_mask_broadcast_f64x2, "avx512dq,avx512vl"] [_mm256_maskz_broadcast_f64x2, "avx512dq,avx512vl"];
    __m128i, 4, __m256i, 8, u32, 2, __mmask8;
    [_mm256_broadcast_i32x2, "avx512dq,avx512vl"] [_mm256_mask_broadcast_i32x2, "avx512dq,avx512vl"] [_mm256_maskz_broadcast_i32x2, "avx512dq,avx512vl"];
    __m128i, 4, __m256i, 8, u32, 4, __mmask8;
    [_mm256_broadcast_i32x4, "avx512f,avx512vl"] [_mm256_mask_broadcast_i32x4, "avx512f,avx512vl"] [_mm256_maskz_broadcast_i32x4, "avx512f,avx512vl"];
    __m128i, 2, __m256i, 4, u64, 2, __mmask8;
    [_mm256_broadcast_i64x2, "avx512dq,avx512vl"] [_mm256_mask_broadcast_i64x2, "avx512dq,avx512vl"] [_mm256_maskz_broadcast_i64x2, "avx512dq,avx512vl"];
    __m128i, 16, __m256i, 32, u8, 1, __mmask32;
    [_mm256_broadcastb_epi8, "avx2"] [_mm256_mask_broadcastb_epi8, "avx512bw,avx512vl"] [_mm256_maskz_broadcastb_epi8, "avx512bw,avx512vl"];
    __m128i, 4, __m256i, 8, u32, 1, __mmask8;
    [_mm256_broadcastd_epi32, "avx2"] [_mm256_mask_broadcastd_epi32, "avx512f,avx512vl"] [_mm256_maskz_broadcastd_epi32, "avx512f,avx512vl"];
    __m128i, 2, __m256i, 4, u64, 1, __mmask8;
    [_mm256_broadcastq_epi64, "avx2"] [_mm256_mask_broadcastq_epi64, "avx512f,avx512vl"] [_mm256_maskz_broadcastq_epi64, "avx512f,avx512vl"];
    __m128d, 2, __m256d, 4, f64, 1, __mmask8;
    [_mm256_broadcastsd_pd, "avx2"] [_mm256_mask_broadcastsd_pd, "avx512f,avx512vl"] [_mm256_maskz_broadcastsd_pd, "avx512f,avx512vl"];
    __m128i, 2, __m256i, 4, u64, 2, __mmask8;
    [_mm256_broadcastsi128_si256, "avx2"] [] [];
    __m128, 4, __m256, 8, f32, 1, __mmask8;
    [_mm256_broadcastss_ps, "avx2"] [_mm256_mask_broadcastss_ps, "avx512f,avx512vl"] [_mm256_maskz_broadcastss_ps, "avx512f,avx512vl"];
    __m128i, 8, __m256i, 16, u16, 1, __mmask16;
    [_mm256_broadcastw_epi16, "avx2"] [_mm256_mask_broadcastw_epi16, "avx512bw,avx512vl"] [_mm256_maskz_broadcastw_epi16, "avx512bw,avx512vl"];
    __m128, 4, __m512, 16, f32, 2, __mmask16;
    [_mm512_broadcast_f32x2, "avx512dq"] [_mm512_mask_broadcast_f32x2, "avx512dq"] [_mm512_maskz_broadcast_f32x2, "avx512dq"];
    __m128, 4, __m512, 16, f32, 4, __mmask16;
    [_mm512_broadcast_f32x4, "avx512f"] [_mm512_mask_broadcast_f32x4, "avx512f"] [_mm512_maskz_broadcast_f32x4, "avx512f"];
    __m256, 8, __m512, 16, f32, 8, __mmask16;
    [_mm512_broadcast_f32x8, "avx512dq"] [_mm512_mask_broadcast_f32x8, "avx512dq"] [_mm512_maskz_broadcast_f32x8, "avx512dq"];
    __m128d, 2, __m512d, 8, f64, 2, __mmask8;
    [_mm512_broadcast_f64x2, "avx512dq"] [_mm512_mask_broadcast_f64x2, "avx512dq"] [_mm512_maskz_broadcast_f64x2, "avx512dq"];
    __m256d, 4, __m512d, 8, f64, 4, __mmask8;
    [_mm512_broadcast_f64x4, "avx512f"] [_mm512_mask_broadcast_f64x4, "avx512f"] [_mm512_maskz_broadcast_f64x4, "avx512f"];
    __m128i, 4, __m512i, 16, u32, 2, __mmask16;
    [_mm512_broadcast_i32x2, "avx512dq"] [_mm512_mask_broadcast_i32x2, "avx512dq"] [_mm512_maskz_broadcast_i32x2, "avx512dq"];
    __m128i, 4, __m512i, 16, u32, 4, __mmask16;
    [_mm512_broadcast_i32x4, "avx512f"] [_mm512_mask_broadcast_i32x4, "avx512f"] [_mm512_maskz_broadcast_i32x4, "avx512f"];
    __m256i, 8, __m512i, 16, u32, 8, __mmask16;
    [_mm512_broadcast_i32x8, "avx512dq"] [_mm512_mask_broadcast_i32x8, "avx512dq"] [_mm512_maskz_broadcast_i32x8, "avx512dq"];
    __m128i, 2, __m512i, 8, u64, 2, __mmask8;
    [_mm512_broadcast_i64x2, "avx512dq"] [_mm512_mask_broadcast_i64x2, "avx512dq"] [_mm512_maskz_broadcast_i64x2, "avx512dq"];
    __m256i, 4, __m512i, 8, u64, 4, __mmask8;
    [_mm512_broadcast_i64x4, "avx512f"] [_mm512_mask_broadcast_i64x4, "avx512f"] [_mm512_maskz_broadcast_i64x4, "avx512f"];
    __m128i, 16, __m512i, 64, u8, 1, __mmask64;
    [_mm512_broadcastb_epi8, "avx512bw"] [_mm512_mask_broadcastb_epi8, "avx512bw"] [_mm512_maskz_broadcastb_epi8, "avx512bw"];
    __m128i, 4, __m512i, 16, u32, 1, __mmask16;
    [_mm512_broadcastd_epi32, "avx512f"] [_mm512_mask_broadcastd_epi32, "avx512f"] [_mm512_maskz_broadcastd_epi32, "avx512f"];
    __m128i, 2, __m512i, 8, u64, 1, __mmask8;
    [_mm512_broadcastq_epi64, "avx512f"] [_mm512_mask_broadcastq_epi64, "avx512f"] [_mm512_maskz_broadcastq_epi64, "avx512f"];
    __m128d, 2, __m512d, 8, f64, 1, __mmask8;
    [_mm512_broadcastsd_pd, "avx512f"] [_mm512_mask_broadcastsd_pd, "avx512f"] [_mm512_maskz_broadcastsd_pd, "avx512f"];
    __m128, 4, __m512, 16, f32, 1, __mmask16;
    [_mm512_broadcastss_ps, "avx512f"] [_mm512_mask_broadcastss_ps, "avx512f"] [_mm512_maskz_broadcastss_ps, "avx512f"];
    __m128i, 8, __m512i, 32, u16, 1, __mmask32;
    [_mm512_broadcastw_epi16, "avx512bw"] [_mm512_mask_broadcastw_epi16, "avx512bw"] [_mm512_maskz_broadcastw_epi16, "avx512bw"];
}
