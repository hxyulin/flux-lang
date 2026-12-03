//! Packed integer arithmetic and bitwise operations on lane representations.
use super::{
    __m128, __m128d, __m128i, __m256, __m256d, __m256i, __m512, __m512d, __m512i, __mmask8,
    __mmask16, __mmask32, __mmask64,
};
use crate::mem::transmute;
use crate::ops::{BitAnd, BitOr, BitXor};

macro_rules! apply_lanes {
    ($vec:ident, $lane:ty, $count:literal; $source:expr, $bits:expr; [$($arg:ident),+], $op:path) => {{
        // SAFETY: the vector and lane array have equal sizes and accept all bit patterns.
        $(let $arg: [$lane; $count] = unsafe { transmute($arg) };)+
        let mut lanes: [$lane; $count] = $source;
        for i in 0..$count {
            if ($bits >> i) & 1 != 0 {
                lanes[i] = $op($($arg[i]),+);
            }
        }
        // SAFETY: the lane array contains every byte of the vector.
        unsafe { transmute::<[$lane; $count], $vec>(lanes) }
    }};
}

macro_rules! integer_ops {
    (
        $vec:ident, $lane:ty, $count:literal, $mask:ty;
        $($inputs:tt $op:path; $plain:tt $masked:tt;)+
    ) => {$(
        integer_ops!(@plain $vec, $lane, $count; $plain; $inputs $op);
        integer_ops!(@masked $vec, $lane, $count, $mask; $masked; $inputs $op);
    )+};

    (@plain $vec:ident, $lane:ty, $count:literal; []; $inputs:tt $op:path) => {};
    (
        @plain $vec:ident, $lane:ty, $count:literal;
        [$name:ident, $feature:literal]; [$($arg:ident),+] $op:path
    ) => {
        #[target_feature(enable = $feature)]
        pub fn $name($($arg: $vec),+) -> $vec {
            apply_lanes!($vec, $lane, $count; [0; $count], u64::MAX; [$($arg),+], $op)
        }
    };

    (@masked $vec:ident, $lane:ty, $count:literal, $mask:ty; []; $inputs:tt $op:path) => {};
    (
        @masked $vec:ident, $lane:ty, $count:literal, $mask:ty;
        [$merge:ident, $zero:ident, $feature:literal]; [$($arg:ident),+] $op:path
    ) => {
        #[target_feature(enable = $feature)]
        pub fn $merge(source: $vec, mask: $mask, $($arg: $vec),+) -> $vec {
            // SAFETY: the lane array covers the entire vector without padding.
            let lanes = unsafe { transmute(source) };
            apply_lanes!($vec, $lane, $count; lanes, mask as u64; [$($arg),+], $op)
        }

        #[target_feature(enable = $feature)]
        pub fn $zero(mask: $mask, $($arg: $vec),+) -> $vec {
            apply_lanes!($vec, $lane, $count; [0; $count], mask as u64; [$($arg),+], $op)
        }
    };
}

fn signed_high(a: i16, b: i16) -> i16 {
    ((i32::from(a) * i32::from(b)) >> 16) as i16
}

fn unsigned_high(a: u16, b: u16) -> u16 {
    ((u32::from(a) * u32::from(b)) >> 16) as u16
}

fn and_not_u32(a: u32, b: u32) -> u32 { !a & b }
fn and_not_u64(a: u64, b: u64) -> u64 { !a & b }

fn count_u8(value: u8) -> u8 { value.count_ones() as u8 }
fn count_u16(value: u16) -> u16 { value.count_ones() as u16 }
fn count_u64(value: u64) -> u64 { u64::from(value.count_ones()) }
fn leading_u64(value: u64) -> u64 { u64::from(value.leading_zeros()) }

fn average_u8(a: u8, b: u8) -> u8 { ((u16::from(a) + u16::from(b) + 1) >> 1) as u8 }
fn average_u16(a: u16, b: u16) -> u16 { ((u32::from(a) + u32::from(b) + 1) >> 1) as u16 }

fn multiply_round_high(a: i16, b: i16) -> i16 {
    ((i32::from(a) * i32::from(b) + 0x4000) >> 15) as i16
}

macro_rules! integer_reductions {
    (
        $vec:ty, $lane:ty, $count:literal, $mask:ty, $feature:literal;
        $($name:ident, $masked:ident, $initial:expr, $combine:path;)+
    ) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec) -> $lane {
            $masked(!0, a)
        }

        #[target_feature(enable = $feature)]
        pub fn $masked(mask: $mask, a: $vec) -> $lane {
            // SAFETY: the lane array preserves the complete integer vector.
            let lanes: [$lane; $count] = unsafe { transmute(a) };
            let mut accumulation = $initial;
            for i in 0..$count {
                if (mask >> i) & 1 != 0 {
                    accumulation = $combine(accumulation, lanes[i]);
                }
            }
            accumulation
        }
    )+};
}

integer_ops! {
    __m128i, i8, 16, __mmask16;
    [a, b] i8::wrapping_add;
        [] [_mm_mask_add_epi8, _mm_maskz_add_epi8, "avx512bw,avx512vl"];
    [a, b] i8::wrapping_sub;
        [_mm_sub_epi8, "sse2"] [_mm_mask_sub_epi8, _mm_maskz_sub_epi8, "avx512bw,avx512vl"];
    [a, b] i8::saturating_add;
        [_mm_adds_epi8, "sse2"] [_mm_mask_adds_epi8, _mm_maskz_adds_epi8, "avx512bw,avx512vl"];
    [a, b] i8::saturating_sub;
        [_mm_subs_epi8, "sse2"] [_mm_mask_subs_epi8, _mm_maskz_subs_epi8, "avx512bw,avx512vl"];
    [a] i8::wrapping_abs;
        [_mm_abs_epi8, "ssse3"] [_mm_mask_abs_epi8, _mm_maskz_abs_epi8, "avx512bw,avx512vl"];
    [a, b] i8::min;
        [_mm_min_epi8, "sse4.1"] [_mm_mask_min_epi8, _mm_maskz_min_epi8, "avx512bw,avx512vl"];
    [a, b] i8::max;
        [_mm_max_epi8, "sse4.1"] [_mm_mask_max_epi8, _mm_maskz_max_epi8, "avx512bw,avx512vl"];
}

integer_ops! {
    __m128i, u8, 16, __mmask16;
    [a, b] u8::saturating_add;
        [_mm_adds_epu8, "sse2"] [_mm_mask_adds_epu8, _mm_maskz_adds_epu8, "avx512bw,avx512vl"];
    [a, b] u8::saturating_sub;
        [_mm_subs_epu8, "sse2"] [_mm_mask_subs_epu8, _mm_maskz_subs_epu8, "avx512bw,avx512vl"];
    [a, b] u8::min;
        [_mm_min_epu8, "sse2"] [_mm_mask_min_epu8, _mm_maskz_min_epu8, "avx512bw,avx512vl"];
    [a, b] u8::max;
        [_mm_max_epu8, "sse2"] [_mm_mask_max_epu8, _mm_maskz_max_epu8, "avx512bw,avx512vl"];
}

