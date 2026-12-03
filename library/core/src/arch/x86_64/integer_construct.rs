//! Integer vectors constructed from ordinary scalar values.
use super::{__m128i, __m256i, __m512i, __mmask8, __mmask16, __mmask32, __mmask64, _mm256_set_m128i};
use crate::mem::transmute;

pub use super::_mm_setzero_si128 as _mm_undefined_si128;
pub use super::_mm256_setzero_si256 as _mm256_undefined_si256;
pub use super::_mm512_setzero_si512 as _mm512_setzero_epi32;
pub use super::_mm512_setzero_si512 as _mm512_undefined_epi32;

#[target_feature(enable = "avx")]
pub fn _mm256_setr_m128i(lo: __m128i, hi: __m128i) -> __m256i {
    _mm256_set_m128i(hi, lo)
}

macro_rules! low_integer_lane {
    ($($name:ident, $vec:ty, $word:ty, $count:literal, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(value: $vec) -> $word {
            // SAFETY: the integer lane array has the vector's complete layout.
            let words: [$word; $count] = unsafe { transmute(value) };
            words[0]
        }
    )+};
}

low_integer_lane! {
    _mm_cvtsi128_si16, __m128i, i16, 8, "avx512fp16";
    _mm_cvtsi128_si32, __m128i, i32, 4, "sse2";
    _mm256_cvtsi256_si32, __m256i, i32, 8, "avx";
    _mm512_cvtsi512_si32, __m512i, i32, 16, "avx512f";
}

#[target_feature(enable = "avx512fp16")]
pub fn _mm_cvtsi16_si128(value: i16) -> __m128i {
    // SAFETY: the eight initialized lanes contain the full representation.
    unsafe { transmute([value, 0, 0, 0, 0, 0, 0, 0]) }
}

macro_rules! lane_orders {
    (ascending, $lanes:expr) => { $lanes };
    (descending, $lanes:expr) => {{
        let mut lanes = $lanes;
        lanes.reverse();
        lanes
    }};
}

macro_rules! constructors {
    ($($name:ident, $vec:ty, $lane:ty, $feature:literal, $order:ident; [$($input:ident),+];)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name($($input: $lane),+) -> $vec {
            let lanes = lane_orders!($order, [$($input),+]);
            // SAFETY: the initialized lanes cover the whole vector.
            unsafe { transmute(lanes) }
        }
    )+};
}

macro_rules! repeated_groups {
    ($($name:ident, $lane:ty, $count:literal, $order:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        pub fn $name(first: $lane, second: $lane, third: $lane, fourth: $lane) -> __m512i {
            let group = lane_orders!($order, [first, second, third, fourth]);
            let mut lanes = [0; $count];
            for i in 0..$count {
                lanes[i] = group[i % 4];
            }
            // SAFETY: the repeated groups initialize precisely 64 bytes.
            unsafe { transmute(lanes) }
        }
    )+};
}

macro_rules! broadcasts {
    ($($name:ident, $vec:ty, $lane:ty, $count:literal, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(value: $lane) -> $vec {
            // SAFETY: the repeated scalar initializes every lane of the vector.
            unsafe { transmute([value; $count]) }
        }
    )+};
}

macro_rules! masked_broadcasts {
    (
        $($vec:ty, $lane:ty, $count:literal, $mask:ty, $feature:literal;
        $name:ident, $zero:ident, $mov:ident, $movz:ident;)+
    ) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(source: $vec, mask: $mask, value: $lane) -> $vec {
            // SAFETY: the repeated scalar initializes every lane of the vector.
            super::$mov(source, mask, unsafe { transmute([value; $count]) })
        }

        #[target_feature(enable = $feature)]
        pub fn $zero(mask: $mask, value: $lane) -> $vec {
            // SAFETY: the repeated scalar initializes every lane of the vector.
            super::$movz(mask, unsafe { transmute([value; $count]) })
        }
    )+};
}

