//! Packed dot products and 52-bit multiply-add accumulations.
use super::{__m128i, __m256i, __m512i, __mmask8, __mmask16};
use crate::mem::transmute;

macro_rules! add_dot_product {
    (wrapping, $acc:expr, $sum:ident) => { ($acc as i64 + $sum) as u32 };
    (signed, $acc:expr, $sum:ident) => {
        (($acc as i32 as i64 + $sum).clamp(i32::MIN as i64, i32::MAX as i64) as i32) as u32
    };
    (unsigned, $acc:expr, $sum:ident) => {
        ($acc as i64 + $sum).min(u32::MAX as i64) as u32
    };
}

macro_rules! accumulation_lane {
    (dot $group:literal $mode:ident; $i:ident, $acc:ident, $a:ident, $b:ident) => {{
        let mut sum = 0i64;
        for j in 0..$group {
            let index = $group * $i + j;
            sum += ($a[index] as i64) * ($b[index] as i64);
        }
        add_dot_product!($mode, $acc[$i], sum)
    }};
    (product52 $shift:literal $mode:ident; $i:ident, $acc:ident, $a:ident, $b:ident) => {{
        let mask = (1u64 << 52) - 1;
        let product = (($a[$i] & mask) as u128) * (($b[$i] & mask) as u128);
        $acc[$i].wrapping_add(((product >> $shift) as u64) & mask)
    }};
}

macro_rules! accumulated_lanes {
    ($vec:ty, $lhs:ty, $rhs:ty, $inputs:literal, $acc_lane:ty, $outputs:literal, $op:ident $n:literal $mode:ident;
        $acc:expr, $left:expr, $right:expr, $fallback:expr, $mask:expr) => {{
        // SAFETY: the typed arrays account for each byte of their vectors.
        let acc = unsafe { transmute::<$vec, [$acc_lane; $outputs]>($acc) };
        let a = unsafe { transmute::<$vec, [$lhs; $inputs]>($left) };
        let b = unsafe { transmute::<$vec, [$rhs; $inputs]>($right) };
        let mut result: [$acc_lane; $outputs] = $fallback;
        for i in 0..$outputs {
            if ($mask >> i) & 1 != 0 {
                result[i] = accumulation_lane!($op $n $mode; i, acc, a, b);
            }
        }
        // SAFETY: the result contains every byte of the output vector.
        unsafe { transmute::<[$acc_lane; $outputs], $vec>(result) }
    }};
}

macro_rules! integer_accumulations {
    ($($vec:ty, $lhs:ty, $rhs:ty, $inputs:literal, $acc_lane:ty, $outputs:literal, $mask:ty, $op:ident $n:literal $mode:ident;
        $plain:ident, $feature:literal; [$($merge:ident, $zero:ident, $masked_feature:literal)?];)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(accumulator: $vec, a: $vec, b: $vec) -> $vec {
            accumulated_lanes!($vec, $lhs, $rhs, $inputs, $acc_lane, $outputs, $op $n $mode;
                accumulator, a, b, [0; $outputs], u64::MAX)
        }

        $(
            #[target_feature(enable = $masked_feature)]
            pub fn $merge(accumulator: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
                // SAFETY: the typed fallback uses every initialized byte of the accumulator.
                let fallback = unsafe { transmute(accumulator) };
                accumulated_lanes!($vec, $lhs, $rhs, $inputs, $acc_lane, $outputs, $op $n $mode;
                    accumulator, a, b, fallback, mask as u64)
            }

            #[target_feature(enable = $masked_feature)]
            pub fn $zero(mask: $mask, accumulator: $vec, a: $vec, b: $vec) -> $vec {
                accumulated_lanes!($vec, $lhs, $rhs, $inputs, $acc_lane, $outputs, $op $n $mode;
                    accumulator, a, b, [0; $outputs], mask as u64)
            }
        )?
    )+};
}