integer_ops! {
    __m128i, i16, 8, __mmask8;
    [a, b] i16::wrapping_add;
        [_mm_add_epi16, "sse2"] [_mm_mask_add_epi16, _mm_maskz_add_epi16, "avx512bw,avx512vl"];
    [a, b] i16::wrapping_sub;
        [] [_mm_mask_sub_epi16, _mm_maskz_sub_epi16, "avx512bw,avx512vl"];
    [a, b] i16::saturating_add;
        [_mm_adds_epi16, "sse2"] [_mm_mask_adds_epi16, _mm_maskz_adds_epi16, "avx512bw,avx512vl"];
    [a, b] i16::saturating_sub;
        [_mm_subs_epi16, "sse2"] [_mm_mask_subs_epi16, _mm_maskz_subs_epi16, "avx512bw,avx512vl"];
    [a, b] i16::wrapping_mul;
        [] [_mm_mask_mullo_epi16, _mm_maskz_mullo_epi16, "avx512bw,avx512vl"];
    [a, b] signed_high;
        [_mm_mulhi_epi16, "sse2"] [_mm_mask_mulhi_epi16, _mm_maskz_mulhi_epi16, "avx512bw,avx512vl"];
    [a] i16::wrapping_abs;
        [_mm_abs_epi16, "ssse3"] [_mm_mask_abs_epi16, _mm_maskz_abs_epi16, "avx512bw,avx512vl"];
    [a, b] i16::min;
        [_mm_min_epi16, "sse2"] [_mm_mask_min_epi16, _mm_maskz_min_epi16, "avx512bw,avx512vl"];
    [a, b] i16::max;
        [_mm_max_epi16, "sse2"] [_mm_mask_max_epi16, _mm_maskz_max_epi16, "avx512bw,avx512vl"];
}

integer_ops! {
    __m128i, u16, 8, __mmask8;
    [a, b] u16::saturating_add;
        [_mm_adds_epu16, "sse2"] [_mm_mask_adds_epu16, _mm_maskz_adds_epu16, "avx512bw,avx512vl"];
    [a, b] u16::saturating_sub;
        [_mm_subs_epu16, "sse2"] [_mm_mask_subs_epu16, _mm_maskz_subs_epu16, "avx512bw,avx512vl"];
    [a, b] unsigned_high;
        [] [_mm_mask_mulhi_epu16, _mm_maskz_mulhi_epu16, "avx512bw,avx512vl"];
    [a, b] u16::min;
        [_mm_min_epu16, "sse4.1"] [_mm_mask_min_epu16, _mm_maskz_min_epu16, "avx512bw,avx512vl"];
    [a, b] u16::max;
        [_mm_max_epu16, "sse4.1"] [_mm_mask_max_epu16, _mm_maskz_max_epu16, "avx512bw,avx512vl"];
}

integer_ops! {
    __m128i, i32, 4, __mmask8;
    [a, b] i32::wrapping_add;
        [] [_mm_mask_add_epi32, _mm_maskz_add_epi32, "avx512f,avx512vl"];
    [a, b] i32::wrapping_sub;
        [_mm_sub_epi32, "sse2"] [_mm_mask_sub_epi32, _mm_maskz_sub_epi32, "avx512f,avx512vl"];
    [a, b] i32::wrapping_mul;
        [_mm_mullo_epi32, "sse4.1"] [_mm_mask_mullo_epi32, _mm_maskz_mullo_epi32, "avx512f,avx512vl"];
    [a] i32::wrapping_abs;
        [_mm_abs_epi32, "ssse3"] [_mm_mask_abs_epi32, _mm_maskz_abs_epi32, "avx512f,avx512vl"];
    [a, b] i32::min;
        [_mm_min_epi32, "sse4.1"] [_mm_mask_min_epi32, _mm_maskz_min_epi32, "avx512f,avx512vl"];
    [a, b] i32::max;
        [_mm_max_epi32, "sse4.1"] [_mm_mask_max_epi32, _mm_maskz_max_epi32, "avx512f,avx512vl"];
}

integer_ops! {
    __m128i, u32, 4, __mmask8;
    [a, b] u32::min;
        [_mm_min_epu32, "sse4.1"] [_mm_mask_min_epu32, _mm_maskz_min_epu32, "avx512f,avx512vl"];
    [a, b] u32::max;
        [_mm_max_epu32, "sse4.1"] [_mm_mask_max_epu32, _mm_maskz_max_epu32, "avx512f,avx512vl"];
}

integer_ops! {
    __m128i, i64, 2, __mmask8;
    [a, b] i64::wrapping_add;
        [] [_mm_mask_add_epi64, _mm_maskz_add_epi64, "avx512f,avx512vl"];
    [a, b] i64::wrapping_sub;
        [_mm_sub_epi64, "sse2"] [_mm_mask_sub_epi64, _mm_maskz_sub_epi64, "avx512f,avx512vl"];
    [a, b] i64::wrapping_mul;
        [_mm_mullo_epi64, "avx512dq,avx512vl"] [_mm_mask_mullo_epi64, _mm_maskz_mullo_epi64, "avx512dq,avx512vl"];
    [a] i64::wrapping_abs;
        [_mm_abs_epi64, "avx512f,avx512vl"] [_mm_mask_abs_epi64, _mm_maskz_abs_epi64, "avx512f,avx512vl"];
    [a, b] i64::min;
        [_mm_min_epi64, "avx512f,avx512vl"] [_mm_mask_min_epi64, _mm_maskz_min_epi64, "avx512f,avx512vl"];
    [a, b] i64::max;
        [_mm_max_epi64, "avx512f,avx512vl"] [_mm_mask_max_epi64, _mm_maskz_max_epi64, "avx512f,avx512vl"];
}

integer_ops! {
    __m128i, u64, 2, __mmask8;
    [a, b] u64::min;
        [_mm_min_epu64, "avx512f,avx512vl"] [_mm_mask_min_epu64, _mm_maskz_min_epu64, "avx512f,avx512vl"];
    [a, b] u64::max;
        [_mm_max_epu64, "avx512f,avx512vl"] [_mm_mask_max_epu64, _mm_maskz_max_epu64, "avx512f,avx512vl"];
}

