//! Saturating packs and products that change the width of integer lanes.
use super::{__m128i, __m256i, __m512i, __mmask8, __mmask16, __mmask32, __mmask64};
use crate::{arch::asm, mem::transmute};

macro_rules! width_lane {
    (pack, $lhs:ty, $out:ty; $i:ident, $a:ident, $b:ident) => {{
        let block = (128 / <$out>::BITS) as usize;
        let half = block / 2;
        let index = ($i / block) * half + $i % half;
        let value = if $i % block < half { $a[index] } else { $b[index] };
        value.clamp(<$out>::MIN as $lhs, <$out>::MAX as $lhs) as $out
    }};
    (mul_even, $lhs:ty, $out:ty; $i:ident, $a:ident, $b:ident) => {
        ($a[2 * $i] as $out) * ($b[2 * $i] as $out)
    };
    (mul_low, $lhs:ty, $out:ty; $i:ident, $a:ident, $b:ident) => {
        $a[$i].wrapping_mul($b[$i])
    };
    (madd, $lhs:ty, $out:ty; $i:ident, $a:ident, $b:ident) => {{
        let j = 2 * $i;
        let lo = ($a[j] as i32) * ($b[j] as i32);
        let hi = ($a[j + 1] as i32) * ($b[j + 1] as i32);
        lo.wrapping_add(hi)
    }};
    (madd_saturating, $lhs:ty, $out:ty; $i:ident, $a:ident, $b:ident) => {{
        let j = 2 * $i;
        let lo = ($a[j] as i32) * ($b[j] as i32);
        let hi = ($a[j + 1] as i32) * ($b[j + 1] as i32);
        (lo + hi).clamp(i16::MIN as i32, i16::MAX as i32) as i16
    }};
    (sign, $lhs:ty, $out:ty; $i:ident, $a:ident, $b:ident) => {
        $a[$i].wrapping_mul($b[$i].signum())
    };
    (sad, $lhs:ty, $out:ty; $i:ident, $a:ident, $b:ident) => {{
        let mut sum = 0u64;
        for j in 8 * $i..8 * ($i + 1) {
            sum += u64::from($a[j].abs_diff($b[j]));
        }
        sum
    }};
}

macro_rules! width_values {
    ($vec:ty, $lhs:ty, $rhs:ty, $inputs:literal, $out:ty, $outputs:literal, $op:ident;
        $left:expr, $right:expr, $fallback:expr, $mask:expr) => {{
        // SAFETY: each lane array matches the complete input vector layout.
        let a = unsafe { transmute::<$vec, [$lhs; $inputs]>($left) };
        let b = unsafe { transmute::<$vec, [$rhs; $inputs]>($right) };
        let mut result: [$out; $outputs] = $fallback;
        for i in 0..$outputs {
            if ($mask >> i) & 1 != 0 {
                result[i] = width_lane!($op, $lhs, $out; i, a, b);
            }
        }
        // SAFETY: the initialized result lanes account for every output byte.
        unsafe { transmute::<[$out; $outputs], $vec>(result) }
    }};
}

macro_rules! integer_width_operations {
    ($($vec:ty, $lhs:ty, $rhs:ty, $inputs:literal, $out:ty, $outputs:literal, $mask:ty, $op:ident;
        [$($plain:ident, $feature:literal)?] [$($merge:ident, $merge_feature:literal)?]
        [$($zero:ident, $zero_feature:literal)?];)+) => {$(
        $(
            #[target_feature(enable = $feature)]
            pub fn $plain(a: $vec, b: $vec) -> $vec {
                width_values!($vec, $lhs, $rhs, $inputs, $out, $outputs, $op;
                    a, b, [0; $outputs], u64::MAX)
            }
        )?

        $(
            #[target_feature(enable = $merge_feature)]
            pub fn $merge(source: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
                // SAFETY: every output lane corresponds to initialized bytes of source.
                let fallback = unsafe { transmute(source) };
                width_values!($vec, $lhs, $rhs, $inputs, $out, $outputs, $op;
                    a, b, fallback, mask as u64)
            }
        )?

        $(
            #[target_feature(enable = $zero_feature)]
            pub fn $zero(mask: $mask, a: $vec, b: $vec) -> $vec {
                width_values!($vec, $lhs, $rhs, $inputs, $out, $outputs, $op;
                    a, b, [0; $outputs], mask as u64)
            }
        )?
    )+};
}

