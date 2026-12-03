//! Packed integer comparisons and scalar lane masks.
use super::{__m128i, __m256i, __m512i, __mmask8, __mmask16, __mmask32, __mmask64};
use crate::mem::transmute;

macro_rules! lane_mask {
    ($lane:ty, $count:literal, $mask:ty; $a:ident, $b:ident; $matches:expr) => {{
        // SAFETY: signed and unsigned lane arrays preserve the vector's bytes.
        let (left, right): ([$lane; $count], [$lane; $count]) =
            unsafe { (transmute($a), transmute($b)) };
        let mut bits: $mask = 0;
        let bit: $mask = 1;
        for i in 0..$count {
            let ($a, $b) = (left[i], right[i]);
            if $matches {
                bits |= bit << i;
            }
        }
        bits
    }};
}

macro_rules! comparisons {
    (
        $vec:ident, $lane:ty, $count:literal, $mask:ty, $feature:literal;
        $name:ident, $masked:ident;
        $($predicate:literal, $op:ident, $masked_op:ident;)+
    ) => {
        #[rustc_legacy_const_generics(2)]
        #[target_feature(enable = $feature)]
        pub fn $name<const PREDICATE: i32>(a: $vec, b: $vec) -> $mask {
            const { assert!(PREDICATE >= 0 && PREDICATE < 8); }
            lane_mask!($lane, $count, $mask; a, b; match PREDICATE {
                0 => a == b,
                1 => a < b,
                2 => a <= b,
                3 => false,
                4 => a != b,
                5 => a >= b,
                6 => a > b,
                _ => true,
            })
        }

        #[rustc_legacy_const_generics(3)]
        #[target_feature(enable = $feature)]
        pub fn $masked<const PREDICATE: i32>(mask: $mask, a: $vec, b: $vec) -> $mask {
            mask & $name::<PREDICATE>(a, b)
        }

        $(
            #[target_feature(enable = $feature)]
            pub fn $op(a: $vec, b: $vec) -> $mask {
                $name::<$predicate>(a, b)
            }

            #[target_feature(enable = $feature)]
            pub fn $masked_op(mask: $mask, a: $vec, b: $vec) -> $mask {
                mask & $op(a, b)
            }
        )+
    };
}

macro_rules! bit_tests {
    (
        $vec:ident, $lane:ty, $count:literal, $mask:ty, $feature:literal;
        $test:ident, $masked_test:ident; $testn:ident, $masked_testn:ident
    ) => {
        #[target_feature(enable = $feature)]
        pub fn $test(a: $vec, b: $vec) -> $mask {
            lane_mask!($lane, $count, $mask; a, b; a & b != 0)
        }

        #[target_feature(enable = $feature)]
        pub fn $masked_test(mask: $mask, a: $vec, b: $vec) -> $mask {
            mask & $test(a, b)
        }

        #[target_feature(enable = $feature)]
        pub fn $testn(a: $vec, b: $vec) -> $mask {
            lane_mask!($lane, $count, $mask; a, b; a & b == 0)
        }

        #[target_feature(enable = $feature)]
        pub fn $masked_testn(mask: $mask, a: $vec, b: $vec) -> $mask {
            mask & $testn(a, b)
        }
    };
}

macro_rules! vector_comparisons {
    ($($vec:ident, $lane:ty, $count:literal, $feature:literal; $name:ident, $op:tt;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec, b: $vec) -> $vec {
            // SAFETY: both input vectors consist of exactly this many integer lanes.
            let (a, b): ([$lane; $count], [$lane; $count]) = unsafe { (transmute(a), transmute(b)) };
            let mut lanes = [0; $count];
            for i in 0..$count {
                if a[i] $op b[i] {
                    lanes[i] = -1;
                }
            }
            // SAFETY: lanes contains every byte of the output vector.
            unsafe { transmute::<[$lane; $count], $vec>(lanes) }
        }
    )+};
}

comparisons! {
    __m128i, i8, 16, __mmask16, "avx512bw,avx512vl";
    _mm_cmp_epi8_mask, _mm_mask_cmp_epi8_mask;
    0, _mm_cmpeq_epi8_mask, _mm_mask_cmpeq_epi8_mask;
    1, _mm_cmplt_epi8_mask, _mm_mask_cmplt_epi8_mask;
    2, _mm_cmple_epi8_mask, _mm_mask_cmple_epi8_mask;
    4, _mm_cmpneq_epi8_mask, _mm_mask_cmpneq_epi8_mask;
    5, _mm_cmpge_epi8_mask, _mm_mask_cmpge_epi8_mask;
    6, _mm_cmpgt_epi8_mask, _mm_mask_cmpgt_epi8_mask;
}
bit_tests! {
    __m128i, i8, 16, __mmask16, "avx512bw,avx512vl";
    _mm_test_epi8_mask, _mm_mask_test_epi8_mask; _mm_testn_epi8_mask, _mm_mask_testn_epi8_mask
}