integer_ops! {
    __m256i, i8, 32, __mmask32;
    [a, b] i8::wrapping_add;
        [_mm256_add_epi8, "avx2"] [_mm256_mask_add_epi8, _mm256_maskz_add_epi8, "avx512bw,avx512vl"];
    [a, b] i8::wrapping_sub;
        [_mm256_sub_epi8, "avx2"] [_mm256_mask_sub_epi8, _mm256_maskz_sub_epi8, "avx512bw,avx512vl"];
    [a, b] i8::saturating_add;
        [_mm256_adds_epi8, "avx2"] [_mm256_mask_adds_epi8, _mm256_maskz_adds_epi8, "avx512bw,avx512vl"];
    [a, b] i8::saturating_sub;
        [_mm256_subs_epi8, "avx2"] [_mm256_mask_subs_epi8, _mm256_maskz_subs_epi8, "avx512bw,avx512vl"];
    [a] i8::wrapping_abs;
        [_mm256_abs_epi8, "avx2"] [_mm256_mask_abs_epi8, _mm256_maskz_abs_epi8, "avx512bw,avx512vl"];
    [a, b] i8::min;
        [_mm256_min_epi8, "avx2"] [_mm256_mask_min_epi8, _mm256_maskz_min_epi8, "avx512bw,avx512vl"];
    [a, b] i8::max;
        [_mm256_max_epi8, "avx2"] [_mm256_mask_max_epi8, _mm256_maskz_max_epi8, "avx512bw,avx512vl"];
}

integer_ops! {
    __m256i, u8, 32, __mmask32;
    [a, b] u8::saturating_add;
        [_mm256_adds_epu8, "avx2"] [_mm256_mask_adds_epu8, _mm256_maskz_adds_epu8, "avx512bw,avx512vl"];
    [a, b] u8::saturating_sub;
        [_mm256_subs_epu8, "avx2"] [_mm256_mask_subs_epu8, _mm256_maskz_subs_epu8, "avx512bw,avx512vl"];
    [a, b] u8::min;
        [_mm256_min_epu8, "avx2"] [_mm256_mask_min_epu8, _mm256_maskz_min_epu8, "avx512bw,avx512vl"];
    [a, b] u8::max;
        [_mm256_max_epu8, "avx2"] [_mm256_mask_max_epu8, _mm256_maskz_max_epu8, "avx512bw,avx512vl"];
}

integer_ops! {
    __m256i, i16, 16, __mmask16;
    [a, b] i16::wrapping_add;
        [_mm256_add_epi16, "avx2"] [_mm256_mask_add_epi16, _mm256_maskz_add_epi16, "avx512bw,avx512vl"];
    [a, b] i16::wrapping_sub;
        [] [_mm256_mask_sub_epi16, _mm256_maskz_sub_epi16, "avx512bw,avx512vl"];
    [a, b] i16::saturating_add;
        [_mm256_adds_epi16, "avx2"] [_mm256_mask_adds_epi16, _mm256_maskz_adds_epi16, "avx512bw,avx512vl"];
    [a, b] i16::saturating_sub;
        [_mm256_subs_epi16, "avx2"] [_mm256_mask_subs_epi16, _mm256_maskz_subs_epi16, "avx512bw,avx512vl"];
    [a, b] i16::wrapping_mul;
        [] [_mm256_mask_mullo_epi16, _mm256_maskz_mullo_epi16, "avx512bw,avx512vl"];
    [a, b] signed_high;
        [_mm256_mulhi_epi16, "avx2"] [_mm256_mask_mulhi_epi16, _mm256_maskz_mulhi_epi16, "avx512bw,avx512vl"];
    [a] i16::wrapping_abs;
        [_mm256_abs_epi16, "avx2"] [_mm256_mask_abs_epi16, _mm256_maskz_abs_epi16, "avx512bw,avx512vl"];
    [a, b] i16::min;
        [_mm256_min_epi16, "avx2"] [_mm256_mask_min_epi16, _mm256_maskz_min_epi16, "avx512bw,avx512vl"];
    [a, b] i16::max;
        [_mm256_max_epi16, "avx2"] [_mm256_mask_max_epi16, _mm256_maskz_max_epi16, "avx512bw,avx512vl"];
}

integer_ops! {
    __m256i, u16, 16, __mmask16;
    [a, b] u16::saturating_add;
        [_mm256_adds_epu16, "avx2"] [_mm256_mask_adds_epu16, _mm256_maskz_adds_epu16, "avx512bw,avx512vl"];
    [a, b] u16::saturating_sub;
        [_mm256_subs_epu16, "avx2"] [_mm256_mask_subs_epu16, _mm256_maskz_subs_epu16, "avx512bw,avx512vl"];
    [a, b] unsigned_high;
        [_mm256_mulhi_epu16, "avx2"] [_mm256_mask_mulhi_epu16, _mm256_maskz_mulhi_epu16, "avx512bw,avx512vl"];
    [a, b] u16::min;
        [_mm256_min_epu16, "avx2"] [_mm256_mask_min_epu16, _mm256_maskz_min_epu16, "avx512bw,avx512vl"];
    [a, b] u16::max;
        [_mm256_max_epu16, "avx2"] [_mm256_mask_max_epu16, _mm256_maskz_max_epu16, "avx512bw,avx512vl"];
}

integer_ops! {
    __m256i, i32, 8, __mmask8;
    [a, b] i32::wrapping_add;
        [] [_mm256_mask_add_epi32, _mm256_maskz_add_epi32, "avx512f,avx512vl"];
    [a, b] i32::wrapping_sub;
        [_mm256_sub_epi32, "avx2"] [_mm256_mask_sub_epi32, _mm256_maskz_sub_epi32, "avx512f,avx512vl"];
    [a, b] i32::wrapping_mul;
        [_mm256_mullo_epi32, "avx2"] [_mm256_mask_mullo_epi32, _mm256_maskz_mullo_epi32, "avx512f,avx512vl"];
    [a] i32::wrapping_abs;
        [_mm256_abs_epi32, "avx2"] [_mm256_mask_abs_epi32, _mm256_maskz_abs_epi32, "avx512f,avx512vl"];
    [a, b] i32::min;
        [_mm256_min_epi32, "avx2"] [_mm256_mask_min_epi32, _mm256_maskz_min_epi32, "avx512f,avx512vl"];
    [a, b] i32::max;
        [_mm256_max_epi32, "avx2"] [_mm256_mask_max_epi32, _mm256_maskz_max_epi32, "avx512f,avx512vl"];
}

integer_ops! {
    __m256i, u32, 8, __mmask8;
    [a, b] u32::min;
        [_mm256_min_epu32, "avx2"] [_mm256_mask_min_epu32, _mm256_maskz_min_epu32, "avx512f,avx512vl"];
    [a, b] u32::max;
        [_mm256_max_epu32, "avx2"] [_mm256_mask_max_epu32, _mm256_maskz_max_epu32, "avx512f,avx512vl"];
}

