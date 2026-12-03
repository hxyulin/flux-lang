//! Single-rounding multiply-add operations with packed and scalar masks.
use super::{__m128, __m128d, __m256, __m256d, __m512, __m512d, __mmask8, __mmask16};

#[rustc_intrinsic]
const fn fmaf32(x: f32, y: f32, z: f32) -> f32 { loop {} }

#[rustc_intrinsic]
const fn fmaf64(x: f64, y: f64, z: f64) -> f64 { loop {} }

macro_rules! fused_lane {
    (add, $fma:ident, $i:expr; $a:expr, $b:expr, $c:expr) => { $fma($a, $b, $c) };
    (sub, $fma:ident, $i:expr; $a:expr, $b:expr, $c:expr) => { $fma($a, $b, -$c) };
    (neg_add, $fma:ident, $i:expr; $a:expr, $b:expr, $c:expr) => { $fma(-$a, $b, $c) };
    (neg_sub, $fma:ident, $i:expr; $a:expr, $b:expr, $c:expr) => { $fma(-$a, $b, -$c) };
    (alternating_sub, $fma:ident, $i:expr; $a:expr, $b:expr, $c:expr) => {
        $fma($a, $b, if $i % 2 == 0 { -$c } else { $c })
    };
    (alternating_add, $fma:ident, $i:expr; $a:expr, $b:expr, $c:expr) => {
        $fma($a, $b, if $i % 2 == 0 { $c } else { -$c })
    };
}

macro_rules! fused_lanes {
    ($vec:ident, $count:literal, $kind:ident, $fma:ident;
        $fallback:expr, $mask:expr; $a:expr, $b:expr, $c:expr) => {{
        let mut lanes = $fallback;
        for i in 0..$count {
            if ($mask >> i) & 1 != 0 {
                lanes[i] = fused_lane!($kind, $fma, i; $a.0[i], $b.0[i], $c.0[i]);
            }
        }
        $vec(lanes)
    }};
}