comparisons! {
    __m128i, u8, 16, __mmask16, "avx512bw,avx512vl";
    _mm_cmp_epu8_mask, _mm_mask_cmp_epu8_mask;
    0, _mm_cmpeq_epu8_mask, _mm_mask_cmpeq_epu8_mask;
    1, _mm_cmplt_epu8_mask, _mm_mask_cmplt_epu8_mask;
    2, _mm_cmple_epu8_mask, _mm_mask_cmple_epu8_mask;
    4, _mm_cmpneq_epu8_mask, _mm_mask_cmpneq_epu8_mask;
    5, _mm_cmpge_epu8_mask, _mm_mask_cmpge_epu8_mask;
    6, _mm_cmpgt_epu8_mask, _mm_mask_cmpgt_epu8_mask;
}

comparisons! {
    __m128i, i16, 8, __mmask8, "avx512bw,avx512vl";
    _mm_cmp_epi16_mask, _mm_mask_cmp_epi16_mask;
    0, _mm_cmpeq_epi16_mask, _mm_mask_cmpeq_epi16_mask;
    1, _mm_cmplt_epi16_mask, _mm_mask_cmplt_epi16_mask;
    2, _mm_cmple_epi16_mask, _mm_mask_cmple_epi16_mask;
    4, _mm_cmpneq_epi16_mask, _mm_mask_cmpneq_epi16_mask;
    5, _mm_cmpge_epi16_mask, _mm_mask_cmpge_epi16_mask;
    6, _mm_cmpgt_epi16_mask, _mm_mask_cmpgt_epi16_mask;
}
bit_tests! {
    __m128i, i16, 8, __mmask8, "avx512bw,avx512vl";
    _mm_test_epi16_mask, _mm_mask_test_epi16_mask; _mm_testn_epi16_mask, _mm_mask_testn_epi16_mask
}

comparisons! {
    __m128i, u16, 8, __mmask8, "avx512bw,avx512vl";
    _mm_cmp_epu16_mask, _mm_mask_cmp_epu16_mask;
    0, _mm_cmpeq_epu16_mask, _mm_mask_cmpeq_epu16_mask;
    1, _mm_cmplt_epu16_mask, _mm_mask_cmplt_epu16_mask;
    2, _mm_cmple_epu16_mask, _mm_mask_cmple_epu16_mask;
    4, _mm_cmpneq_epu16_mask, _mm_mask_cmpneq_epu16_mask;
    5, _mm_cmpge_epu16_mask, _mm_mask_cmpge_epu16_mask;
    6, _mm_cmpgt_epu16_mask, _mm_mask_cmpgt_epu16_mask;
}

comparisons! {
    __m128i, i32, 4, __mmask8, "avx512f,avx512vl";
    _mm_cmp_epi32_mask, _mm_mask_cmp_epi32_mask;
    0, _mm_cmpeq_epi32_mask, _mm_mask_cmpeq_epi32_mask;
    1, _mm_cmplt_epi32_mask, _mm_mask_cmplt_epi32_mask;
    2, _mm_cmple_epi32_mask, _mm_mask_cmple_epi32_mask;
    4, _mm_cmpneq_epi32_mask, _mm_mask_cmpneq_epi32_mask;
    5, _mm_cmpge_epi32_mask, _mm_mask_cmpge_epi32_mask;
    6, _mm_cmpgt_epi32_mask, _mm_mask_cmpgt_epi32_mask;
}
bit_tests! {
    __m128i, i32, 4, __mmask8, "avx512f,avx512vl";
    _mm_test_epi32_mask, _mm_mask_test_epi32_mask; _mm_testn_epi32_mask, _mm_mask_testn_epi32_mask
}