integer_ops! {
    __m256i, i64, 4, __mmask8;
    [a, b] i64::wrapping_add;
        [] [_mm256_mask_add_epi64, _mm256_maskz_add_epi64, "avx512f,avx512vl"];
    [a, b] i64::wrapping_sub;
        [_mm256_sub_epi64, "avx2"] [_mm256_mask_sub_epi64, _mm256_maskz_sub_epi64, "avx512f,avx512vl"];
    [a, b] i64::wrapping_mul;
        [_mm256_mullo_epi64, "avx512dq,avx512vl"] [_mm256_mask_mullo_epi64, _mm256_maskz_mullo_epi64, "avx512dq,avx512vl"];
    [a] i64::wrapping_abs;
        [_mm256_abs_epi64, "avx512f,avx512vl"] [_mm256_mask_abs_epi64, _mm256_maskz_abs_epi64, "avx512f,avx512vl"];
    [a, b] i64::min;
        [_mm256_min_epi64, "avx512f,avx512vl"] [_mm256_mask_min_epi64, _mm256_maskz_min_epi64, "avx512f,avx512vl"];
    [a, b] i64::max;
        [_mm256_max_epi64, "avx512f,avx512vl"] [_mm256_mask_max_epi64, _mm256_maskz_max_epi64, "avx512f,avx512vl"];
}

integer_ops! {
    __m256i, u64, 4, __mmask8;
    [a, b] u64::min;
        [_mm256_min_epu64, "avx512f,avx512vl"] [_mm256_mask_min_epu64, _mm256_maskz_min_epu64, "avx512f,avx512vl"];
    [a, b] u64::max;
        [_mm256_max_epu64, "avx512f,avx512vl"] [_mm256_mask_max_epu64, _mm256_maskz_max_epu64, "avx512f,avx512vl"];
}

integer_ops! {
    __m512i, i8, 64, __mmask64;
    [a, b] i8::wrapping_add;
        [_mm512_add_epi8, "avx512bw"] [_mm512_mask_add_epi8, _mm512_maskz_add_epi8, "avx512bw"];
    [a, b] i8::wrapping_sub;
        [_mm512_sub_epi8, "avx512bw"] [_mm512_mask_sub_epi8, _mm512_maskz_sub_epi8, "avx512bw"];
    [a, b] i8::saturating_add;
        [_mm512_adds_epi8, "avx512bw"] [_mm512_mask_adds_epi8, _mm512_maskz_adds_epi8, "avx512bw"];
    [a, b] i8::saturating_sub;
        [_mm512_subs_epi8, "avx512bw"] [_mm512_mask_subs_epi8, _mm512_maskz_subs_epi8, "avx512bw"];
    [a] i8::wrapping_abs;
        [_mm512_abs_epi8, "avx512bw"] [_mm512_mask_abs_epi8, _mm512_maskz_abs_epi8, "avx512bw"];
    [a, b] i8::min;
        [_mm512_min_epi8, "avx512bw"] [_mm512_mask_min_epi8, _mm512_maskz_min_epi8, "avx512bw"];
    [a, b] i8::max;
        [_mm512_max_epi8, "avx512bw"] [_mm512_mask_max_epi8, _mm512_maskz_max_epi8, "avx512bw"];
}

integer_ops! {
    __m512i, u8, 64, __mmask64;
    [a, b] u8::saturating_add;
        [_mm512_adds_epu8, "avx512bw"] [_mm512_mask_adds_epu8, _mm512_maskz_adds_epu8, "avx512bw"];
    [a, b] u8::saturating_sub;
        [_mm512_subs_epu8, "avx512bw"] [_mm512_mask_subs_epu8, _mm512_maskz_subs_epu8, "avx512bw"];
    [a, b] u8::min;
        [_mm512_min_epu8, "avx512bw"] [_mm512_mask_min_epu8, _mm512_maskz_min_epu8, "avx512bw"];
    [a, b] u8::max;
        [_mm512_max_epu8, "avx512bw"] [_mm512_mask_max_epu8, _mm512_maskz_max_epu8, "avx512bw"];
}

integer_ops! {
    __m512i, i16, 32, __mmask32;
    [a, b] i16::wrapping_add;
        [_mm512_add_epi16, "avx512bw"] [_mm512_mask_add_epi16, _mm512_maskz_add_epi16, "avx512bw"];
    [a, b] i16::wrapping_sub;
        [_mm512_sub_epi16, "avx512bw"] [_mm512_mask_sub_epi16, _mm512_maskz_sub_epi16, "avx512bw"];
    [a, b] i16::saturating_add;
        [_mm512_adds_epi16, "avx512bw"] [_mm512_mask_adds_epi16, _mm512_maskz_adds_epi16, "avx512bw"];
    [a, b] i16::saturating_sub;
        [_mm512_subs_epi16, "avx512bw"] [_mm512_mask_subs_epi16, _mm512_maskz_subs_epi16, "avx512bw"];
    [a, b] i16::wrapping_mul;
        [_mm512_mullo_epi16, "avx512bw"] [_mm512_mask_mullo_epi16, _mm512_maskz_mullo_epi16, "avx512bw"];
    [a, b] signed_high;
        [_mm512_mulhi_epi16, "avx512bw"] [_mm512_mask_mulhi_epi16, _mm512_maskz_mulhi_epi16, "avx512bw"];
    [a] i16::wrapping_abs;
        [_mm512_abs_epi16, "avx512bw"] [_mm512_mask_abs_epi16, _mm512_maskz_abs_epi16, "avx512bw"];
    [a, b] i16::min;
        [_mm512_min_epi16, "avx512bw"] [_mm512_mask_min_epi16, _mm512_maskz_min_epi16, "avx512bw"];
    [a, b] i16::max;
        [_mm512_max_epi16, "avx512bw"] [_mm512_mask_max_epi16, _mm512_maskz_max_epi16, "avx512bw"];
}

integer_ops! {
    __m512i, u16, 32, __mmask32;
    [a, b] u16::saturating_add;
        [_mm512_adds_epu16, "avx512bw"] [_mm512_mask_adds_epu16, _mm512_maskz_adds_epu16, "avx512bw"];
    [a, b] u16::saturating_sub;
        [_mm512_subs_epu16, "avx512bw"] [_mm512_mask_subs_epu16, _mm512_maskz_subs_epu16, "avx512bw"];
    [a, b] unsigned_high;
        [_mm512_mulhi_epu16, "avx512bw"] [_mm512_mask_mulhi_epu16, _mm512_maskz_mulhi_epu16, "avx512bw"];
    [a, b] u16::min;
        [_mm512_min_epu16, "avx512bw"] [_mm512_mask_min_epu16, _mm512_maskz_min_epu16, "avx512bw"];
    [a, b] u16::max;
        [_mm512_max_epu16, "avx512bw"] [_mm512_mask_max_epu16, _mm512_maskz_max_epu16, "avx512bw"];
}

