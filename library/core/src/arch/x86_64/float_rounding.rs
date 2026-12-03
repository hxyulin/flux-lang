//! AVX-512 arithmetic with forced rounding or suppressed exceptions.
use super::{__m128, __m128d, __m256, __m256d, __m512, __m512d, __mmask8, __mmask16};
use crate::arch::asm;

macro_rules! round_instruction {
    ($opcode:literal, $decorator:literal, $a:ident, $b:ident) => {
        // SAFETY: this is a register-only instruction within its target-feature context.
        unsafe {
            asm!(concat!($opcode, " {0:x}, {0:x}, {1:x}", $decorator),
                inout(xmm_reg) $a, in(xmm_reg) $b, options(nomem, nostack));
        }
    };
}

macro_rules! embedded_rounding {
    ($($name:ident, $lane:ty, $opcode:literal;)+) => {$(
        #[inline]
        #[target_feature(enable = "avx512f")]
        fn $name<const CONTROL: i32>(mut a: $lane, b: $lane) -> $lane {
            rounding_instruction!(embedded, CONTROL, round_instruction, $opcode, a, b);
            a
        }
    )+};
}

macro_rules! fused_instruction {
    ($opcode:literal, $decorator:literal, $a:ident, $b:ident, $c:ident) => {
        // SAFETY: the feature context supplies FMA and the instruction only uses registers.
        unsafe {
            asm!(concat!($opcode, " {0:x}, {1:x}, {2:x}", $decorator),
                inout(xmm_reg) $a, in(xmm_reg) $b, in(xmm_reg) $c, options(nomem, nostack));
        }
    };
}

macro_rules! embedded_fused {
    ($($name:ident, $lane:ty, $opcode:literal;)+) => {$(
        #[inline]
        #[target_feature(enable = "avx512f")]
        fn $name<const CONTROL: i32>(mut a: $lane, b: $lane, c: $lane) -> $lane {
            rounding_instruction!(embedded, CONTROL, fused_instruction, $opcode, a, b, c);
            a
        }
    )+};
}

embedded_fused! {
    fma_add_f32, f32, "vfmadd213ss";
    fma_add_f64, f64, "vfmadd213sd";
    fma_sub_f32, f32, "vfmsub213ss";
    fma_sub_f64, f64, "vfmsub213sd";
    fma_neg_add_f32, f32, "vfnmadd213ss";
    fma_neg_add_f64, f64, "vfnmadd213sd";
    fma_neg_sub_f32, f32, "vfnmsub213ss";
    fma_neg_sub_f64, f64, "vfnmsub213sd";
}

macro_rules! fused_round_lanes {
    ($vec:ident, $count:literal, $even:ident, $odd:ident, $control:ident;
        $fallback:expr, $mask:expr; $a:expr, $b:expr, $c:expr) => {{
        let mut lanes = $fallback;
        for i in 0..$count {
            if ($mask >> i) & 1 != 0 {
                lanes[i] = if i % 2 == 0 {
                    $even::<$control>($a.0[i], $b.0[i], $c.0[i])
                } else {
                    $odd::<$control>($a.0[i], $b.0[i], $c.0[i])
                };
            }
        }
        $vec(lanes)
    }};
}

macro_rules! rounded_packed_fused {
    ($($vec:ident, $count:literal, $mask:ty, $even:ident, $odd:ident;
        $plain:ident, $merge:ident, $third:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(3)]
        pub fn $plain<const CONTROL: i32>(a: $vec, b: $vec, c: $vec) -> $vec {
            check_rounding!(embedded, CONTROL);
            fused_round_lanes!($vec, $count, $even, $odd, CONTROL; a.0, u64::MAX; a, b, c)
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4)]
        pub fn $merge<const CONTROL: i32>(a: $vec, mask: $mask, b: $vec, c: $vec) -> $vec {
            check_rounding!(embedded, CONTROL);
            fused_round_lanes!($vec, $count, $even, $odd, CONTROL; a.0, mask; a, b, c)
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4)]
        pub fn $third<const CONTROL: i32>(a: $vec, b: $vec, c: $vec, mask: $mask) -> $vec {
            check_rounding!(embedded, CONTROL);
            fused_round_lanes!($vec, $count, $even, $odd, CONTROL; c.0, mask; a, b, c)
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4)]
        pub fn $zero<const CONTROL: i32>(mask: $mask, a: $vec, b: $vec, c: $vec) -> $vec {
            check_rounding!(embedded, CONTROL);
            fused_round_lanes!($vec, $count, $even, $odd, CONTROL; [0.0; $count], mask; a, b, c)
        }
    )+};
}