comparisons! {
    __m128i, u32, 4, __mmask8, "avx512f,avx512vl";
    _mm_cmp_epu32_mask, _mm_mask_cmp_epu32_mask;
    0, _mm_cmpeq_epu32_mask, _mm_mask_cmpeq_epu32_mask;
    1, _mm_cmplt_epu32_mask, _mm_mask_cmplt_epu32_mask;
    2, _mm_cmple_epu32_mask, _mm_mask_cmple_epu32_mask;
    4, _mm_cmpneq_epu32_mask, _mm_mask_cmpneq_epu32_mask;
    5, _mm_cmpge_epu32_mask, _mm_mask_cmpge_epu32_mask;
    6, _mm_cmpgt_epu32_mask, _mm_mask_cmpgt_epu32_mask;
}

comparisons! {
    __m128i, i64, 2, __mmask8, "avx512f,avx512vl";
    _mm_cmp_epi64_mask, _mm_mask_cmp_epi64_mask;
    0, _mm_cmpeq_epi64_mask, _mm_mask_cmpeq_epi64_mask;
    1, _mm_cmplt_epi64_mask, _mm_mask_cmplt_epi64_mask;
    2, _mm_cmple_epi64_mask, _mm_mask_cmple_epi64_mask;
    4, _mm_cmpneq_epi64_mask, _mm_mask_cmpneq_epi64_mask;
    5, _mm_cmpge_epi64_mask, _mm_mask_cmpge_epi64_mask;
    6, _mm_cmpgt_epi64_mask, _mm_mask_cmpgt_epi64_mask;
}
bit_tests! {
    __m128i, i64, 2, __mmask8, "avx512f,avx512vl";
    _mm_test_epi64_mask, _mm_mask_test_epi64_mask; _mm_testn_epi64_mask, _mm_mask_testn_epi64_mask
}

comparisons! {
    __m128i, u64, 2, __mmask8, "avx512f,avx512vl";
    _mm_cmp_epu64_mask, _mm_mask_cmp_epu64_mask;
    0, _mm_cmpeq_epu64_mask, _mm_mask_cmpeq_epu64_mask;
    1, _mm_cmplt_epu64_mask, _mm_mask_cmplt_epu64_mask;
    2, _mm_cmple_epu64_mask, _mm_mask_cmple_epu64_mask;
    4, _mm_cmpneq_epu64_mask, _mm_mask_cmpneq_epu64_mask;
    5, _mm_cmpge_epu64_mask, _mm_mask_cmpge_epu64_mask;
    6, _mm_cmpgt_epu64_mask, _mm_mask_cmpgt_epu64_mask;
}

comparisons! {
    __m256i, i8, 32, __mmask32, "avx512bw,avx512vl";
    _mm256_cmp_epi8_mask, _mm256_mask_cmp_epi8_mask;
    0, _mm256_cmpeq_epi8_mask, _mm256_mask_cmpeq_epi8_mask;
    1, _mm256_cmplt_epi8_mask, _mm256_mask_cmplt_epi8_mask;
    2, _mm256_cmple_epi8_mask, _mm256_mask_cmple_epi8_mask;
    4, _mm256_cmpneq_epi8_mask, _mm256_mask_cmpneq_epi8_mask;
    5, _mm256_cmpge_epi8_mask, _mm256_mask_cmpge_epi8_mask;
    6, _mm256_cmpgt_epi8_mask, _mm256_mask_cmpgt_epi8_mask;
}
bit_tests! {
    __m256i, i8, 32, __mmask32, "avx512bw,avx512vl";
    _mm256_test_epi8_mask, _mm256_mask_test_epi8_mask; _mm256_testn_epi8_mask, _mm256_mask_testn_epi8_mask
}

comparisons! {
    __m256i, u8, 32, __mmask32, "avx512bw,avx512vl";
    _mm256_cmp_epu8_mask, _mm256_mask_cmp_epu8_mask;
    0, _mm256_cmpeq_epu8_mask, _mm256_mask_cmpeq_epu8_mask;
    1, _mm256_cmplt_epu8_mask, _mm256_mask_cmplt_epu8_mask;
    2, _mm256_cmple_epu8_mask, _mm256_mask_cmple_epu8_mask;
    4, _mm256_cmpneq_epu8_mask, _mm256_mask_cmpneq_epu8_mask;
    5, _mm256_cmpge_epu8_mask, _mm256_mask_cmpge_epu8_mask;
    6, _mm256_cmpgt_epu8_mask, _mm256_mask_cmpgt_epu8_mask;
}