integer_ops! {
    __m512i, i32, 16, __mmask16;
    [a, b] i32::wrapping_add;
        [_mm512_add_epi32, "avx512f"] [_mm512_mask_add_epi32, _mm512_maskz_add_epi32, "avx512f"];
    [a, b] i32::wrapping_sub;
        [_mm512_sub_epi32, "avx512f"] [_mm512_mask_sub_epi32, _mm512_maskz_sub_epi32, "avx512f"];
    [a, b] i32::wrapping_mul;
        [_mm512_mullo_epi32, "avx512f"] [_mm512_mask_mullo_epi32, _mm512_maskz_mullo_epi32, "avx512f"];
    [a] i32::wrapping_abs;
        [_mm512_abs_epi32, "avx512f"] [_mm512_mask_abs_epi32, _mm512_maskz_abs_epi32, "avx512f"];
    [a, b] i32::min;
        [_mm512_min_epi32, "avx512f"] [_mm512_mask_min_epi32, _mm512_maskz_min_epi32, "avx512f"];
    [a, b] i32::max;
        [_mm512_max_epi32, "avx512f"] [_mm512_mask_max_epi32, _mm512_maskz_max_epi32, "avx512f"];
}

integer_ops! {
    __m512i, u32, 16, __mmask16;
    [a, b] u32::min;
        [_mm512_min_epu32, "avx512f"] [_mm512_mask_min_epu32, _mm512_maskz_min_epu32, "avx512f"];
    [a, b] u32::max;
        [_mm512_max_epu32, "avx512f"] [_mm512_mask_max_epu32, _mm512_maskz_max_epu32, "avx512f"];
}

integer_ops! {
    __m512i, i64, 8, __mmask8;
    [a, b] i64::wrapping_add;
        [_mm512_add_epi64, "avx512f"] [_mm512_mask_add_epi64, _mm512_maskz_add_epi64, "avx512f"];
    [a, b] i64::wrapping_sub;
        [_mm512_sub_epi64, "avx512f"] [_mm512_mask_sub_epi64, _mm512_maskz_sub_epi64, "avx512f"];
    [a, b] i64::wrapping_mul;
        [_mm512_mullo_epi64, "avx512dq"] [_mm512_mask_mullo_epi64, _mm512_maskz_mullo_epi64, "avx512dq"];
    [a] i64::wrapping_abs;
        [_mm512_abs_epi64, "avx512f"] [_mm512_mask_abs_epi64, _mm512_maskz_abs_epi64, "avx512f"];
    [a, b] i64::min;
        [_mm512_min_epi64, "avx512f"] [_mm512_mask_min_epi64, _mm512_maskz_min_epi64, "avx512f"];
    [a, b] i64::max;
        [_mm512_max_epi64, "avx512f"] [_mm512_mask_max_epi64, _mm512_maskz_max_epi64, "avx512f"];
}

integer_ops! {
    __m512i, u64, 8, __mmask8;
    [a, b] u64::min;
        [_mm512_min_epu64, "avx512f"] [_mm512_mask_min_epu64, _mm512_maskz_min_epu64, "avx512f"];
    [a, b] u64::max;
        [_mm512_max_epu64, "avx512f"] [_mm512_mask_max_epu64, _mm512_maskz_max_epu64, "avx512f"];
}

integer_ops! {
    __m128, u32, 4, __mmask8;
    [a, b] u32::bitand;
        [_mm_and_ps, "sse"] [_mm_mask_and_ps, _mm_maskz_and_ps, "avx512dq,avx512vl"];
    [a, b] and_not_u32;
        [_mm_andnot_ps, "sse"] [_mm_mask_andnot_ps, _mm_maskz_andnot_ps, "avx512dq,avx512vl"];
    [a, b] u32::bitor;
        [_mm_or_ps, "sse"] [_mm_mask_or_ps, _mm_maskz_or_ps, "avx512dq,avx512vl"];
    [a, b] u32::bitxor;
        [_mm_xor_ps, "sse"] [_mm_mask_xor_ps, _mm_maskz_xor_ps, "avx512dq,avx512vl"];
}

integer_ops! {
    __m128d, u64, 2, __mmask8;
    [a, b] u64::bitand;
        [_mm_and_pd, "sse2"] [_mm_mask_and_pd, _mm_maskz_and_pd, "avx512dq,avx512vl"];
    [a, b] and_not_u64;
        [_mm_andnot_pd, "sse2"] [_mm_mask_andnot_pd, _mm_maskz_andnot_pd, "avx512dq,avx512vl"];
    [a, b] u64::bitor;
        [_mm_or_pd, "sse2"] [_mm_mask_or_pd, _mm_maskz_or_pd, "avx512dq,avx512vl"];
    [a, b] u64::bitxor;
        [_mm_xor_pd, "sse2"] [_mm_mask_xor_pd, _mm_maskz_xor_pd, "avx512dq,avx512vl"];
}

integer_ops! {
    __m128i, u8, 16, __mmask16;
    [a, b] average_u8;
        [_mm_avg_epu8, "sse2"] [_mm_mask_avg_epu8, _mm_maskz_avg_epu8, "avx512bw,avx512vl"];
    [a] count_u8;
        [_mm_popcnt_epi8, "avx512bitalg,avx512vl"] [_mm_mask_popcnt_epi8, _mm_maskz_popcnt_epi8, "avx512bitalg,avx512vl"];
}

integer_ops! {
    __m128i, i16, 8, __mmask8;
    [a, b] multiply_round_high;
        [_mm_mulhrs_epi16, "ssse3"] [_mm_mask_mulhrs_epi16, _mm_maskz_mulhrs_epi16, "avx512bw,avx512vl"];
}

integer_ops! {
    __m128i, u16, 8, __mmask8;
    [a, b] average_u16;
        [_mm_avg_epu16, "sse2"] [_mm_mask_avg_epu16, _mm_maskz_avg_epu16, "avx512bw,avx512vl"];
    [a] count_u16;
        [_mm_popcnt_epi16, "avx512bitalg,avx512vl"] [_mm_mask_popcnt_epi16, _mm_maskz_popcnt_epi16, "avx512bitalg,avx512vl"];
}

