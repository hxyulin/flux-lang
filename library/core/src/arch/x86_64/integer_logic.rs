//! Packed integer truth tables, conflicts, and bit selection.
use super::{__m128i, __m256i, __m512i, __mmask8, __mmask16, __mmask32, __mmask64};
use crate::mem::transmute;

fn truth_table(a: u64, b: u64, c: u64, table: i32) -> u64 {
    let mut result = 0;
    for i in 0..8 {
        if (table >> i) & 1 != 0 {
            let x = if i & 4 != 0 { a } else { !a };
            let y = if i & 2 != 0 { b } else { !b };
            let z = if i & 1 != 0 { c } else { !c };
            result |= x & y & z;
        }
    }
    result
}

macro_rules! ternary_values {
    ($vec:ty, $lane:ty, $count:literal, $table:ident; $a:expr, $b:expr, $c:expr; $fallback:expr, $mask:expr) => {{
        const { assert!($table >= 0 && $table < 256); }
        // SAFETY: each array covers every byte of one input vector.
        let a = unsafe { transmute::<$vec, [$lane; $count]>($a) };
        let b = unsafe { transmute::<$vec, [$lane; $count]>($b) };
        let c = unsafe { transmute::<$vec, [$lane; $count]>($c) };
        let mut result: [$lane; $count] = $fallback;
        for i in 0..$count {
            if ($mask >> i) & 1 != 0 {
                result[i] = truth_table(a[i] as u64, b[i] as u64, c[i] as u64, $table) as $lane;
            }
        }
        // SAFETY: the lane array contains the full initialized output.
        unsafe { transmute::<[$lane; $count], $vec>(result) }
    }};
}

macro_rules! ternary_instructions {
    ($($vec:ty, $lane:ty, $count:literal, $mask:ty, $feature:literal;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3)]
        pub fn $plain<const TABLE: i32>(a: $vec, b: $vec, c: $vec) -> $vec {
            ternary_values!($vec, $lane, $count, TABLE; a, b, c; [0; $count], u64::MAX)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(4)]
        pub fn $merge<const TABLE: i32>(a: $vec, mask: $mask, b: $vec, c: $vec) -> $vec {
            // SAFETY: the fallback lane array matches the first input vector.
            let fallback = unsafe { transmute(a) };
            ternary_values!($vec, $lane, $count, TABLE; a, b, c; fallback, mask as u64)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(4)]
        pub fn $zero<const TABLE: i32>(mask: $mask, a: $vec, b: $vec, c: $vec) -> $vec {
            ternary_values!($vec, $lane, $count, TABLE; a, b, c; [0; $count], mask as u64)
        }
    )+};
}

fn conflicts<T: Copy + Eq, const N: usize>(input: [T; N], mut output: [T; N], mask: u64) -> [T; N]
where
    T: From<u16>,
{
    for i in 0..N {
        if (mask >> i) & 1 != 0 {
            let mut earlier = 0u16;
            for j in 0..i {
                earlier |= u16::from(input[i] == input[j]) << j;
            }
            output[i] = T::from(earlier);
        }
    }
    output
}

macro_rules! conflict_instructions {
    ($($vec:ty, $lane:ty, $count:literal, $mask:ty, $feature:literal;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(value: $vec) -> $vec { $zero(!0, value) }

        #[target_feature(enable = $feature)]
        pub fn $merge(source: $vec, mask: $mask, value: $vec) -> $vec {
            // SAFETY: the array representations match all initialized vector lanes.
            unsafe {
                let values: [$lane; $count] = transmute(value);
                transmute(conflicts(values, transmute(source), mask as u64))
            }
        }

        #[target_feature(enable = $feature)]
        pub fn $zero(mask: $mask, value: $vec) -> $vec {
            // SAFETY: the array representations match all initialized vector lanes.
            unsafe {
                let values: [$lane; $count] = transmute(value);
                transmute(conflicts(values, [0; $count], mask as u64))
            }
        }
    )+};
}

fn multishift<const N: usize, const Q: usize>(
    controls: [u8; N], data: [u64; Q], mut output: [u8; N], mask: u64,
) -> [u8; N] {
    for i in 0..N {
        if (mask >> i) & 1 != 0 {
            output[i] = data[i / 8].rotate_right(controls[i] as u32) as u8;
        }
    }
    output
}

macro_rules! multishift_instructions {
    ($($vec:ident, $count:literal, $quads:literal, $mask:ty, $feature:literal;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(a: $vec, b: $vec) -> $vec { $zero(!0, a, b) }

        #[target_feature(enable = $feature)]
        pub fn $merge(source: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
            // SAFETY: the qword array covers the entire input vector.
            let data: [u64; $quads] = unsafe { transmute(b) };
            $vec(multishift(a.0, data, source.0, mask as u64))
        }

        #[target_feature(enable = $feature)]
        pub fn $zero(mask: $mask, a: $vec, b: $vec) -> $vec {
            $merge($vec([0; $count]), mask, a, b)
        }
    )+};
}