macro_rules! rounded_scalar_fused {
    ($($vec:ident, $op:ident; $plain:ident, $merge:ident, $third:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(3)]
        pub fn $plain<const CONTROL: i32>(mut a: $vec, b: $vec, c: $vec) -> $vec {
            check_rounding!(embedded, CONTROL);
            a.0[0] = $op::<CONTROL>(a.0[0], b.0[0], c.0[0]);
            a
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4)]
        pub fn $merge<const CONTROL: i32>(mut a: $vec, mask: __mmask8, b: $vec, c: $vec) -> $vec {
            check_rounding!(embedded, CONTROL);
            if mask & 1 != 0 {
                a.0[0] = $op::<CONTROL>(a.0[0], b.0[0], c.0[0]);
            }
            a
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4)]
        pub fn $third<const CONTROL: i32>(a: $vec, b: $vec, mut c: $vec, mask: __mmask8) -> $vec {
            check_rounding!(embedded, CONTROL);
            if mask & 1 != 0 {
                c.0[0] = $op::<CONTROL>(a.0[0], b.0[0], c.0[0]);
            }
            c
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4)]
        pub fn $zero<const CONTROL: i32>(mask: __mmask8, mut a: $vec, b: $vec, c: $vec) -> $vec {
            check_rounding!(embedded, CONTROL);
            a.0[0] = if mask & 1 != 0 { $op::<CONTROL>(a.0[0], b.0[0], c.0[0]) } else { 0.0 };
            a
        }
    )+};
}

embedded_rounding! {
    add_f32, f32, "vaddss";
    add_f64, f64, "vaddsd";
    sub_f32, f32, "vsubss";
    sub_f64, f64, "vsubsd";
    mul_f32, f32, "vmulss";
    mul_f64, f64, "vmulsd";
    div_f32, f32, "vdivss";
    div_f64, f64, "vdivsd";
    sqrt_f32, f32, "vsqrtss";
    sqrt_f64, f64, "vsqrtsd";
    scale_f32, f32, "vscalefss";
    scale_f64, f64, "vscalefsd";
}

macro_rules! suppressible_exceptions {
    ($($name:ident, $lane:ty, $opcode:literal;)+) => {$(
        #[inline]
        #[target_feature(enable = "avx512f")]
        fn $name<const CONTROL: i32>(mut a: $lane, b: $lane) -> $lane {
            rounding_instruction!(exceptions, CONTROL, round_instruction, $opcode, a, b);
            a
        }
    )+};
}

suppressible_exceptions! {
    min_f32, f32, "vminss";
    min_f64, f64, "vminsd";
    max_f32, f32, "vmaxss";
    max_f64, f64, "vmaxsd";
}

macro_rules! round_lanes {
    ($vec:ident, $count:literal, $op:ident, $control:ident;
        $fallback:expr, $mask:expr; $a:expr, $b:expr) => {{
        let mut lanes = $fallback;
        for i in 0..$count {
            if ($mask >> i) & 1 != 0 {
                lanes[i] = $op::<$control>($a.0[i], $b.0[i]);
            }
        }
        $vec(lanes)
    }};
}