macro_rules! packed_fused {
    ($vec:ident, $count:literal, $mask:ty, $fma:ident, $feature:literal, $masked_feature:literal;
        $($kind:ident, $plain:ident, $first:ident, $third:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(a: $vec, b: $vec, c: $vec) -> $vec {
            fused_lanes!($vec, $count, $kind, $fma; a.0, u64::MAX; a, b, c)
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $first(a: $vec, mask: $mask, b: $vec, c: $vec) -> $vec {
            fused_lanes!($vec, $count, $kind, $fma; a.0, mask; a, b, c)
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $third(a: $vec, b: $vec, c: $vec, mask: $mask) -> $vec {
            fused_lanes!($vec, $count, $kind, $fma; c.0, mask; a, b, c)
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $zero(mask: $mask, a: $vec, b: $vec, c: $vec) -> $vec {
            fused_lanes!($vec, $count, $kind, $fma; [0.0; $count], mask; a, b, c)
        }
    )+};
}

macro_rules! scalar_fused {
    ($vec:ident, $fma:ident;
        $($kind:ident, $plain:ident, $first:ident, $third:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "fma")]
        pub fn $plain(mut a: $vec, b: $vec, c: $vec) -> $vec {
            a.0[0] = fused_lane!($kind, $fma, 0; a.0[0], b.0[0], c.0[0]);
            a
        }

        #[target_feature(enable = "avx512f")]
        pub fn $first(mut a: $vec, mask: __mmask8, b: $vec, c: $vec) -> $vec {
            if mask & 1 != 0 {
                a.0[0] = fused_lane!($kind, $fma, 0; a.0[0], b.0[0], c.0[0]);
            }
            a
        }

        #[target_feature(enable = "avx512f")]
        pub fn $third(a: $vec, b: $vec, mut c: $vec, mask: __mmask8) -> $vec {
            if mask & 1 != 0 {
                c.0[0] = fused_lane!($kind, $fma, 0; a.0[0], b.0[0], c.0[0]);
            }
            c
        }

        #[target_feature(enable = "avx512f")]
        pub fn $zero(mask: __mmask8, mut a: $vec, b: $vec, c: $vec) -> $vec {
            a.0[0] = if mask & 1 != 0 { fused_lane!($kind, $fma, 0; a.0[0], b.0[0], c.0[0]) } else { 0.0 };
            a
        }
    )+};
}

packed_fused! {
    __m128, 4, __mmask8, fmaf32, "fma", "avx512f,avx512vl";
    add, _mm_fmadd_ps, _mm_mask_fmadd_ps, _mm_mask3_fmadd_ps, _mm_maskz_fmadd_ps;
    sub, _mm_fmsub_ps, _mm_mask_fmsub_ps, _mm_mask3_fmsub_ps, _mm_maskz_fmsub_ps;
    neg_add, _mm_fnmadd_ps, _mm_mask_fnmadd_ps, _mm_mask3_fnmadd_ps, _mm_maskz_fnmadd_ps;
    neg_sub, _mm_fnmsub_ps, _mm_mask_fnmsub_ps, _mm_mask3_fnmsub_ps, _mm_maskz_fnmsub_ps;
    alternating_sub, _mm_fmaddsub_ps, _mm_mask_fmaddsub_ps, _mm_mask3_fmaddsub_ps, _mm_maskz_fmaddsub_ps;
    alternating_add, _mm_fmsubadd_ps, _mm_mask_fmsubadd_ps, _mm_mask3_fmsubadd_ps, _mm_maskz_fmsubadd_ps;
}

packed_fused! {
    __m128d, 2, __mmask8, fmaf64, "fma", "avx512f,avx512vl";
    add, _mm_fmadd_pd, _mm_mask_fmadd_pd, _mm_mask3_fmadd_pd, _mm_maskz_fmadd_pd;
    sub, _mm_fmsub_pd, _mm_mask_fmsub_pd, _mm_mask3_fmsub_pd, _mm_maskz_fmsub_pd;
    neg_add, _mm_fnmadd_pd, _mm_mask_fnmadd_pd, _mm_mask3_fnmadd_pd, _mm_maskz_fnmadd_pd;
    neg_sub, _mm_fnmsub_pd, _mm_mask_fnmsub_pd, _mm_mask3_fnmsub_pd, _mm_maskz_fnmsub_pd;
    alternating_sub, _mm_fmaddsub_pd, _mm_mask_fmaddsub_pd, _mm_mask3_fmaddsub_pd, _mm_maskz_fmaddsub_pd;
    alternating_add, _mm_fmsubadd_pd, _mm_mask_fmsubadd_pd, _mm_mask3_fmsubadd_pd, _mm_maskz_fmsubadd_pd;
}

packed_fused! {
    __m256, 8, __mmask8, fmaf32, "fma", "avx512f,avx512vl";
    add, _mm256_fmadd_ps, _mm256_mask_fmadd_ps, _mm256_mask3_fmadd_ps, _mm256_maskz_fmadd_ps;
    sub, _mm256_fmsub_ps, _mm256_mask_fmsub_ps, _mm256_mask3_fmsub_ps, _mm256_maskz_fmsub_ps;
    neg_add, _mm256_fnmadd_ps, _mm256_mask_fnmadd_ps, _mm256_mask3_fnmadd_ps, _mm256_maskz_fnmadd_ps;
    neg_sub, _mm256_fnmsub_ps, _mm256_mask_fnmsub_ps, _mm256_mask3_fnmsub_ps, _mm256_maskz_fnmsub_ps;
    alternating_sub, _mm256_fmaddsub_ps, _mm256_mask_fmaddsub_ps, _mm256_mask3_fmaddsub_ps, _mm256_maskz_fmaddsub_ps;
    alternating_add, _mm256_fmsubadd_ps, _mm256_mask_fmsubadd_ps, _mm256_mask3_fmsubadd_ps, _mm256_maskz_fmsubadd_ps;
}

packed_fused! {
    __m256d, 4, __mmask8, fmaf64, "fma", "avx512f,avx512vl";
    add, _mm256_fmadd_pd, _mm256_mask_fmadd_pd, _mm256_mask3_fmadd_pd, _mm256_maskz_fmadd_pd;
    sub, _mm256_fmsub_pd, _mm256_mask_fmsub_pd, _mm256_mask3_fmsub_pd, _mm256_maskz_fmsub_pd;
    neg_add, _mm256_fnmadd_pd, _mm256_mask_fnmadd_pd, _mm256_mask3_fnmadd_pd, _mm256_maskz_fnmadd_pd;
    neg_sub, _mm256_fnmsub_pd, _mm256_mask_fnmsub_pd, _mm256_mask3_fnmsub_pd, _mm256_maskz_fnmsub_pd;
    alternating_sub, _mm256_fmaddsub_pd, _mm256_mask_fmaddsub_pd, _mm256_mask3_fmaddsub_pd, _mm256_maskz_fmaddsub_pd;
    alternating_add, _mm256_fmsubadd_pd, _mm256_mask_fmsubadd_pd, _mm256_mask3_fmsubadd_pd, _mm256_maskz_fmsubadd_pd;
}

packed_fused! {
    __m512, 16, __mmask16, fmaf32, "avx512f", "avx512f";
    add, _mm512_fmadd_ps, _mm512_mask_fmadd_ps, _mm512_mask3_fmadd_ps, _mm512_maskz_fmadd_ps;
    sub, _mm512_fmsub_ps, _mm512_mask_fmsub_ps, _mm512_mask3_fmsub_ps, _mm512_maskz_fmsub_ps;
    neg_add, _mm512_fnmadd_ps, _mm512_mask_fnmadd_ps, _mm512_mask3_fnmadd_ps, _mm512_maskz_fnmadd_ps;
    neg_sub, _mm512_fnmsub_ps, _mm512_mask_fnmsub_ps, _mm512_mask3_fnmsub_ps, _mm512_maskz_fnmsub_ps;
    alternating_sub, _mm512_fmaddsub_ps, _mm512_mask_fmaddsub_ps, _mm512_mask3_fmaddsub_ps, _mm512_maskz_fmaddsub_ps;
    alternating_add, _mm512_fmsubadd_ps, _mm512_mask_fmsubadd_ps, _mm512_mask3_fmsubadd_ps, _mm512_maskz_fmsubadd_ps;
}

packed_fused! {
    __m512d, 8, __mmask8, fmaf64, "avx512f", "avx512f";
    add, _mm512_fmadd_pd, _mm512_mask_fmadd_pd, _mm512_mask3_fmadd_pd, _mm512_maskz_fmadd_pd;
    sub, _mm512_fmsub_pd, _mm512_mask_fmsub_pd, _mm512_mask3_fmsub_pd, _mm512_maskz_fmsub_pd;
    neg_add, _mm512_fnmadd_pd, _mm512_mask_fnmadd_pd, _mm512_mask3_fnmadd_pd, _mm512_maskz_fnmadd_pd;
    neg_sub, _mm512_fnmsub_pd, _mm512_mask_fnmsub_pd, _mm512_mask3_fnmsub_pd, _mm512_maskz_fnmsub_pd;
    alternating_sub, _mm512_fmaddsub_pd, _mm512_mask_fmaddsub_pd, _mm512_mask3_fmaddsub_pd, _mm512_maskz_fmaddsub_pd;
    alternating_add, _mm512_fmsubadd_pd, _mm512_mask_fmsubadd_pd, _mm512_mask3_fmsubadd_pd, _mm512_maskz_fmsubadd_pd;
}

scalar_fused! {
    __m128, fmaf32;
    add, _mm_fmadd_ss, _mm_mask_fmadd_ss, _mm_mask3_fmadd_ss, _mm_maskz_fmadd_ss;
    sub, _mm_fmsub_ss, _mm_mask_fmsub_ss, _mm_mask3_fmsub_ss, _mm_maskz_fmsub_ss;
    neg_add, _mm_fnmadd_ss, _mm_mask_fnmadd_ss, _mm_mask3_fnmadd_ss, _mm_maskz_fnmadd_ss;
    neg_sub, _mm_fnmsub_ss, _mm_mask_fnmsub_ss, _mm_mask3_fnmsub_ss, _mm_maskz_fnmsub_ss;
}

scalar_fused! {
    __m128d, fmaf64;
    add, _mm_fmadd_sd, _mm_mask_fmadd_sd, _mm_mask3_fmadd_sd, _mm_maskz_fmadd_sd;
    sub, _mm_fmsub_sd, _mm_mask_fmsub_sd, _mm_mask3_fmsub_sd, _mm_maskz_fmsub_sd;
    neg_add, _mm_fnmadd_sd, _mm_mask_fnmadd_sd, _mm_mask3_fnmadd_sd, _mm_maskz_fnmadd_sd;
    neg_sub, _mm_fnmsub_sd, _mm_mask_fnmsub_sd, _mm_mask3_fnmsub_sd, _mm_maskz_fnmsub_sd;
}