integer_ops! {
    __m128i, u32, 4, __mmask8;
    [a, b] u32::bitand;
        [] [_mm_mask_and_epi32, _mm_maskz_and_epi32, "avx512f,avx512vl"];
    [a, b] and_not_u32;
        [] [_mm_mask_andnot_epi32, _mm_maskz_andnot_epi32, "avx512f,avx512vl"];
    [a, b] and_not_u32;
        [_mm_andnot_si128, "sse2"] [];
    [a] u32::leading_zeros;
        [_mm_lzcnt_epi32, "avx512cd,avx512vl"] [_mm_mask_lzcnt_epi32, _mm_maskz_lzcnt_epi32, "avx512cd,avx512vl"];
    [a, b] u32::bitor;
        [_mm_or_epi32, "avx512f,avx512vl"] [_mm_mask_or_epi32, _mm_maskz_or_epi32, "avx512f,avx512vl"];
    [a] u32::count_ones;
        [_mm_popcnt_epi32, "avx512vpopcntdq,avx512vl"] [_mm_mask_popcnt_epi32, _mm_maskz_popcnt_epi32, "avx512vpopcntdq,avx512vl"];
    [a, b] u32::bitxor;
        [_mm_xor_epi32, "avx512f,avx512vl"] [_mm_mask_xor_epi32, _mm_maskz_xor_epi32, "avx512f,avx512vl"];
}

integer_ops! {
    __m128i, u64, 2, __mmask8;
    [a, b] u64::bitand;
        [] [_mm_mask_and_epi64, _mm_maskz_and_epi64, "avx512f,avx512vl"];
    [a, b] and_not_u64;
        [] [_mm_mask_andnot_epi64, _mm_maskz_andnot_epi64, "avx512f,avx512vl"];
    [a] leading_u64;
        [_mm_lzcnt_epi64, "avx512cd,avx512vl"] [_mm_mask_lzcnt_epi64, _mm_maskz_lzcnt_epi64, "avx512cd,avx512vl"];
    [a, b] u64::bitor;
        [_mm_or_epi64, "avx512f,avx512vl"] [_mm_mask_or_epi64, _mm_maskz_or_epi64, "avx512f,avx512vl"];
    [a] count_u64;
        [_mm_popcnt_epi64, "avx512vpopcntdq,avx512vl"] [_mm_mask_popcnt_epi64, _mm_maskz_popcnt_epi64, "avx512vpopcntdq,avx512vl"];
    [a, b] u64::bitxor;
        [_mm_xor_epi64, "avx512f,avx512vl"] [_mm_mask_xor_epi64, _mm_maskz_xor_epi64, "avx512f,avx512vl"];
}

integer_ops! {
    __m256, u32, 8, __mmask8;
    [a, b] u32::bitand;
        [_mm256_and_ps, "avx"] [_mm256_mask_and_ps, _mm256_maskz_and_ps, "avx512dq,avx512vl"];
    [a, b] and_not_u32;
        [_mm256_andnot_ps, "avx"] [_mm256_mask_andnot_ps, _mm256_maskz_andnot_ps, "avx512dq,avx512vl"];
    [a, b] u32::bitor;
        [_mm256_or_ps, "avx"] [_mm256_mask_or_ps, _mm256_maskz_or_ps, "avx512dq,avx512vl"];
    [a, b] u32::bitxor;
        [_mm256_xor_ps, "avx"] [_mm256_mask_xor_ps, _mm256_maskz_xor_ps, "avx512dq,avx512vl"];
}

integer_ops! {
    __m256d, u64, 4, __mmask8;
    [a, b] u64::bitand;
        [_mm256_and_pd, "avx"] [_mm256_mask_and_pd, _mm256_maskz_and_pd, "avx512dq,avx512vl"];
    [a, b] and_not_u64;
        [_mm256_andnot_pd, "avx"] [_mm256_mask_andnot_pd, _mm256_maskz_andnot_pd, "avx512dq,avx512vl"];
    [a, b] u64::bitor;
        [_mm256_or_pd, "avx"] [_mm256_mask_or_pd, _mm256_maskz_or_pd, "avx512dq,avx512vl"];
    [a, b] u64::bitxor;
        [_mm256_xor_pd, "avx"] [_mm256_mask_xor_pd, _mm256_maskz_xor_pd, "avx512dq,avx512vl"];
}

integer_ops! {
    __m256i, u8, 32, __mmask32;
    [a, b] average_u8;
        [_mm256_avg_epu8, "avx2"] [_mm256_mask_avg_epu8, _mm256_maskz_avg_epu8, "avx512bw,avx512vl"];
    [a] count_u8;
        [_mm256_popcnt_epi8, "avx512bitalg,avx512vl"] [_mm256_mask_popcnt_epi8, _mm256_maskz_popcnt_epi8, "avx512bitalg,avx512vl"];
}

integer_ops! {
    __m256i, i16, 16, __mmask16;
    [a, b] multiply_round_high;
        [_mm256_mulhrs_epi16, "avx2"] [_mm256_mask_mulhrs_epi16, _mm256_maskz_mulhrs_epi16, "avx512bw,avx512vl"];
}

integer_ops! {
    __m256i, u16, 16, __mmask16;
    [a, b] average_u16;
        [_mm256_avg_epu16, "avx2"] [_mm256_mask_avg_epu16, _mm256_maskz_avg_epu16, "avx512bw,avx512vl"];
    [a] count_u16;
        [_mm256_popcnt_epi16, "avx512bitalg,avx512vl"] [_mm256_mask_popcnt_epi16, _mm256_maskz_popcnt_epi16, "avx512bitalg,avx512vl"];
}

integer_ops! {
    __m256i, u32, 8, __mmask8;
    [a, b] u32::bitand;
        [] [_mm256_mask_and_epi32, _mm256_maskz_and_epi32, "avx512f,avx512vl"];
    [a, b] and_not_u32;
        [] [_mm256_mask_andnot_epi32, _mm256_maskz_andnot_epi32, "avx512f,avx512vl"];
    [a, b] and_not_u32;
        [_mm256_andnot_si256, "avx2"] [];
    [a] u32::leading_zeros;
        [_mm256_lzcnt_epi32, "avx512cd,avx512vl"] [_mm256_mask_lzcnt_epi32, _mm256_maskz_lzcnt_epi32, "avx512cd,avx512vl"];
    [a, b] u32::bitor;
        [_mm256_or_epi32, "avx512f,avx512vl"] [_mm256_mask_or_epi32, _mm256_maskz_or_epi32, "avx512f,avx512vl"];
    [a] u32::count_ones;
        [_mm256_popcnt_epi32, "avx512vpopcntdq,avx512vl"] [_mm256_mask_popcnt_epi32, _mm256_maskz_popcnt_epi32, "avx512vpopcntdq,avx512vl"];
    [a, b] u32::bitxor;
        [_mm256_xor_epi32, "avx512f,avx512vl"] [_mm256_mask_xor_epi32, _mm256_maskz_xor_epi32, "avx512f,avx512vl"];
}