macro_rules! rounded_packed {
    ($($vec:ident, $count:literal, $mask:ty, $op:ident, $mode:ident;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(2)]
        pub fn $plain<const CONTROL: i32>(a: $vec, b: $vec) -> $vec {
            check_rounding!($mode, CONTROL);
            round_lanes!($vec, $count, $op, CONTROL; a.0, u64::MAX; a, b)
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4)]
        pub fn $merge<const CONTROL: i32>(source: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
            check_rounding!($mode, CONTROL);
            round_lanes!($vec, $count, $op, CONTROL; source.0, mask; a, b)
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(3)]
        pub fn $zero<const CONTROL: i32>(mask: $mask, a: $vec, b: $vec) -> $vec {
            check_rounding!($mode, CONTROL);
            round_lanes!($vec, $count, $op, CONTROL; [0.0; $count], mask; a, b)
        }
    )+};
}

macro_rules! rounded_scalar {
    ($($vec:ident, $op:ident, $mode:ident; $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(2)]
        pub fn $plain<const CONTROL: i32>(mut a: $vec, b: $vec) -> $vec {
            check_rounding!($mode, CONTROL);
            a.0[0] = $op::<CONTROL>(a.0[0], b.0[0]);
            a
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4)]
        pub fn $merge<const CONTROL: i32>(source: $vec, mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            check_rounding!($mode, CONTROL);
            a.0[0] = if mask & 1 != 0 { $op::<CONTROL>(a.0[0], b.0[0]) } else { source.0[0] };
            a
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(3)]
        pub fn $zero<const CONTROL: i32>(mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            check_rounding!($mode, CONTROL);
            a.0[0] = if mask & 1 != 0 { $op::<CONTROL>(a.0[0], b.0[0]) } else { 0.0 };
            a
        }
    )+};
}

macro_rules! rounded_sqrt {
    ($($vec:ident, $count:literal, $mask:ty, $op:ident; $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(1)]
        pub fn $plain<const CONTROL: i32>(value: $vec) -> $vec {
            check_rounding!(embedded, CONTROL);
            round_lanes!($vec, $count, $op, CONTROL; value.0, u64::MAX; value, value)
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(3)]
        pub fn $merge<const CONTROL: i32>(source: $vec, mask: $mask, value: $vec) -> $vec {
            check_rounding!(embedded, CONTROL);
            round_lanes!($vec, $count, $op, CONTROL; source.0, mask; value, value)
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(2)]
        pub fn $zero<const CONTROL: i32>(mask: $mask, value: $vec) -> $vec {
            check_rounding!(embedded, CONTROL);
            round_lanes!($vec, $count, $op, CONTROL; [0.0; $count], mask; value, value)
        }
    )+};
}

macro_rules! packed_scales {
    ($($vec:ident, $count:literal, $mask:ty, $feature:literal, $op:ident;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(a: $vec, b: $vec) -> $vec {
            const DEFAULT: i32 = 4;
            round_lanes!($vec, $count, $op, DEFAULT; a.0, u64::MAX; a, b)
        }

        #[target_feature(enable = $feature)]
        pub fn $merge(source: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
            const DEFAULT: i32 = 4;
            round_lanes!($vec, $count, $op, DEFAULT; source.0, mask; a, b)
        }

        #[target_feature(enable = $feature)]
        pub fn $zero(mask: $mask, a: $vec, b: $vec) -> $vec {
            const DEFAULT: i32 = 4;
            round_lanes!($vec, $count, $op, DEFAULT; [0.0; $count], mask; a, b)
        }
    )+};
}

macro_rules! scalar_scales {
    ($($vec:ident, $op:ident; $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        pub fn $plain(mut a: $vec, b: $vec) -> $vec {
            a.0[0] = $op::<4>(a.0[0], b.0[0]);
            a
        }

        #[target_feature(enable = "avx512f")]
        pub fn $merge(source: $vec, mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            a.0[0] = if mask & 1 != 0 { $op::<4>(a.0[0], b.0[0]) } else { source.0[0] };
            a
        }

        #[target_feature(enable = "avx512f")]
        pub fn $zero(mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            a.0[0] = if mask & 1 != 0 { $op::<4>(a.0[0], b.0[0]) } else { 0.0 };
            a
        }
    )+};
}