comparisons! {
    __m256i, i16, 16, __mmask16, "avx512bw,avx512vl";
    _mm256_cmp_epi16_mask, _mm256_mask_cmp_epi16_mask;
    0, _mm256_cmpeq_epi16_mask, _mm256_mask_cmpeq_epi16_mask;
    1, _mm256_cmplt_epi16_mask, _mm256_mask_cmplt_epi16_mask;
    2, _mm256_cmple_epi16_mask, _mm256_mask_cmple_epi16_mask;
    4, _mm256_cmpneq_epi16_mask, _mm256_mask_cmpneq_epi16_mask;
    5, _mm256_cmpge_epi16_mask, _mm256_mask_cmpge_epi16_mask;
    6, _mm256_cmpgt_epi16_mask, _mm256_mask_cmpgt_epi16_mask;
}
bit_tests! {
    __m256i, i16, 16, __mmask16, "avx512bw,avx512vl";
    _mm256_test_epi16_mask, _mm256_mask_test_epi16_mask; _mm256_testn_epi16_mask, _mm256_mask_testn_epi16_mask
}

comparisons! {
    __m256i, u16, 16, __mmask16, "avx512bw,avx512vl";
    _mm256_cmp_epu16_mask, _mm256_mask_cmp_epu16_mask;
    0, _mm256_cmpeq_epu16_mask, _mm256_mask_cmpeq_epu16_mask;
    1, _mm256_cmplt_epu16_mask, _mm256_mask_cmplt_epu16_mask;
    2, _mm256_cmple_epu16_mask, _mm256_mask_cmple_epu16_mask;
    4, _mm256_cmpneq_epu16_mask, _mm256_mask_cmpneq_epu16_mask;
    5, _mm256_cmpge_epu16_mask, _mm256_mask_cmpge_epu16_mask;
    6, _mm256_cmpgt_epu16_mask, _mm256_mask_cmpgt_epu16_mask;
}

comparisons! {
    __m256i, i32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_cmp_epi32_mask, _mm256_mask_cmp_epi32_mask;
    0, _mm256_cmpeq_epi32_mask, _mm256_mask_cmpeq_epi32_mask;
    1, _mm256_cmplt_epi32_mask, _mm256_mask_cmplt_epi32_mask;
    2, _mm256_cmple_epi32_mask, _mm256_mask_cmple_epi32_mask;
    4, _mm256_cmpneq_epi32_mask, _mm256_mask_cmpneq_epi32_mask;
    5, _mm256_cmpge_epi32_mask, _mm256_mask_cmpge_epi32_mask;
    6, _mm256_cmpgt_epi32_mask, _mm256_mask_cmpgt_epi32_mask;
}
bit_tests! {
    __m256i, i32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_test_epi32_mask, _mm256_mask_test_epi32_mask; _mm256_testn_epi32_mask, _mm256_mask_testn_epi32_mask
}

comparisons! {
    __m256i, u32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_cmp_epu32_mask, _mm256_mask_cmp_epu32_mask;
    0, _mm256_cmpeq_epu32_mask, _mm256_mask_cmpeq_epu32_mask;
    1, _mm256_cmplt_epu32_mask, _mm256_mask_cmplt_epu32_mask;
    2, _mm256_cmple_epu32_mask, _mm256_mask_cmple_epu32_mask;
    4, _mm256_cmpneq_epu32_mask, _mm256_mask_cmpneq_epu32_mask;
    5, _mm256_cmpge_epu32_mask, _mm256_mask_cmpge_epu32_mask;
    6, _mm256_cmpgt_epu32_mask, _mm256_mask_cmpgt_epu32_mask;
}

comparisons! {
    __m256i, i64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_cmp_epi64_mask, _mm256_mask_cmp_epi64_mask;
    0, _mm256_cmpeq_epi64_mask, _mm256_mask_cmpeq_epi64_mask;
    1, _mm256_cmplt_epi64_mask, _mm256_mask_cmplt_epi64_mask;
    2, _mm256_cmple_epi64_mask, _mm256_mask_cmple_epi64_mask;
    4, _mm256_cmpneq_epi64_mask, _mm256_mask_cmpneq_epi64_mask;
    5, _mm256_cmpge_epi64_mask, _mm256_mask_cmpge_epi64_mask;
    6, _mm256_cmpgt_epi64_mask, _mm256_mask_cmpgt_epi64_mask;
}
bit_tests! {
    __m256i, i64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_test_epi64_mask, _mm256_mask_test_epi64_mask; _mm256_testn_epi64_mask, _mm256_mask_testn_epi64_mask
}