integer_width_operations! {
    __m128i, i8, i8, 16, i8, 16, __mmask16, sign;
    [_mm_sign_epi8, "ssse3"] [] [];
    __m128i, i16, i16, 8, i16, 8, __mmask8, sign;
    [_mm_sign_epi16, "ssse3"] [] [];
    __m128i, i32, i32, 4, i32, 4, __mmask8, sign;
    [_mm_sign_epi32, "ssse3"] [] [];
    __m256i, i8, i8, 32, i8, 32, __mmask32, sign;
    [_mm256_sign_epi8, "avx2"] [] [];
    __m256i, i16, i16, 16, i16, 16, __mmask16, sign;
    [_mm256_sign_epi16, "avx2"] [] [];
    __m256i, i32, i32, 8, i32, 8, __mmask8, sign;
    [_mm256_sign_epi32, "avx2"] [] [];
    __m128i, u8, u8, 16, u64, 2, __mmask8, sad;
    [_mm_sad_epu8, "sse2"] [] [];
    __m256i, u8, u8, 32, u64, 4, __mmask8, sad;
    [_mm256_sad_epu8, "avx2"] [] [];
    __m512i, u8, u8, 64, u64, 8, __mmask8, sad;
    [_mm512_sad_epu8, "avx512bw"] [] [];
}

macro_rules! multiple_sad {
    ($($name:ident, $vec:ty, $bytes:literal, $words:literal, $bits:literal, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $name<const IMM8: i32>(a: $vec, b: $vec) -> $vec {
            const { assert!(IMM8 >= 0 && IMM8 < 1 << $bits); }
            let mut sums = [0u16; $words];
            for block in 0..($bytes / 16) {
                let control = (IMM8 >> (3 * block)) as usize;
                let a_start = 16 * block + ((control >> 2) & 1) * 4;
                let b_start = 16 * block + (control & 3) * 4;
                for i in 0..8 {
                    for j in 0..4 {
                        sums[8 * block + i] += u16::from(a.0[a_start + i + j].abs_diff(b.0[b_start + j]));
                    }
                }
            }
            // SAFETY: the sums account for every byte in the destination vector.
            unsafe { transmute(sums) }
        }
    )+};
}

multiple_sad! {
    _mm_mpsadbw_epu8, __m128i, 16, 8, 3, "sse4.1";
    _mm256_mpsadbw_epu8, __m256i, 32, 16, 8, "avx2";
}

#[target_feature(enable = "sse4.1")]
pub fn _mm_minpos_epu16(a: __m128i) -> __m128i {
    // SAFETY: the eight words account for the complete vector layout.
    let lanes: [u16; 8] = unsafe { transmute(a) };
    let mut index = 0;
    for i in 1..lanes.len() {
        if lanes[i] < lanes[index] {
            index = i;
        }
    }
    // SAFETY: PHMINPOSUW clears the upper six words.
    unsafe { transmute([lanes[index], index as u16, 0, 0, 0, 0, 0, 0]) }
}

macro_rules! double_block_sad {
    ($($name:ident, $merge:ident, $zero:ident, $mov:ident, $movz:ident,
        $vec:ty, $mask:ty, $width:tt, $evex:literal, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $name<const IMM8: i32>(mut a: $vec, b: $vec) -> $vec {
            const { assert!(IMM8 >= 0 && IMM8 < 256); }
            // SAFETY: VDBPSADBW updates vector register 0 and reads vector register 2.
            // The load and store use the full sizes of the local vectors.
            unsafe {
                asm!(load_v0_from_rdi!($width), load_v2_from_rsi!($width),
                    ".byte 0x62, 0xf3, 0x7d, {evex}, 0x42, 0xc2, {imm}",
                    store_v0_to_rdi!($width), imm = const IMM8, evex = const $evex,
                    in("rdi") &raw mut a, in("rsi") &raw const b, out("xmm0") _, out("xmm2") _,
                    options(nostack, preserves_flags));
            }
            a
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(4)]
        pub fn $merge<const IMM8: i32>(source: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
            crate::arch::x86_64::$mov(source, mask, $name::<IMM8>(a, b))
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3)]
        pub fn $zero<const IMM8: i32>(mask: $mask, a: $vec, b: $vec) -> $vec {
            crate::arch::x86_64::$movz(mask, $name::<IMM8>(a, b))
        }
    )+};
}