packed_scales! {
    __m128, 4, __mmask8, "avx512f,avx512vl", scale_f32;
    _mm_scalef_ps, _mm_mask_scalef_ps, _mm_maskz_scalef_ps;
    __m128d, 2, __mmask8, "avx512f,avx512vl", scale_f64;
    _mm_scalef_pd, _mm_mask_scalef_pd, _mm_maskz_scalef_pd;
    __m256, 8, __mmask8, "avx512f,avx512vl", scale_f32;
    _mm256_scalef_ps, _mm256_mask_scalef_ps, _mm256_maskz_scalef_ps;
    __m256d, 4, __mmask8, "avx512f,avx512vl", scale_f64;
    _mm256_scalef_pd, _mm256_mask_scalef_pd, _mm256_maskz_scalef_pd;
    __m512, 16, __mmask16, "avx512f", scale_f32;
    _mm512_scalef_ps, _mm512_mask_scalef_ps, _mm512_maskz_scalef_ps;
    __m512d, 8, __mmask8, "avx512f", scale_f64;
    _mm512_scalef_pd, _mm512_mask_scalef_pd, _mm512_maskz_scalef_pd;
}

scalar_scales! {
    __m128, scale_f32; _mm_scalef_ss, _mm_mask_scalef_ss, _mm_maskz_scalef_ss;
    __m128d, scale_f64; _mm_scalef_sd, _mm_mask_scalef_sd, _mm_maskz_scalef_sd;
}

rounded_packed! {
    __m512, 16, __mmask16, add_f32, embedded;
    _mm512_add_round_ps, _mm512_mask_add_round_ps, _mm512_maskz_add_round_ps;
    __m512, 16, __mmask16, div_f32, embedded;
    _mm512_div_round_ps, _mm512_mask_div_round_ps, _mm512_maskz_div_round_ps;
    __m512, 16, __mmask16, max_f32, exceptions;
    _mm512_max_round_ps, _mm512_mask_max_round_ps, _mm512_maskz_max_round_ps;
    __m512, 16, __mmask16, min_f32, exceptions;
    _mm512_min_round_ps, _mm512_mask_min_round_ps, _mm512_maskz_min_round_ps;
    __m512, 16, __mmask16, mul_f32, embedded;
    _mm512_mul_round_ps, _mm512_mask_mul_round_ps, _mm512_maskz_mul_round_ps;
    __m512, 16, __mmask16, sub_f32, embedded;
    _mm512_sub_round_ps, _mm512_mask_sub_round_ps, _mm512_maskz_sub_round_ps;
    __m512d, 8, __mmask8, add_f64, embedded;
    _mm512_add_round_pd, _mm512_mask_add_round_pd, _mm512_maskz_add_round_pd;
    __m512d, 8, __mmask8, div_f64, embedded;
    _mm512_div_round_pd, _mm512_mask_div_round_pd, _mm512_maskz_div_round_pd;
    __m512d, 8, __mmask8, max_f64, exceptions;
    _mm512_max_round_pd, _mm512_mask_max_round_pd, _mm512_maskz_max_round_pd;
    __m512d, 8, __mmask8, min_f64, exceptions;
    _mm512_min_round_pd, _mm512_mask_min_round_pd, _mm512_maskz_min_round_pd;
    __m512d, 8, __mmask8, mul_f64, embedded;
    _mm512_mul_round_pd, _mm512_mask_mul_round_pd, _mm512_maskz_mul_round_pd;
    __m512d, 8, __mmask8, sub_f64, embedded;
    _mm512_sub_round_pd, _mm512_mask_sub_round_pd, _mm512_maskz_sub_round_pd;
    __m512, 16, __mmask16, scale_f32, embedded;
    _mm512_scalef_round_ps, _mm512_mask_scalef_round_ps, _mm512_maskz_scalef_round_ps;
    __m512d, 8, __mmask8, scale_f64, embedded;
    _mm512_scalef_round_pd, _mm512_mask_scalef_round_pd, _mm512_maskz_scalef_round_pd;
}