comparisons! {
    __m256i, u64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_cmp_epu64_mask, _mm256_mask_cmp_epu64_mask;
    0, _mm256_cmpeq_epu64_mask, _mm256_mask_cmpeq_epu64_mask;
    1, _mm256_cmplt_epu64_mask, _mm256_mask_cmplt_epu64_mask;
    2, _mm256_cmple_epu64_mask, _mm256_mask_cmple_epu64_mask;
    4, _mm256_cmpneq_epu64_mask, _mm256_mask_cmpneq_epu64_mask;
    5, _mm256_cmpge_epu64_mask, _mm256_mask_cmpge_epu64_mask;
    6, _mm256_cmpgt_epu64_mask, _mm256_mask_cmpgt_epu64_mask;
}

comparisons! {
    __m512i, i8, 64, __mmask64, "avx512bw";
    _mm512_cmp_epi8_mask, _mm512_mask_cmp_epi8_mask;
    0, _mm512_cmpeq_epi8_mask, _mm512_mask_cmpeq_epi8_mask;
    1, _mm512_cmplt_epi8_mask, _mm512_mask_cmplt_epi8_mask;
    2, _mm512_cmple_epi8_mask, _mm512_mask_cmple_epi8_mask;
    4, _mm512_cmpneq_epi8_mask, _mm512_mask_cmpneq_epi8_mask;
    5, _mm512_cmpge_epi8_mask, _mm512_mask_cmpge_epi8_mask;
    6, _mm512_cmpgt_epi8_mask, _mm512_mask_cmpgt_epi8_mask;
}
bit_tests! {
    __m512i, i8, 64, __mmask64, "avx512bw";
    _mm512_test_epi8_mask, _mm512_mask_test_epi8_mask; _mm512_testn_epi8_mask, _mm512_mask_testn_epi8_mask
}

comparisons! {
    __m512i, u8, 64, __mmask64, "avx512bw";
    _mm512_cmp_epu8_mask, _mm512_mask_cmp_epu8_mask;
    0, _mm512_cmpeq_epu8_mask, _mm512_mask_cmpeq_epu8_mask;
    1, _mm512_cmplt_epu8_mask, _mm512_mask_cmplt_epu8_mask;
    2, _mm512_cmple_epu8_mask, _mm512_mask_cmple_epu8_mask;
    4, _mm512_cmpneq_epu8_mask, _mm512_mask_cmpneq_epu8_mask;
    5, _mm512_cmpge_epu8_mask, _mm512_mask_cmpge_epu8_mask;
    6, _mm512_cmpgt_epu8_mask, _mm512_mask_cmpgt_epu8_mask;
}

comparisons! {
    __m512i, i16, 32, __mmask32, "avx512bw";
    _mm512_cmp_epi16_mask, _mm512_mask_cmp_epi16_mask;
    0, _mm512_cmpeq_epi16_mask, _mm512_mask_cmpeq_epi16_mask;
    1, _mm512_cmplt_epi16_mask, _mm512_mask_cmplt_epi16_mask;
    2, _mm512_cmple_epi16_mask, _mm512_mask_cmple_epi16_mask;
    4, _mm512_cmpneq_epi16_mask, _mm512_mask_cmpneq_epi16_mask;
    5, _mm512_cmpge_epi16_mask, _mm512_mask_cmpge_epi16_mask;
    6, _mm512_cmpgt_epi16_mask, _mm512_mask_cmpgt_epi16_mask;
}
bit_tests! {
    __m512i, i16, 32, __mmask32, "avx512bw";
    _mm512_test_epi16_mask, _mm512_mask_test_epi16_mask; _mm512_testn_epi16_mask, _mm512_mask_testn_epi16_mask
}

comparisons! {
    __m512i, u16, 32, __mmask32, "avx512bw";
    _mm512_cmp_epu16_mask, _mm512_mask_cmp_epu16_mask;
    0, _mm512_cmpeq_epu16_mask, _mm512_mask_cmpeq_epu16_mask;
    1, _mm512_cmplt_epu16_mask, _mm512_mask_cmplt_epu16_mask;
    2, _mm512_cmple_epu16_mask, _mm512_mask_cmple_epu16_mask;
    4, _mm512_cmpneq_epu16_mask, _mm512_mask_cmpneq_epu16_mask;
    5, _mm512_cmpge_epu16_mask, _mm512_mask_cmpge_epu16_mask;
    6, _mm512_cmpgt_epu16_mask, _mm512_mask_cmpgt_epu16_mask;
}