double_block_sad! {
    _mm_dbsad_epu8, _mm_mask_dbsad_epu8, _mm_maskz_dbsad_epu8,
    _mm_mask_mov_epi16, _mm_maskz_mov_epi16, __m128i, __mmask8, 128, 0x08, "avx512bw,avx512vl";
    _mm256_dbsad_epu8, _mm256_mask_dbsad_epu8, _mm256_maskz_dbsad_epu8,
    _mm256_mask_mov_epi16, _mm256_maskz_mov_epi16, __m256i, __mmask16, 256, 0x28, "avx512bw,avx512vl";
    _mm512_dbsad_epu8, _mm512_mask_dbsad_epu8, _mm512_maskz_dbsad_epu8,
    _mm512_mask_mov_epi16, _mm512_maskz_mov_epi16, __m512i, __mmask32, 512, 0x48, "avx512bw";
}

integer_width_operations! {
    __m128i, i16, i16, 8, i32, 4, __mmask8, madd;
    [_mm_madd_epi16, "sse2"]
    [_mm_mask_madd_epi16, "avx512bw,avx512vl"]
    [_mm_maskz_madd_epi16, "avx512bw,avx512vl"];
    __m128i, u8, i8, 16, i16, 8, __mmask8, madd_saturating;
    [_mm_maddubs_epi16, "ssse3"]
    [_mm_mask_maddubs_epi16, "avx512bw,avx512vl"]
    [_mm_maskz_maddubs_epi16, "avx512bw,avx512vl"];
    __m128i, i32, i32, 4, i64, 2, __mmask8, mul_even;
    [_mm_mul_epi32, "sse4.1"]
    [_mm_mask_mul_epi32, "avx512f,avx512vl"]
    [_mm_maskz_mul_epi32, "avx512f,avx512vl"];
    __m128i, u32, u32, 4, u64, 2, __mmask8, mul_even;
    []
    [_mm_mask_mul_epu32, "avx512f,avx512vl"]
    [_mm_maskz_mul_epu32, "avx512f,avx512vl"];
    __m128i, i16, i16, 8, i8, 16, __mmask16, pack;
    []
    [_mm_mask_packs_epi16, "avx512bw,avx512vl"]
    [_mm_maskz_packs_epi16, "avx512bw,avx512vl"];
    __m128i, i32, i32, 4, i16, 8, __mmask8, pack;
    []
    [_mm_mask_packs_epi32, "avx512bw,avx512vl"]
    [_mm_maskz_packs_epi32, "avx512bw,avx512vl"];
    __m128i, i16, i16, 8, u8, 16, __mmask16, pack;
    [_mm_packus_epi16, "sse2"]
    [_mm_mask_packus_epi16, "avx512bw,avx512vl"]
    [_mm_maskz_packus_epi16, "avx512bw,avx512vl"];
    __m128i, i32, i32, 4, u16, 8, __mmask8, pack;
    [_mm_packus_epi32, "sse4.1"]
    [_mm_mask_packus_epi32, "avx512bw,avx512vl"]
    [_mm_maskz_packus_epi32, "avx512bw,avx512vl"];
    __m256i, i16, i16, 16, i32, 8, __mmask8, madd;
    [_mm256_madd_epi16, "avx2"]
    [_mm256_mask_madd_epi16, "avx512bw,avx512vl"]
    [_mm256_maskz_madd_epi16, "avx512bw,avx512vl"];
    __m256i, u8, i8, 32, i16, 16, __mmask16, madd_saturating;
    [_mm256_maddubs_epi16, "avx2"]
    [_mm256_mask_maddubs_epi16, "avx512bw,avx512vl"]
    [_mm256_maskz_maddubs_epi16, "avx512bw,avx512vl"];
    __m256i, i32, i32, 8, i64, 4, __mmask8, mul_even;
    [_mm256_mul_epi32, "avx2"]
    [_mm256_mask_mul_epi32, "avx512f,avx512vl"]
    [_mm256_maskz_mul_epi32, "avx512f,avx512vl"];
    __m256i, u32, u32, 8, u64, 4, __mmask8, mul_even;
    [_mm256_mul_epu32, "avx2"]
    [_mm256_mask_mul_epu32, "avx512f,avx512vl"]
    [_mm256_maskz_mul_epu32, "avx512f,avx512vl"];
    __m256i, i16, i16, 16, i8, 32, __mmask32, pack;
    [_mm256_packs_epi16, "avx2"]
    [_mm256_mask_packs_epi16, "avx512bw,avx512vl"]
    [_mm256_maskz_packs_epi16, "avx512bw,avx512vl"];
    __m256i, i32, i32, 8, i16, 16, __mmask16, pack;
    [_mm256_packs_epi32, "avx2"]
    [_mm256_mask_packs_epi32, "avx512bw,avx512vl"]
    [_mm256_maskz_packs_epi32, "avx512bw,avx512vl"];
    __m256i, i16, i16, 16, u8, 32, __mmask32, pack;
    [_mm256_packus_epi16, "avx2"]
    [_mm256_mask_packus_epi16, "avx512bw,avx512vl"]
    [_mm256_maskz_packus_epi16, "avx512bw,avx512vl"];
    __m256i, i32, i32, 8, u16, 16, __mmask16, pack;
    [_mm256_packus_epi32, "avx2"]
    [_mm256_mask_packus_epi32, "avx512bw,avx512vl"]
    [_mm256_maskz_packus_epi32, "avx512bw,avx512vl"];
    __m512i, i16, i16, 32, i32, 16, __mmask16, madd;
    [_mm512_madd_epi16, "avx512bw"]
    [_mm512_mask_madd_epi16, "avx512bw"]
    [_mm512_maskz_madd_epi16, "avx512bw"];
    __m512i, u8, i8, 64, i16, 32, __mmask32, madd_saturating;
    [_mm512_maddubs_epi16, "avx512bw"]
    [_mm512_mask_maddubs_epi16, "avx512bw"]
    [_mm512_maskz_maddubs_epi16, "avx512bw"];
    __m512i, i32, i32, 16, i64, 8, __mmask8, mul_even;
    [_mm512_mul_epi32, "avx512f"]
    [_mm512_mask_mul_epi32, "avx512f"]
    [_mm512_maskz_mul_epi32, "avx512f"];
    __m512i, u32, u32, 16, u64, 8, __mmask8, mul_even;
    [_mm512_mul_epu32, "avx512f"]
    [_mm512_mask_mul_epu32, "avx512f"]
    [_mm512_maskz_mul_epu32, "avx512f"];
    __m512i, i64, i64, 8, i64, 8, __mmask8, mul_low;
    [_mm512_mullox_epi64, "avx512f"]
    [_mm512_mask_mullox_epi64, "avx512f"]
    [];
    __m512i, i16, i16, 32, i8, 64, __mmask64, pack;
    [_mm512_packs_epi16, "avx512bw"]
    [_mm512_mask_packs_epi16, "avx512bw"]
    [_mm512_maskz_packs_epi16, "avx512bw"];
    __m512i, i32, i32, 16, i16, 32, __mmask32, pack;
    [_mm512_packs_epi32, "avx512bw"]
    [_mm512_mask_packs_epi32, "avx512bw"]
    [_mm512_maskz_packs_epi32, "avx512bw"];
    __m512i, i16, i16, 32, u8, 64, __mmask64, pack;
    [_mm512_packus_epi16, "avx512bw"]
    [_mm512_mask_packus_epi16, "avx512bw"]
    [_mm512_maskz_packus_epi16, "avx512bw"];
    __m512i, i32, i32, 16, u16, 32, __mmask32, pack;
    [_mm512_packus_epi32, "avx512bw"]
    [_mm512_mask_packus_epi32, "avx512bw"]
    [_mm512_maskz_packus_epi32, "avx512bw"];
}