constructors! {
    _mm256_set_epi16, __m256i, i16, "avx", descending;
    [
        e00, e01, e02, e03, e04, e05, e06, e07, e08, e09, e10, e11,
        e12, e13, e14, e15
    ];
    _mm256_set_epi8, __m256i, i8, "avx", descending;
    [
        e00, e01, e02, e03, e04, e05, e06, e07, e08, e09, e10, e11,
        e12, e13, e14, e15, e16, e17, e18, e19, e20, e21, e22, e23,
        e24, e25, e26, e27, e28, e29, e30, e31
    ];
    _mm256_setr_epi16, __m256i, i16, "avx", ascending;
    [
        e00, e01, e02, e03, e04, e05, e06, e07, e08, e09, e10, e11,
        e12, e13, e14, e15
    ];
    _mm256_setr_epi32, __m256i, i32, "avx", ascending;
    [e0, e1, e2, e3, e4, e5, e6, e7];
    _mm256_setr_epi64x, __m256i, i64, "avx", ascending;
    [a, b, c, d];
    _mm256_setr_epi8, __m256i, i8, "avx", ascending;
    [
        e00, e01, e02, e03, e04, e05, e06, e07, e08, e09, e10, e11,
        e12, e13, e14, e15, e16, e17, e18, e19, e20, e21, e22, e23,
        e24, e25, e26, e27, e28, e29, e30, e31
    ];
    _mm512_set_epi16, __m512i, i16, "avx512f", descending;
    [
        e31, e30, e29, e28, e27, e26, e25, e24, e23, e22, e21, e20,
        e19, e18, e17, e16, e15, e14, e13, e12, e11, e10, e9, e8,
        e7, e6, e5, e4, e3, e2, e1, e0
    ];
    _mm512_set_epi32, __m512i, i32, "avx512f", descending;
    [
        e15, e14, e13, e12, e11, e10, e9, e8, e7, e6, e5, e4,
        e3, e2, e1, e0
    ];
    _mm512_set_epi8, __m512i, i8, "avx512f", descending;
    [
        e63, e62, e61, e60, e59, e58, e57, e56, e55, e54, e53, e52,
        e51, e50, e49, e48, e47, e46, e45, e44, e43, e42, e41, e40,
        e39, e38, e37, e36, e35, e34, e33, e32, e31, e30, e29, e28,
        e27, e26, e25, e24, e23, e22, e21, e20, e19, e18, e17, e16,
        e15, e14, e13, e12, e11, e10, e9, e8, e7, e6, e5, e4,
        e3, e2, e1, e0
    ];
    _mm512_setr_epi32, __m512i, i32, "avx512f", ascending;
    [
        e15, e14, e13, e12, e11, e10, e9, e8, e7, e6, e5, e4,
        e3, e2, e1, e0
    ];
    _mm512_setr_epi64, __m512i, i64, "avx512f", ascending;
    [e0, e1, e2, e3, e4, e5, e6, e7];
    _mm_set_epi16, __m128i, i16, "sse2", descending;
    [e7, e6, e5, e4, e3, e2, e1, e0];
    _mm_set_epi8, __m128i, i8, "sse2", descending;
    [
        e15, e14, e13, e12, e11, e10, e9, e8, e7, e6, e5, e4,
        e3, e2, e1, e0
    ];
    _mm_setr_epi16, __m128i, i16, "sse2", ascending;
    [e7, e6, e5, e4, e3, e2, e1, e0];
}

repeated_groups! {
    _mm512_set4_epi32, i32, 16, descending;
    _mm512_set4_epi64, i64, 8, descending;
    _mm512_setr4_epi32, i32, 16, ascending;
    _mm512_setr4_epi64, i64, 8, ascending;
}

broadcasts! {
    _mm256_set1_epi16, __m256i, i16, 16, "avx";
    _mm256_set1_epi32, __m256i, i32, 8, "avx";
    _mm256_set1_epi64x, __m256i, i64, 4, "avx";
    _mm512_set1_epi16, __m512i, i16, 32, "avx512f";
    _mm512_set1_epi32, __m512i, i32, 16, "avx512f";
    _mm512_set1_epi64, __m512i, i64, 8, "avx512f";
    _mm512_set1_epi8, __m512i, i8, 64, "avx512f";
    _mm_set1_epi64x, __m128i, i64, 2, "sse2";
}

masked_broadcasts! {
    __m128i, i8, 16, __mmask16, "avx512bw,avx512vl";
    _mm_mask_set1_epi8, _mm_maskz_set1_epi8, _mm_mask_mov_epi8, _mm_maskz_mov_epi8;
    __m128i, i16, 8, __mmask8, "avx512bw,avx512vl";
    _mm_mask_set1_epi16, _mm_maskz_set1_epi16, _mm_mask_mov_epi16, _mm_maskz_mov_epi16;
    __m128i, i32, 4, __mmask8, "avx512f,avx512vl";
    _mm_mask_set1_epi32, _mm_maskz_set1_epi32, _mm_mask_mov_epi32, _mm_maskz_mov_epi32;
    __m128i, i64, 2, __mmask8, "avx512f,avx512vl";
    _mm_mask_set1_epi64, _mm_maskz_set1_epi64, _mm_mask_mov_epi64, _mm_maskz_mov_epi64;
    __m256i, i8, 32, __mmask32, "avx512bw,avx512vl";
    _mm256_mask_set1_epi8, _mm256_maskz_set1_epi8, _mm256_mask_mov_epi8, _mm256_maskz_mov_epi8;
    __m256i, i16, 16, __mmask16, "avx512bw,avx512vl";
    _mm256_mask_set1_epi16, _mm256_maskz_set1_epi16, _mm256_mask_mov_epi16, _mm256_maskz_mov_epi16;
    __m256i, i32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_mask_set1_epi32, _mm256_maskz_set1_epi32, _mm256_mask_mov_epi32, _mm256_maskz_mov_epi32;
    __m256i, i64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_mask_set1_epi64, _mm256_maskz_set1_epi64, _mm256_mask_mov_epi64, _mm256_maskz_mov_epi64;
    __m512i, i8, 64, __mmask64, "avx512bw";
    _mm512_mask_set1_epi8, _mm512_maskz_set1_epi8, _mm512_mask_mov_epi8, _mm512_maskz_mov_epi8;
    __m512i, i16, 32, __mmask32, "avx512bw";
    _mm512_mask_set1_epi16, _mm512_maskz_set1_epi16, _mm512_mask_mov_epi16, _mm512_maskz_mov_epi16;
    __m512i, i32, 16, __mmask16, "avx512f";
    _mm512_mask_set1_epi32, _mm512_maskz_set1_epi32, _mm512_mask_mov_epi32, _mm512_maskz_mov_epi32;
    __m512i, i64, 8, __mmask8, "avx512f";
    _mm512_mask_set1_epi64, _mm512_maskz_set1_epi64, _mm512_mask_mov_epi64, _mm512_maskz_mov_epi64;
}