rounded_sqrt! {
    __m512, 16, __mmask16, sqrt_f32;
    _mm512_sqrt_round_ps, _mm512_mask_sqrt_round_ps, _mm512_maskz_sqrt_round_ps;
    __m512d, 8, __mmask8, sqrt_f64;
    _mm512_sqrt_round_pd, _mm512_mask_sqrt_round_pd, _mm512_maskz_sqrt_round_pd;
}

rounded_scalar! {
    __m128, add_f32, embedded;
    _mm_add_round_ss, _mm_mask_add_round_ss, _mm_maskz_add_round_ss;
    __m128, div_f32, embedded;
    _mm_div_round_ss, _mm_mask_div_round_ss, _mm_maskz_div_round_ss;
    __m128, max_f32, exceptions;
    _mm_max_round_ss, _mm_mask_max_round_ss, _mm_maskz_max_round_ss;
    __m128, min_f32, exceptions;
    _mm_min_round_ss, _mm_mask_min_round_ss, _mm_maskz_min_round_ss;
    __m128, mul_f32, embedded;
    _mm_mul_round_ss, _mm_mask_mul_round_ss, _mm_maskz_mul_round_ss;
    __m128, sqrt_f32, embedded;
    _mm_sqrt_round_ss, _mm_mask_sqrt_round_ss, _mm_maskz_sqrt_round_ss;
    __m128, sub_f32, embedded;
    _mm_sub_round_ss, _mm_mask_sub_round_ss, _mm_maskz_sub_round_ss;
    __m128d, add_f64, embedded;
    _mm_add_round_sd, _mm_mask_add_round_sd, _mm_maskz_add_round_sd;
    __m128d, div_f64, embedded;
    _mm_div_round_sd, _mm_mask_div_round_sd, _mm_maskz_div_round_sd;
    __m128d, max_f64, exceptions;
    _mm_max_round_sd, _mm_mask_max_round_sd, _mm_maskz_max_round_sd;
    __m128d, min_f64, exceptions;
    _mm_min_round_sd, _mm_mask_min_round_sd, _mm_maskz_min_round_sd;
    __m128d, mul_f64, embedded;
    _mm_mul_round_sd, _mm_mask_mul_round_sd, _mm_maskz_mul_round_sd;
    __m128d, sqrt_f64, embedded;
    _mm_sqrt_round_sd, _mm_mask_sqrt_round_sd, _mm_maskz_sqrt_round_sd;
    __m128d, sub_f64, embedded;
    _mm_sub_round_sd, _mm_mask_sub_round_sd, _mm_maskz_sub_round_sd;
    __m128, scale_f32, embedded;
    _mm_scalef_round_ss, _mm_mask_scalef_round_ss, _mm_maskz_scalef_round_ss;
    __m128d, scale_f64, embedded;
    _mm_scalef_round_sd, _mm_mask_scalef_round_sd, _mm_maskz_scalef_round_sd;
}