integer_ops! {
    __m256i, u64, 4, __mmask8;
    [a, b] u64::bitand;
        [] [_mm256_mask_and_epi64, _mm256_maskz_and_epi64, "avx512f,avx512vl"];
    [a, b] and_not_u64;
        [] [_mm256_mask_andnot_epi64, _mm256_maskz_andnot_epi64, "avx512f,avx512vl"];
    [a] leading_u64;
        [_mm256_lzcnt_epi64, "avx512cd,avx512vl"] [_mm256_mask_lzcnt_epi64, _mm256_maskz_lzcnt_epi64, "avx512cd,avx512vl"];
    [a, b] u64::bitor;
        [_mm256_or_epi64, "avx512f,avx512vl"] [_mm256_mask_or_epi64, _mm256_maskz_or_epi64, "avx512f,avx512vl"];
    [a] count_u64;
        [_mm256_popcnt_epi64, "avx512vpopcntdq,avx512vl"] [_mm256_mask_popcnt_epi64, _mm256_maskz_popcnt_epi64, "avx512vpopcntdq,avx512vl"];
    [a, b] u64::bitxor;
        [_mm256_xor_epi64, "avx512f,avx512vl"] [_mm256_mask_xor_epi64, _mm256_maskz_xor_epi64, "avx512f,avx512vl"];
}

integer_ops! {
    __m512, u32, 16, __mmask16;
    [a, b] u32::bitand;
        [_mm512_and_ps, "avx512dq"] [_mm512_mask_and_ps, _mm512_maskz_and_ps, "avx512dq"];
    [a, b] and_not_u32;
        [_mm512_andnot_ps, "avx512dq"] [_mm512_mask_andnot_ps, _mm512_maskz_andnot_ps, "avx512dq"];
    [a, b] u32::bitor;
        [_mm512_or_ps, "avx512dq"] [_mm512_mask_or_ps, _mm512_maskz_or_ps, "avx512dq"];
    [a, b] u32::bitxor;
        [_mm512_xor_ps, "avx512dq"] [_mm512_mask_xor_ps, _mm512_maskz_xor_ps, "avx512dq"];
}

integer_ops! {
    __m512d, u64, 8, __mmask8;
    [a, b] u64::bitand;
        [_mm512_and_pd, "avx512dq"] [_mm512_mask_and_pd, _mm512_maskz_and_pd, "avx512dq"];
    [a, b] and_not_u64;
        [_mm512_andnot_pd, "avx512dq"] [_mm512_mask_andnot_pd, _mm512_maskz_andnot_pd, "avx512dq"];
    [a, b] u64::bitor;
        [_mm512_or_pd, "avx512dq"] [_mm512_mask_or_pd, _mm512_maskz_or_pd, "avx512dq"];
    [a, b] u64::bitxor;
        [_mm512_xor_pd, "avx512dq"] [_mm512_mask_xor_pd, _mm512_maskz_xor_pd, "avx512dq"];
}

integer_ops! {
    __m512i, u8, 64, __mmask64;
    [a, b] average_u8;
        [_mm512_avg_epu8, "avx512bw"] [_mm512_mask_avg_epu8, _mm512_maskz_avg_epu8, "avx512bw"];
    [a] count_u8;
        [_mm512_popcnt_epi8, "avx512bitalg"] [_mm512_mask_popcnt_epi8, _mm512_maskz_popcnt_epi8, "avx512bitalg"];
}

integer_ops! {
    __m512i, i16, 32, __mmask32;
    [a, b] multiply_round_high;
        [_mm512_mulhrs_epi16, "avx512bw"] [_mm512_mask_mulhrs_epi16, _mm512_maskz_mulhrs_epi16, "avx512bw"];
}

integer_ops! {
    __m512i, u16, 32, __mmask32;
    [a, b] average_u16;
        [_mm512_avg_epu16, "avx512bw"] [_mm512_mask_avg_epu16, _mm512_maskz_avg_epu16, "avx512bw"];
    [a] count_u16;
        [_mm512_popcnt_epi16, "avx512bitalg"] [_mm512_mask_popcnt_epi16, _mm512_maskz_popcnt_epi16, "avx512bitalg"];
}

integer_ops! {
    __m512i, u32, 16, __mmask16;
    [a, b] u32::bitand;
        [_mm512_and_epi32, "avx512f"] [_mm512_mask_and_epi32, _mm512_maskz_and_epi32, "avx512f"];
    [a, b] u32::bitand;
        [_mm512_and_si512, "avx512f"] [];
    [a, b] and_not_u32;
        [_mm512_andnot_epi32, "avx512f"] [_mm512_mask_andnot_epi32, _mm512_maskz_andnot_epi32, "avx512f"];
    [a, b] and_not_u32;
        [_mm512_andnot_si512, "avx512f"] [];
    [a] u32::leading_zeros;
        [_mm512_lzcnt_epi32, "avx512cd"] [_mm512_mask_lzcnt_epi32, _mm512_maskz_lzcnt_epi32, "avx512cd"];
    [a, b] u32::bitor;
        [_mm512_or_epi32, "avx512f"] [_mm512_mask_or_epi32, _mm512_maskz_or_epi32, "avx512f"];
    [a, b] u32::bitor;
        [_mm512_or_si512, "avx512f"] [];
    [a] u32::count_ones;
        [_mm512_popcnt_epi32, "avx512vpopcntdq"] [_mm512_mask_popcnt_epi32, _mm512_maskz_popcnt_epi32, "avx512vpopcntdq"];
    [a, b] u32::bitxor;
        [_mm512_xor_epi32, "avx512f"] [_mm512_mask_xor_epi32, _mm512_maskz_xor_epi32, "avx512f"];
}

integer_ops! {
    __m512i, u64, 8, __mmask8;
    [a, b] u64::bitand;
        [_mm512_and_epi64, "avx512f"] [_mm512_mask_and_epi64, _mm512_maskz_and_epi64, "avx512f"];
    [a, b] and_not_u64;
        [_mm512_andnot_epi64, "avx512f"] [_mm512_mask_andnot_epi64, _mm512_maskz_andnot_epi64, "avx512f"];
    [a] leading_u64;
        [_mm512_lzcnt_epi64, "avx512cd"] [_mm512_mask_lzcnt_epi64, _mm512_maskz_lzcnt_epi64, "avx512cd"];
    [a, b] u64::bitor;
        [_mm512_or_epi64, "avx512f"] [_mm512_mask_or_epi64, _mm512_maskz_or_epi64, "avx512f"];
    [a] count_u64;
        [_mm512_popcnt_epi64, "avx512vpopcntdq"] [_mm512_mask_popcnt_epi64, _mm512_maskz_popcnt_epi64, "avx512vpopcntdq"];
    [a, b] u64::bitxor;
        [_mm512_xor_epi64, "avx512f"] [_mm512_mask_xor_epi64, _mm512_maskz_xor_epi64, "avx512f"];
}