integer_accumulations! {
    __m128i, i8, i8, 16, u32, 4, __mmask8, dot 4 wrapping;
    _mm_dpbssd_epi32, "avxvnniint8";
    [];
    __m128i, i8, i8, 16, u32, 4, __mmask8, dot 4 signed;
    _mm_dpbssds_epi32, "avxvnniint8";
    [];
    __m128i, i8, u8, 16, u32, 4, __mmask8, dot 4 wrapping;
    _mm_dpbsud_epi32, "avxvnniint8";
    [];
    __m128i, i8, u8, 16, u32, 4, __mmask8, dot 4 signed;
    _mm_dpbsuds_epi32, "avxvnniint8";
    [];
    __m128i, u8, i8, 16, u32, 4, __mmask8, dot 4 wrapping;
    _mm_dpbusd_epi32, "avx512vnni,avx512vl";
    [_mm_mask_dpbusd_epi32, _mm_maskz_dpbusd_epi32, "avx512vnni,avx512vl"];
    __m128i, u8, i8, 16, u32, 4, __mmask8, dot 4 wrapping;
    _mm_dpbusd_avx_epi32, "avxvnni";
    [];
    __m128i, u8, i8, 16, u32, 4, __mmask8, dot 4 signed;
    _mm_dpbusds_epi32, "avx512vnni,avx512vl";
    [_mm_mask_dpbusds_epi32, _mm_maskz_dpbusds_epi32, "avx512vnni,avx512vl"];
    __m128i, u8, i8, 16, u32, 4, __mmask8, dot 4 signed;
    _mm_dpbusds_avx_epi32, "avxvnni";
    [];
    __m128i, u8, u8, 16, u32, 4, __mmask8, dot 4 wrapping;
    _mm_dpbuud_epi32, "avxvnniint8";
    [];
    __m128i, u8, u8, 16, u32, 4, __mmask8, dot 4 unsigned;
    _mm_dpbuuds_epi32, "avxvnniint8";
    [];
    __m128i, i16, i16, 8, u32, 4, __mmask8, dot 2 wrapping;
    _mm_dpwssd_epi32, "avx512vnni,avx512vl";
    [_mm_mask_dpwssd_epi32, _mm_maskz_dpwssd_epi32, "avx512vnni,avx512vl"];
    __m128i, i16, i16, 8, u32, 4, __mmask8, dot 2 wrapping;
    _mm_dpwssd_avx_epi32, "avxvnni";
    [];
    __m128i, i16, i16, 8, u32, 4, __mmask8, dot 2 signed;
    _mm_dpwssds_epi32, "avx512vnni,avx512vl";
    [_mm_mask_dpwssds_epi32, _mm_maskz_dpwssds_epi32, "avx512vnni,avx512vl"];
    __m128i, i16, i16, 8, u32, 4, __mmask8, dot 2 signed;
    _mm_dpwssds_avx_epi32, "avxvnni";
    [];
    __m128i, i16, u16, 8, u32, 4, __mmask8, dot 2 wrapping;
    _mm_dpwsud_epi32, "avxvnniint16";
    [];
    __m128i, i16, u16, 8, u32, 4, __mmask8, dot 2 signed;
    _mm_dpwsuds_epi32, "avxvnniint16";
    [];
    __m128i, u16, i16, 8, u32, 4, __mmask8, dot 2 wrapping;
    _mm_dpwusd_epi32, "avxvnniint16";
    [];
    __m128i, u16, i16, 8, u32, 4, __mmask8, dot 2 signed;
    _mm_dpwusds_epi32, "avxvnniint16";
    [];
    __m128i, u16, u16, 8, u32, 4, __mmask8, dot 2 wrapping;
    _mm_dpwuud_epi32, "avxvnniint16";
    [];
    __m128i, u16, u16, 8, u32, 4, __mmask8, dot 2 unsigned;
    _mm_dpwuuds_epi32, "avxvnniint16";
    [];
    __m128i, u64, u64, 2, u64, 2, __mmask8, product52 52 wrapping;
    _mm_madd52hi_epu64, "avx512ifma,avx512vl";
    [_mm_mask_madd52hi_epu64, _mm_maskz_madd52hi_epu64, "avx512ifma,avx512vl"];
    __m128i, u64, u64, 2, u64, 2, __mmask8, product52 52 wrapping;
    _mm_madd52hi_avx_epu64, "avxifma";
    [];
    __m128i, u64, u64, 2, u64, 2, __mmask8, product52 0 wrapping;
    _mm_madd52lo_epu64, "avx512ifma,avx512vl";
    [_mm_mask_madd52lo_epu64, _mm_maskz_madd52lo_epu64, "avx512ifma,avx512vl"];
    __m128i, u64, u64, 2, u64, 2, __mmask8, product52 0 wrapping;
    _mm_madd52lo_avx_epu64, "avxifma";
    [];
    __m256i, i8, i8, 32, u32, 8, __mmask8, dot 4 wrapping;
    _mm256_dpbssd_epi32, "avxvnniint8";
    [];
    __m256i, i8, i8, 32, u32, 8, __mmask8, dot 4 signed;
    _mm256_dpbssds_epi32, "avxvnniint8";
    [];
    __m256i, i8, u8, 32, u32, 8, __mmask8, dot 4 wrapping;
    _mm256_dpbsud_epi32, "avxvnniint8";
    [];
    __m256i, i8, u8, 32, u32, 8, __mmask8, dot 4 signed;
    _mm256_dpbsuds_epi32, "avxvnniint8";
    [];
    __m256i, u8, i8, 32, u32, 8, __mmask8, dot 4 wrapping;
    _mm256_dpbusd_epi32, "avx512vnni,avx512vl";
    [_mm256_mask_dpbusd_epi32, _mm256_maskz_dpbusd_epi32, "avx512vnni,avx512vl"];
    __m256i, u8, i8, 32, u32, 8, __mmask8, dot 4 wrapping;
    _mm256_dpbusd_avx_epi32, "avxvnni";
    [];
    __m256i, u8, i8, 32, u32, 8, __mmask8, dot 4 signed;
    _mm256_dpbusds_epi32, "avx512vnni,avx512vl";
    [_mm256_mask_dpbusds_epi32, _mm256_maskz_dpbusds_epi32, "avx512vnni,avx512vl"];
    __m256i, u8, i8, 32, u32, 8, __mmask8, dot 4 signed;
    _mm256_dpbusds_avx_epi32, "avxvnni";
    [];
    __m256i, u8, u8, 32, u32, 8, __mmask8, dot 4 wrapping;
    _mm256_dpbuud_epi32, "avxvnniint8";
    [];
    __m256i, u8, u8, 32, u32, 8, __mmask8, dot 4 unsigned;
    _mm256_dpbuuds_epi32, "avxvnniint8";
    [];
    __m256i, i16, i16, 16, u32, 8, __mmask8, dot 2 wrapping;
    _mm256_dpwssd_epi32, "avx512vnni,avx512vl";
    [_mm256_mask_dpwssd_epi32, _mm256_maskz_dpwssd_epi32, "avx512vnni,avx512vl"];
    __m256i, i16, i16, 16, u32, 8, __mmask8, dot 2 wrapping;
    _mm256_dpwssd_avx_epi32, "avxvnni";
    [];
    __m256i, i16, i16, 16, u32, 8, __mmask8, dot 2 signed;
    _mm256_dpwssds_epi32, "avx512vnni,avx512vl";
    [_mm256_mask_dpwssds_epi32, _mm256_maskz_dpwssds_epi32, "avx512vnni,avx512vl"];
    __m256i, i16, i16, 16, u32, 8, __mmask8, dot 2 signed;
    _mm256_dpwssds_avx_epi32, "avxvnni";
    [];
    __m256i, i16, u16, 16, u32, 8, __mmask8, dot 2 wrapping;
    _mm256_dpwsud_epi32, "avxvnniint16";
    [];
    __m256i, i16, u16, 16, u32, 8, __mmask8, dot 2 signed;
    _mm256_dpwsuds_epi32, "avxvnniint16";
    [];
    __m256i, u16, i16, 16, u32, 8, __mmask8, dot 2 wrapping;
    _mm256_dpwusd_epi32, "avxvnniint16";
    [];
    __m256i, u16, i16, 16, u32, 8, __mmask8, dot 2 signed;
    _mm256_dpwusds_epi32, "avxvnniint16";
    [];
    __m256i, u16, u16, 16, u32, 8, __mmask8, dot 2 wrapping;
    _mm256_dpwuud_epi32, "avxvnniint16";
    [];
    __m256i, u16, u16, 16, u32, 8, __mmask8, dot 2 unsigned;
    _mm256_dpwuuds_epi32, "avxvnniint16";
    [];
    __m256i, u64, u64, 4, u64, 4, __mmask8, product52 52 wrapping;
    _mm256_madd52hi_epu64, "avx512ifma,avx512vl";
    [_mm256_mask_madd52hi_epu64, _mm256_maskz_madd52hi_epu64, "avx512ifma,avx512vl"];
    __m256i, u64, u64, 4, u64, 4, __mmask8, product52 52 wrapping;
    _mm256_madd52hi_avx_epu64, "avxifma";
    [];
    __m256i, u64, u64, 4, u64, 4, __mmask8, product52 0 wrapping;
    _mm256_madd52lo_epu64, "avx512ifma,avx512vl";
    [_mm256_mask_madd52lo_epu64, _mm256_maskz_madd52lo_epu64, "avx512ifma,avx512vl"];
    __m256i, u64, u64, 4, u64, 4, __mmask8, product52 0 wrapping;
    _mm256_madd52lo_avx_epu64, "avxifma";
    [];
    __m512i, u8, i8, 64, u32, 16, __mmask16, dot 4 wrapping;
    _mm512_dpbusd_epi32, "avx512vnni";
    [_mm512_mask_dpbusd_epi32, _mm512_maskz_dpbusd_epi32, "avx512vnni"];
    __m512i, u8, i8, 64, u32, 16, __mmask16, dot 4 signed;
    _mm512_dpbusds_epi32, "avx512vnni";
    [_mm512_mask_dpbusds_epi32, _mm512_maskz_dpbusds_epi32, "avx512vnni"];
    __m512i, i16, i16, 32, u32, 16, __mmask16, dot 2 wrapping;
    _mm512_dpwssd_epi32, "avx512vnni";
    [_mm512_mask_dpwssd_epi32, _mm512_maskz_dpwssd_epi32, "avx512vnni"];
    __m512i, i16, i16, 32, u32, 16, __mmask16, dot 2 signed;
    _mm512_dpwssds_epi32, "avx512vnni";
    [_mm512_mask_dpwssds_epi32, _mm512_maskz_dpwssds_epi32, "avx512vnni"];
    __m512i, u64, u64, 8, u64, 8, __mmask8, product52 52 wrapping;
    _mm512_madd52hi_epu64, "avx512ifma";
    [_mm512_mask_madd52hi_epu64, _mm512_maskz_madd52hi_epu64, "avx512ifma"];
    __m512i, u64, u64, 8, u64, 8, __mmask8, product52 0 wrapping;
    _mm512_madd52lo_epu64, "avx512ifma";
    [_mm512_mask_madd52lo_epu64, _mm512_maskz_madd52lo_epu64, "avx512ifma"];
}