comparisons! {
    __m512i, i32, 16, __mmask16, "avx512f";
    _mm512_cmp_epi32_mask, _mm512_mask_cmp_epi32_mask;
    0, _mm512_cmpeq_epi32_mask, _mm512_mask_cmpeq_epi32_mask;
    1, _mm512_cmplt_epi32_mask, _mm512_mask_cmplt_epi32_mask;
    2, _mm512_cmple_epi32_mask, _mm512_mask_cmple_epi32_mask;
    4, _mm512_cmpneq_epi32_mask, _mm512_mask_cmpneq_epi32_mask;
    5, _mm512_cmpge_epi32_mask, _mm512_mask_cmpge_epi32_mask;
    6, _mm512_cmpgt_epi32_mask, _mm512_mask_cmpgt_epi32_mask;
}
bit_tests! {
    __m512i, i32, 16, __mmask16, "avx512f";
    _mm512_test_epi32_mask, _mm512_mask_test_epi32_mask; _mm512_testn_epi32_mask, _mm512_mask_testn_epi32_mask
}

comparisons! {
    __m512i, u32, 16, __mmask16, "avx512f";
    _mm512_cmp_epu32_mask, _mm512_mask_cmp_epu32_mask;
    0, _mm512_cmpeq_epu32_mask, _mm512_mask_cmpeq_epu32_mask;
    1, _mm512_cmplt_epu32_mask, _mm512_mask_cmplt_epu32_mask;
    2, _mm512_cmple_epu32_mask, _mm512_mask_cmple_epu32_mask;
    4, _mm512_cmpneq_epu32_mask, _mm512_mask_cmpneq_epu32_mask;
    5, _mm512_cmpge_epu32_mask, _mm512_mask_cmpge_epu32_mask;
    6, _mm512_cmpgt_epu32_mask, _mm512_mask_cmpgt_epu32_mask;
}

comparisons! {
    __m512i, i64, 8, __mmask8, "avx512f";
    _mm512_cmp_epi64_mask, _mm512_mask_cmp_epi64_mask;
    0, _mm512_cmpeq_epi64_mask, _mm512_mask_cmpeq_epi64_mask;
    1, _mm512_cmplt_epi64_mask, _mm512_mask_cmplt_epi64_mask;
    2, _mm512_cmple_epi64_mask, _mm512_mask_cmple_epi64_mask;
    4, _mm512_cmpneq_epi64_mask, _mm512_mask_cmpneq_epi64_mask;
    5, _mm512_cmpge_epi64_mask, _mm512_mask_cmpge_epi64_mask;
    6, _mm512_cmpgt_epi64_mask, _mm512_mask_cmpgt_epi64_mask;
}
bit_tests! {
    __m512i, i64, 8, __mmask8, "avx512f";
    _mm512_test_epi64_mask, _mm512_mask_test_epi64_mask; _mm512_testn_epi64_mask, _mm512_mask_testn_epi64_mask
}

comparisons! {
    __m512i, u64, 8, __mmask8, "avx512f";
    _mm512_cmp_epu64_mask, _mm512_mask_cmp_epu64_mask;
    0, _mm512_cmpeq_epu64_mask, _mm512_mask_cmpeq_epu64_mask;
    1, _mm512_cmplt_epu64_mask, _mm512_mask_cmplt_epu64_mask;
    2, _mm512_cmple_epu64_mask, _mm512_mask_cmple_epu64_mask;
    4, _mm512_cmpneq_epu64_mask, _mm512_mask_cmpneq_epu64_mask;
    5, _mm512_cmpge_epu64_mask, _mm512_mask_cmpge_epu64_mask;
    6, _mm512_cmpgt_epu64_mask, _mm512_mask_cmpgt_epu64_mask;
}

vector_comparisons! {
    __m128i, i8, 16, "sse2"; _mm_cmplt_epi8, <;
    __m128i, i16, 8, "sse2"; _mm_cmplt_epi16, <;
    __m128i, i32, 4, "sse2"; _mm_cmplt_epi32, <;
    __m128i, i64, 2, "sse4.1"; _mm_cmpeq_epi64, ==;
    __m128i, i64, 2, "sse4.2"; _mm_cmpgt_epi64, >;
    __m256i, i16, 16, "avx2"; _mm256_cmpeq_epi16, ==;
    __m256i, i16, 16, "avx2"; _mm256_cmpgt_epi16, >;
    __m256i, i32, 8, "avx2"; _mm256_cmpeq_epi32, ==;
    __m256i, i32, 8, "avx2"; _mm256_cmpgt_epi32, >;
    __m256i, i64, 4, "avx2"; _mm256_cmpeq_epi64, ==;
    __m256i, i64, 4, "avx2"; _mm256_cmpgt_epi64, >;
}