rounded_packed_fused! {
    __m512, 16, __mmask16, fma_add_f32, fma_add_f32;
    _mm512_fmadd_round_ps, _mm512_mask_fmadd_round_ps, _mm512_mask3_fmadd_round_ps, _mm512_maskz_fmadd_round_ps;
    __m512, 16, __mmask16, fma_sub_f32, fma_add_f32;
    _mm512_fmaddsub_round_ps, _mm512_mask_fmaddsub_round_ps, _mm512_mask3_fmaddsub_round_ps, _mm512_maskz_fmaddsub_round_ps;
    __m512, 16, __mmask16, fma_sub_f32, fma_sub_f32;
    _mm512_fmsub_round_ps, _mm512_mask_fmsub_round_ps, _mm512_mask3_fmsub_round_ps, _mm512_maskz_fmsub_round_ps;
    __m512, 16, __mmask16, fma_add_f32, fma_sub_f32;
    _mm512_fmsubadd_round_ps, _mm512_mask_fmsubadd_round_ps, _mm512_mask3_fmsubadd_round_ps, _mm512_maskz_fmsubadd_round_ps;
    __m512, 16, __mmask16, fma_neg_add_f32, fma_neg_add_f32;
    _mm512_fnmadd_round_ps, _mm512_mask_fnmadd_round_ps, _mm512_mask3_fnmadd_round_ps, _mm512_maskz_fnmadd_round_ps;
    __m512, 16, __mmask16, fma_neg_sub_f32, fma_neg_sub_f32;
    _mm512_fnmsub_round_ps, _mm512_mask_fnmsub_round_ps, _mm512_mask3_fnmsub_round_ps, _mm512_maskz_fnmsub_round_ps;
    __m512d, 8, __mmask8, fma_add_f64, fma_add_f64;
    _mm512_fmadd_round_pd, _mm512_mask_fmadd_round_pd, _mm512_mask3_fmadd_round_pd, _mm512_maskz_fmadd_round_pd;
    __m512d, 8, __mmask8, fma_sub_f64, fma_add_f64;
    _mm512_fmaddsub_round_pd, _mm512_mask_fmaddsub_round_pd, _mm512_mask3_fmaddsub_round_pd, _mm512_maskz_fmaddsub_round_pd;
    __m512d, 8, __mmask8, fma_sub_f64, fma_sub_f64;
    _mm512_fmsub_round_pd, _mm512_mask_fmsub_round_pd, _mm512_mask3_fmsub_round_pd, _mm512_maskz_fmsub_round_pd;
    __m512d, 8, __mmask8, fma_add_f64, fma_sub_f64;
    _mm512_fmsubadd_round_pd, _mm512_mask_fmsubadd_round_pd, _mm512_mask3_fmsubadd_round_pd, _mm512_maskz_fmsubadd_round_pd;
    __m512d, 8, __mmask8, fma_neg_add_f64, fma_neg_add_f64;
    _mm512_fnmadd_round_pd, _mm512_mask_fnmadd_round_pd, _mm512_mask3_fnmadd_round_pd, _mm512_maskz_fnmadd_round_pd;
    __m512d, 8, __mmask8, fma_neg_sub_f64, fma_neg_sub_f64;
    _mm512_fnmsub_round_pd, _mm512_mask_fnmsub_round_pd, _mm512_mask3_fnmsub_round_pd, _mm512_maskz_fnmsub_round_pd;
}

rounded_scalar_fused! {
    __m128, fma_add_f32;
    _mm_fmadd_round_ss, _mm_mask_fmadd_round_ss, _mm_mask3_fmadd_round_ss, _mm_maskz_fmadd_round_ss;
    __m128, fma_sub_f32;
    _mm_fmsub_round_ss, _mm_mask_fmsub_round_ss, _mm_mask3_fmsub_round_ss, _mm_maskz_fmsub_round_ss;
    __m128, fma_neg_add_f32;
    _mm_fnmadd_round_ss, _mm_mask_fnmadd_round_ss, _mm_mask3_fnmadd_round_ss, _mm_maskz_fnmadd_round_ss;
    __m128, fma_neg_sub_f32;
    _mm_fnmsub_round_ss, _mm_mask_fnmsub_round_ss, _mm_mask3_fnmsub_round_ss, _mm_maskz_fnmsub_round_ss;
    __m128d, fma_add_f64;
    _mm_fmadd_round_sd, _mm_mask_fmadd_round_sd, _mm_mask3_fmadd_round_sd, _mm_maskz_fmadd_round_sd;
    __m128d, fma_sub_f64;
    _mm_fmsub_round_sd, _mm_mask_fmsub_round_sd, _mm_mask3_fmsub_round_sd, _mm_maskz_fmsub_round_sd;
    __m128d, fma_neg_add_f64;
    _mm_fnmadd_round_sd, _mm_mask_fnmadd_round_sd, _mm_mask3_fnmadd_round_sd, _mm_maskz_fnmadd_round_sd;
    __m128d, fma_neg_sub_f64;
    _mm_fnmsub_round_sd, _mm_mask_fnmsub_round_sd, _mm_mask3_fnmsub_round_sd, _mm_maskz_fnmsub_round_sd;
}