integer_reductions! {
    __m128i, i8, 16, __mmask16, "avx512bw,avx512vl";
    _mm_reduce_add_epi8, _mm_mask_reduce_add_epi8, 0, i8::wrapping_add;
    _mm_reduce_mul_epi8, _mm_mask_reduce_mul_epi8, 1, i8::wrapping_mul;
    _mm_reduce_and_epi8, _mm_mask_reduce_and_epi8, !0, i8::bitand;
    _mm_reduce_or_epi8, _mm_mask_reduce_or_epi8, 0, i8::bitor;
    _mm_reduce_min_epi8, _mm_mask_reduce_min_epi8, i8::MAX, i8::min;
    _mm_reduce_max_epi8, _mm_mask_reduce_max_epi8, i8::MIN, i8::max;
}

integer_reductions! {
    __m128i, u8, 16, __mmask16, "avx512bw,avx512vl";
    _mm_reduce_min_epu8, _mm_mask_reduce_min_epu8, u8::MAX, u8::min;
    _mm_reduce_max_epu8, _mm_mask_reduce_max_epu8, u8::MIN, u8::max;
}

integer_reductions! {
    __m128i, i16, 8, __mmask8, "avx512bw,avx512vl";
    _mm_reduce_add_epi16, _mm_mask_reduce_add_epi16, 0, i16::wrapping_add;
    _mm_reduce_mul_epi16, _mm_mask_reduce_mul_epi16, 1, i16::wrapping_mul;
    _mm_reduce_and_epi16, _mm_mask_reduce_and_epi16, !0, i16::bitand;
    _mm_reduce_or_epi16, _mm_mask_reduce_or_epi16, 0, i16::bitor;
    _mm_reduce_min_epi16, _mm_mask_reduce_min_epi16, i16::MAX, i16::min;
    _mm_reduce_max_epi16, _mm_mask_reduce_max_epi16, i16::MIN, i16::max;
}

integer_reductions! {
    __m128i, u16, 8, __mmask8, "avx512bw,avx512vl";
    _mm_reduce_min_epu16, _mm_mask_reduce_min_epu16, u16::MAX, u16::min;
    _mm_reduce_max_epu16, _mm_mask_reduce_max_epu16, u16::MIN, u16::max;
}

integer_reductions! {
    __m256i, i8, 32, __mmask32, "avx512bw,avx512vl";
    _mm256_reduce_add_epi8, _mm256_mask_reduce_add_epi8, 0, i8::wrapping_add;
    _mm256_reduce_mul_epi8, _mm256_mask_reduce_mul_epi8, 1, i8::wrapping_mul;
    _mm256_reduce_and_epi8, _mm256_mask_reduce_and_epi8, !0, i8::bitand;
    _mm256_reduce_or_epi8, _mm256_mask_reduce_or_epi8, 0, i8::bitor;
    _mm256_reduce_min_epi8, _mm256_mask_reduce_min_epi8, i8::MAX, i8::min;
    _mm256_reduce_max_epi8, _mm256_mask_reduce_max_epi8, i8::MIN, i8::max;
}

integer_reductions! {
    __m256i, u8, 32, __mmask32, "avx512bw,avx512vl";
    _mm256_reduce_min_epu8, _mm256_mask_reduce_min_epu8, u8::MAX, u8::min;
    _mm256_reduce_max_epu8, _mm256_mask_reduce_max_epu8, u8::MIN, u8::max;
}

integer_reductions! {
    __m256i, i16, 16, __mmask16, "avx512bw,avx512vl";
    _mm256_reduce_add_epi16, _mm256_mask_reduce_add_epi16, 0, i16::wrapping_add;
    _mm256_reduce_mul_epi16, _mm256_mask_reduce_mul_epi16, 1, i16::wrapping_mul;
    _mm256_reduce_and_epi16, _mm256_mask_reduce_and_epi16, !0, i16::bitand;
    _mm256_reduce_or_epi16, _mm256_mask_reduce_or_epi16, 0, i16::bitor;
    _mm256_reduce_min_epi16, _mm256_mask_reduce_min_epi16, i16::MAX, i16::min;
    _mm256_reduce_max_epi16, _mm256_mask_reduce_max_epi16, i16::MIN, i16::max;
}

integer_reductions! {
    __m256i, u16, 16, __mmask16, "avx512bw,avx512vl";
    _mm256_reduce_min_epu16, _mm256_mask_reduce_min_epu16, u16::MAX, u16::min;
    _mm256_reduce_max_epu16, _mm256_mask_reduce_max_epu16, u16::MIN, u16::max;
}

integer_reductions! {
    __m512i, i32, 16, __mmask16, "avx512f";
    _mm512_reduce_add_epi32, _mm512_mask_reduce_add_epi32, 0, i32::wrapping_add;
    _mm512_reduce_mul_epi32, _mm512_mask_reduce_mul_epi32, 1, i32::wrapping_mul;
    _mm512_reduce_and_epi32, _mm512_mask_reduce_and_epi32, !0, i32::bitand;
    _mm512_reduce_or_epi32, _mm512_mask_reduce_or_epi32, 0, i32::bitor;
    _mm512_reduce_min_epi32, _mm512_mask_reduce_min_epi32, i32::MAX, i32::min;
    _mm512_reduce_max_epi32, _mm512_mask_reduce_max_epi32, i32::MIN, i32::max;
}

integer_reductions! {
    __m512i, u32, 16, __mmask16, "avx512f";
    _mm512_reduce_min_epu32, _mm512_mask_reduce_min_epu32, u32::MAX, u32::min;
    _mm512_reduce_max_epu32, _mm512_mask_reduce_max_epu32, u32::MIN, u32::max;
}

integer_reductions! {
    __m512i, i64, 8, __mmask8, "avx512f";
    _mm512_reduce_add_epi64, _mm512_mask_reduce_add_epi64, 0, i64::wrapping_add;
    _mm512_reduce_mul_epi64, _mm512_mask_reduce_mul_epi64, 1, i64::wrapping_mul;
    _mm512_reduce_and_epi64, _mm512_mask_reduce_and_epi64, !0, i64::bitand;
    _mm512_reduce_or_epi64, _mm512_mask_reduce_or_epi64, 0, i64::bitor;
    _mm512_reduce_min_epi64, _mm512_mask_reduce_min_epi64, i64::MAX, i64::min;
    _mm512_reduce_max_epi64, _mm512_mask_reduce_max_epi64, i64::MIN, i64::max;
}

integer_reductions! {
    __m512i, u64, 8, __mmask8, "avx512f";
    _mm512_reduce_min_epu64, _mm512_mask_reduce_min_epu64, u64::MAX, u64::min;
    _mm512_reduce_max_epu64, _mm512_mask_reduce_max_epu64, u64::MIN, u64::max;
}