macro_rules! bitshuffle_instructions {
    ($($vec:ident, $count:literal, $quads:literal, $mask:ty, $feature:literal;
        $plain:ident, $masked:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(data: $vec, indices: $vec) -> $mask {
            // SAFETY: the qword array covers the entire input vector.
            let data: [u64; $quads] = unsafe { transmute(data) };
            let mut output: $mask = 0;
            for i in 0..$count {
                let bit = (data[i / 8] >> (indices.0[i] & 63)) & 1;
                output |= (bit as $mask) << i;
            }
            output
        }

        #[target_feature(enable = $feature)]
        pub fn $masked(mask: $mask, data: $vec, indices: $vec) -> $mask {
            $plain(data, indices) & mask
        }
    )+};
}

ternary_instructions! {
    __m128i, u32, 4, __mmask8, "avx512f,avx512vl";
    _mm_ternarylogic_epi32, _mm_mask_ternarylogic_epi32, _mm_maskz_ternarylogic_epi32;
    __m128i, u64, 2, __mmask8, "avx512f,avx512vl";
    _mm_ternarylogic_epi64, _mm_mask_ternarylogic_epi64, _mm_maskz_ternarylogic_epi64;
    __m256i, u32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_ternarylogic_epi32, _mm256_mask_ternarylogic_epi32, _mm256_maskz_ternarylogic_epi32;
    __m256i, u64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_ternarylogic_epi64, _mm256_mask_ternarylogic_epi64, _mm256_maskz_ternarylogic_epi64;
    __m512i, u32, 16, __mmask16, "avx512f";
    _mm512_ternarylogic_epi32, _mm512_mask_ternarylogic_epi32, _mm512_maskz_ternarylogic_epi32;
    __m512i, u64, 8, __mmask8, "avx512f";
    _mm512_ternarylogic_epi64, _mm512_mask_ternarylogic_epi64, _mm512_maskz_ternarylogic_epi64;
}

conflict_instructions! {
    __m128i, u32, 4, __mmask8, "avx512cd,avx512vl";
    _mm_conflict_epi32, _mm_mask_conflict_epi32, _mm_maskz_conflict_epi32;
    __m128i, u64, 2, __mmask8, "avx512cd,avx512vl";
    _mm_conflict_epi64, _mm_mask_conflict_epi64, _mm_maskz_conflict_epi64;
    __m256i, u32, 8, __mmask8, "avx512cd,avx512vl";
    _mm256_conflict_epi32, _mm256_mask_conflict_epi32, _mm256_maskz_conflict_epi32;
    __m256i, u64, 4, __mmask8, "avx512cd,avx512vl";
    _mm256_conflict_epi64, _mm256_mask_conflict_epi64, _mm256_maskz_conflict_epi64;
    __m512i, u32, 16, __mmask16, "avx512cd";
    _mm512_conflict_epi32, _mm512_mask_conflict_epi32, _mm512_maskz_conflict_epi32;
    __m512i, u64, 8, __mmask8, "avx512cd";
    _mm512_conflict_epi64, _mm512_mask_conflict_epi64, _mm512_maskz_conflict_epi64;
}

multishift_instructions! {
    __m128i, 16, 2, __mmask16, "avx512vbmi,avx512vl";
    _mm_multishift_epi64_epi8, _mm_mask_multishift_epi64_epi8, _mm_maskz_multishift_epi64_epi8;
    __m256i, 32, 4, __mmask32, "avx512vbmi,avx512vl";
    _mm256_multishift_epi64_epi8, _mm256_mask_multishift_epi64_epi8, _mm256_maskz_multishift_epi64_epi8;
    __m512i, 64, 8, __mmask64, "avx512vbmi";
    _mm512_multishift_epi64_epi8, _mm512_mask_multishift_epi64_epi8, _mm512_maskz_multishift_epi64_epi8;
}

bitshuffle_instructions! {
    __m128i, 16, 2, __mmask16, "avx512bitalg,avx512vl";
    _mm_bitshuffle_epi64_mask, _mm_mask_bitshuffle_epi64_mask;
    __m256i, 32, 4, __mmask32, "avx512bitalg,avx512vl";
    _mm256_bitshuffle_epi64_mask, _mm256_mask_bitshuffle_epi64_mask;
    __m512i, 64, 8, __mmask64, "avx512bitalg";
    _mm512_bitshuffle_epi64_mask, _mm512_mask_bitshuffle_epi64_mask;
}
