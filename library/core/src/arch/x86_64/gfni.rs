//! Byte multiplication and affine maps over GF(2^8).
use super::{__m128i, __m256i, __m512i, __mmask16, __mmask32, __mmask64};

fn field_mul(mut a: u8, mut b: u8) -> u8 {
    let mut product = 0;
    for _ in 0..8 {
        product ^= a & 0u8.wrapping_sub(b & 1);
        // Reduce by x^8 + x^4 + x^3 + x + 1.
        a = (a << 1) ^ (0x1b & 0u8.wrapping_sub(a >> 7));
        b >>= 1;
    }
    product
}

fn field_inverse(mut value: u8) -> u8 {
    // a^254 gives the inverse of nonzero bytes and maps zero to zero.
    let mut result = 1;
    for i in 0..8 {
        if i != 0 {
            result = field_mul(result, value);
        }
        value = field_mul(value, value);
    }
    result
}

fn field_products<const N: usize>(a: [u8; N], b: [u8; N], mut result: [u8; N], mask: u64) -> [u8; N] {
    for i in 0..N {
        if (mask >> i) & 1 != 0 {
            result[i] = field_mul(a[i], b[i]);
        }
    }
    result
}

fn affine<const N: usize>(
    input: [u8; N], matrix: [u8; N], mut result: [u8; N], mask: u64, add: u8, inverse: bool,
) -> [u8; N] {
    for i in 0..N {
        if (mask >> i) & 1 != 0 {
            let value = if inverse { field_inverse(input[i]) } else { input[i] };
            let group = i & !7;
            let mut bits = 0;
            for bit in 0..8 {
                let row = matrix[group + 7 - bit];
                bits |= (((value & row).count_ones() & 1) as u8) << bit;
            }
            result[i] = bits ^ add;
        }
    }
    result
}

macro_rules! field_multiplications {
    ($($vec:ident, $count:literal, $mask:ty, $feature:literal, $masked_feature:literal;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(a: $vec, b: $vec) -> $vec {
            $vec(field_products(a.0, b.0, [0; $count], u64::MAX))
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $merge(source: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
            $vec(field_products(a.0, b.0, source.0, mask as u64))
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $zero(mask: $mask, a: $vec, b: $vec) -> $vec {
            $vec(field_products(a.0, b.0, [0; $count], mask as u64))
        }
    )+};
}

field_multiplications! {
    __m128i, 16, __mmask16, "gfni", "gfni,avx512bw,avx512vl";
    _mm_gf2p8mul_epi8, _mm_mask_gf2p8mul_epi8, _mm_maskz_gf2p8mul_epi8;
    __m256i, 32, __mmask32, "gfni,avx", "gfni,avx512bw,avx512vl";
    _mm256_gf2p8mul_epi8, _mm256_mask_gf2p8mul_epi8, _mm256_maskz_gf2p8mul_epi8;
    __m512i, 64, __mmask64, "gfni,avx512f", "gfni,avx512bw,avx512f";
    _mm512_gf2p8mul_epi8, _mm512_mask_gf2p8mul_epi8, _mm512_maskz_gf2p8mul_epi8;
}

macro_rules! field_affine_maps {
    ($($vec:ident, $count:literal, $mask:ty, $inverse:literal, $feature:literal, $masked_feature:literal;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $plain<const ADD: i32>(input: $vec, matrix: $vec) -> $vec {
            const { assert!(ADD >= 0 && ADD < 256); }
            $vec(affine(input.0, matrix.0, [0; $count], u64::MAX, ADD as u8, $inverse))
        }

        #[target_feature(enable = $masked_feature)]
        #[rustc_legacy_const_generics(4)]
        pub fn $merge<const ADD: i32>(source: $vec, mask: $mask, input: $vec, matrix: $vec) -> $vec {
            const { assert!(ADD >= 0 && ADD < 256); }
            $vec(affine(input.0, matrix.0, source.0, mask as u64, ADD as u8, $inverse))
        }

        #[target_feature(enable = $masked_feature)]
        #[rustc_legacy_const_generics(3)]
        pub fn $zero<const ADD: i32>(mask: $mask, input: $vec, matrix: $vec) -> $vec {
            const { assert!(ADD >= 0 && ADD < 256); }
            $vec(affine(input.0, matrix.0, [0; $count], mask as u64, ADD as u8, $inverse))
        }
    )+};
}

field_affine_maps! {
    __m128i, 16, __mmask16, false, "gfni", "gfni,avx512bw,avx512vl";
    _mm_gf2p8affine_epi64_epi8, _mm_mask_gf2p8affine_epi64_epi8, _mm_maskz_gf2p8affine_epi64_epi8;
    __m256i, 32, __mmask32, false, "gfni,avx", "gfni,avx512bw,avx512vl";
    _mm256_gf2p8affine_epi64_epi8, _mm256_mask_gf2p8affine_epi64_epi8, _mm256_maskz_gf2p8affine_epi64_epi8;
    __m512i, 64, __mmask64, false, "gfni,avx512f", "gfni,avx512bw,avx512f";
    _mm512_gf2p8affine_epi64_epi8, _mm512_mask_gf2p8affine_epi64_epi8, _mm512_maskz_gf2p8affine_epi64_epi8;
    __m128i, 16, __mmask16, true, "gfni", "gfni,avx512bw,avx512vl";
    _mm_gf2p8affineinv_epi64_epi8, _mm_mask_gf2p8affineinv_epi64_epi8, _mm_maskz_gf2p8affineinv_epi64_epi8;
    __m256i, 32, __mmask32, true, "gfni,avx", "gfni,avx512bw,avx512vl";
    _mm256_gf2p8affineinv_epi64_epi8, _mm256_mask_gf2p8affineinv_epi64_epi8, _mm256_maskz_gf2p8affineinv_epi64_epi8;
    __m512i, 64, __mmask64, true, "gfni,avx512f", "gfni,avx512bw,avx512f";
    _mm512_gf2p8affineinv_epi64_epi8, _mm512_mask_gf2p8affineinv_epi64_epi8, _mm512_maskz_gf2p8affineinv_epi64_epi8;
}
