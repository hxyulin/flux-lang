//! Floating-point rounding and lane transforms with hardware semantics.
use super::{
    _MM_MANTISSA_NORM_ENUM, _MM_MANTISSA_SIGN_ENUM, __m128, __m128d, __m256, __m256d, __m512,
    __m512d, __mmask8, __mmask16,
};
use crate::arch::asm;

macro_rules! unary_instructions {
    ($($name:ident, $lane:ty, $instruction:literal;)+) => {$(
        #[inline]
        #[target_feature(enable = "avx512f")]
        fn $name(mut value: $lane) -> $lane {
            // SAFETY: the instruction uses only the declared register and the feature is enabled.
            unsafe { asm!($instruction, inout(xmm_reg) value, options(nomem, nostack)) };
            value
        }
    )+};
}

unary_instructions! {
    exponent_f32, f32, "vgetexpss {0:x}, {0:x}, {0:x}";
    exponent_f64, f64, "vgetexpsd {0:x}, {0:x}, {0:x}";
    reciprocal_f32, f32, "vrcp14ss {0:x}, {0:x}, {0:x}";
    reciprocal_f64, f64, "vrcp14sd {0:x}, {0:x}, {0:x}";
    reciprocal_root_f32, f32, "vrsqrt14ss {0:x}, {0:x}, {0:x}";
    reciprocal_root_f64, f64, "vrsqrt14sd {0:x}, {0:x}, {0:x}";
}

macro_rules! immediate_instructions {
    ($($name:ident, $lane:ty, $feature:literal, $instruction:literal;)+) => {$(
        #[inline]
        #[target_feature(enable = $feature)]
        fn $name<const CONTROL: i32>(mut value: $lane) -> $lane {
            // SAFETY: the caller checks the immediate and the instruction only uses this register.
            unsafe { asm!($instruction, inout(xmm_reg) value, const CONTROL, options(nomem, nostack)) };
            value
        }
    )+};
}

immediate_instructions! {
    round_f32, f32, "sse4.1", "roundss {0:x}, {0:x}, {1}";
    round_f64, f64, "sse4.1", "roundsd {0:x}, {0:x}, {1}";
    scale_round_f32, f32, "avx512f", "vrndscaless {0:x}, {0:x}, {0:x}, {1}";
    scale_round_f64, f64, "avx512f", "vrndscalesd {0:x}, {0:x}, {0:x}, {1}";
    range_reduce_f32, f32, "avx512dq", "vreducess {0:x}, {0:x}, {0:x}, {1}";
    range_reduce_f64, f64, "avx512dq", "vreducesd {0:x}, {0:x}, {0:x}, {1}";
    mantissa_bits_f32, f32, "avx512f", "vgetmantss {0:x}, {0:x}, {0:x}, {1}";
    mantissa_bits_f64, f64, "avx512f", "vgetmantsd {0:x}, {0:x}, {0:x}, {1}";
}

macro_rules! transform_instruction {
    ($opcode:literal, $decorator:literal, $value:ident) => {
        // SAFETY: the enabled instruction only uses the declared register.
        unsafe {
            asm!(concat!($opcode, " {0:x}, {0:x}, {0:x}", $decorator),
                inout(xmm_reg) $value, options(nomem, nostack));
        }
    };
    ($opcode:literal, $decorator:literal, $value:ident, $immediate:ident) => {
        // SAFETY: the caller checked the immediate and the instruction only uses this register.
        unsafe {
            asm!(concat!($opcode, " {0:x}, {0:x}, {0:x}", $decorator, ", {1}"),
                inout(xmm_reg) $value, const $immediate, options(nomem, nostack));
        }
    };
}

macro_rules! sae_instructions {
    ($($name:ident $(<$immediate:ident>)?, $lane:ty, $feature:literal, $opcode:literal;)+) => {$(
        #[inline]
        #[target_feature(enable = $feature)]
        fn $name<$(const $immediate: i32,)? const SAE: i32>(mut value: $lane) -> $lane {
            rounding_instruction!(exceptions, SAE, transform_instruction, $opcode, value $(, $immediate)?);
            value
        }
    )+};
}

sae_instructions! {
    exponent_sae_f32, f32, "avx512f", "vgetexpss";
    exponent_sae_f64, f64, "avx512f", "vgetexpsd";
    scale_round_sae_f32<IMM>, f32, "avx512f", "vrndscaless";
    scale_round_sae_f64<IMM>, f64, "avx512f", "vrndscalesd";
    range_reduce_sae_f32<IMM>, f32, "avx512dq", "vreducess";
    range_reduce_sae_f64<IMM>, f64, "avx512dq", "vreducesd";
    mantissa_bits_sae_f32<IMM>, f32, "avx512f", "vgetmantss";
    mantissa_bits_sae_f64<IMM>, f64, "avx512f", "vgetmantsd";
}

macro_rules! transform_lanes {
    ($vec:ident, $count:literal, $op:ident $(, $($control:ident),+)?;
        $fallback:expr, $mask:expr, $value:expr) => {{
        let mut lanes = $fallback;
        for i in 0..$count {
            if ($mask >> i) & 1 != 0 {
                lanes[i] = $op $(::<$($control),+>)? ($value.0[i]);
            }
        }
        $vec(lanes)
    }};
}

macro_rules! packed_transforms {
    ($($vec:ident, $count:literal, $mask:ty, $feature:literal, $op:ident;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(value: $vec) -> $vec {
            transform_lanes!($vec, $count, $op; value.0, u64::MAX, value)
        }

        #[target_feature(enable = $feature)]
        pub fn $merge(source: $vec, mask: $mask, value: $vec) -> $vec {
            transform_lanes!($vec, $count, $op; source.0, mask, value)
        }

        #[target_feature(enable = $feature)]
        pub fn $zero(mask: $mask, value: $vec) -> $vec {
            transform_lanes!($vec, $count, $op; [0.0; $count], mask, value)
        }
    )+};
}

macro_rules! scalar_transforms {
    ($($vec:ident, $feature:literal, $op:ident; $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(mut a: $vec, b: $vec) -> $vec {
            a.0[0] = $op(b.0[0]);
            a
        }

        #[target_feature(enable = $feature)]
        pub fn $merge(source: $vec, mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            a.0[0] = if mask & 1 != 0 { $op(b.0[0]) } else { source.0[0] };
            a
        }

        #[target_feature(enable = $feature)]
        pub fn $zero(mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            a.0[0] = if mask & 1 != 0 { $op(b.0[0]) } else { 0.0 };
            a
        }
    )+};
}

macro_rules! packed_controlled_transforms {
    ($($vec:ident, $count:literal, $mask:ty, $feature:literal, $op:ident;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(1)]
        pub fn $plain<const CONTROL: i32>(value: $vec) -> $vec {
            const { assert!(CONTROL >= 0 && CONTROL < 256); }
            transform_lanes!($vec, $count, $op, CONTROL; value.0, u64::MAX, value)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3)]
        pub fn $merge<const CONTROL: i32>(source: $vec, mask: $mask, value: $vec) -> $vec {
            const { assert!(CONTROL >= 0 && CONTROL < 256); }
            transform_lanes!($vec, $count, $op, CONTROL; source.0, mask, value)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $zero<const CONTROL: i32>(mask: $mask, value: $vec) -> $vec {
            const { assert!(CONTROL >= 0 && CONTROL < 256); }
            transform_lanes!($vec, $count, $op, CONTROL; [0.0; $count], mask, value)
        }
    )+};
}

macro_rules! scalar_controlled_transforms {
    ($($vec:ident, $feature:literal, $op:ident; $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $plain<const CONTROL: i32>(mut a: $vec, b: $vec) -> $vec {
            const { assert!(CONTROL >= 0 && CONTROL < 256); }
            a.0[0] = $op::<CONTROL>(b.0[0]);
            a
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(4)]
        pub fn $merge<const CONTROL: i32>(source: $vec, mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            const { assert!(CONTROL >= 0 && CONTROL < 256); }
            a.0[0] = if mask & 1 != 0 { $op::<CONTROL>(b.0[0]) } else { source.0[0] };
            a
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3)]
        pub fn $zero<const CONTROL: i32>(mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            const { assert!(CONTROL >= 0 && CONTROL < 256); }
            a.0[0] = if mask & 1 != 0 { $op::<CONTROL>(b.0[0]) } else { 0.0 };
            a
        }
    )+};
}

macro_rules! legacy_packed_rounding {
    ($($vec:ident, $count:literal, $feature:literal, $op:ident;
        $round:ident, $floor:ident, $ceil:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(1)]
        pub fn $round<const CONTROL: i32>(value: $vec) -> $vec {
            const { assert!(CONTROL >= 0 && CONTROL < 16); }
            transform_lanes!($vec, $count, $op, CONTROL; value.0, u64::MAX, value)
        }

        #[target_feature(enable = $feature)]
        pub fn $floor(value: $vec) -> $vec { $round::<1>(value) }

        #[target_feature(enable = $feature)]
        pub fn $ceil(value: $vec) -> $vec { $round::<2>(value) }
    )+};
}

macro_rules! legacy_scalar_rounding {
    ($($vec:ident, $op:ident; $round:ident, $floor:ident, $ceil:ident;)+) => {$(
        #[target_feature(enable = "sse4.1")]
        #[rustc_legacy_const_generics(2)]
        pub fn $round<const CONTROL: i32>(mut a: $vec, b: $vec) -> $vec {
            const { assert!(CONTROL >= 0 && CONTROL < 16); }
            a.0[0] = $op::<CONTROL>(b.0[0]);
            a
        }

        #[target_feature(enable = "sse4.1")]
        pub fn $floor(a: $vec, b: $vec) -> $vec { $round::<1>(a, b) }

        #[target_feature(enable = "sse4.1")]
        pub fn $ceil(a: $vec, b: $vec) -> $vec { $round::<2>(a, b) }
    )+};
}

legacy_packed_rounding! {
    __m128, 4, "sse4.1", round_f32; _mm_round_ps, _mm_floor_ps, _mm_ceil_ps;
    __m128d, 2, "sse4.1", round_f64; _mm_round_pd, _mm_floor_pd, _mm_ceil_pd;
    __m256, 8, "avx", round_f32; _mm256_round_ps, _mm256_floor_ps, _mm256_ceil_ps;
    __m256d, 4, "avx", round_f64; _mm256_round_pd, _mm256_floor_pd, _mm256_ceil_pd;
}

legacy_scalar_rounding! {
    __m128, round_f32; _mm_round_ss, _mm_floor_ss, _mm_ceil_ss;
    __m128d, round_f64; _mm_round_sd, _mm_floor_sd, _mm_ceil_sd;
}

macro_rules! mantissa_operation {
    ($($name:ident $(<$sae:ident>)?, $lane:ty, $instruction:ident;)+) => {$(
        #[inline]
        #[target_feature(enable = "avx512f")]
        fn $name<const NORM: i32, const SIGN: i32 $(, const $sae: i32)?>(value: $lane) -> $lane {
            match (SIGN << 2) | NORM {
                0 => $instruction::<0 $(, $sae)?>(value),
                1 => $instruction::<1 $(, $sae)?>(value),
                2 => $instruction::<2 $(, $sae)?>(value),
                3 => $instruction::<3 $(, $sae)?>(value),
                4 => $instruction::<4 $(, $sae)?>(value),
                5 => $instruction::<5 $(, $sae)?>(value),
                6 => $instruction::<6 $(, $sae)?>(value),
                7 => $instruction::<7 $(, $sae)?>(value),
                8 => $instruction::<8 $(, $sae)?>(value),
                9 => $instruction::<9 $(, $sae)?>(value),
                10 => $instruction::<10 $(, $sae)?>(value),
                11 => $instruction::<11 $(, $sae)?>(value),
                12 => $instruction::<12 $(, $sae)?>(value),
                13 => $instruction::<13 $(, $sae)?>(value),
                14 => $instruction::<14 $(, $sae)?>(value),
                15 => $instruction::<15 $(, $sae)?>(value),
                _ => unreachable!(),
            }
        }
    )+};
}

mantissa_operation! {
    mantissa_f32, f32, mantissa_bits_f32;
    mantissa_f64, f64, mantissa_bits_f64;
    mantissa_sae_f32<SAE>, f32, mantissa_bits_sae_f32;
    mantissa_sae_f64<SAE>, f64, mantissa_bits_sae_f64;
}

macro_rules! check_mantissa_control {
    ($norm:ident, $sign:ident) => {
        const { assert!($norm >= 0 && $norm < 16 && $sign >= 0 && $sign < 4); }
    };
}

macro_rules! check_sae_transform {
    ($sae:ident) => { check_rounding!(exceptions, $sae); };
    (reduce, $imm:ident, $sae:ident) => {
        const { assert!($imm >= 0 && $imm < 256); }
        check_rounding!(exceptions, $sae);
    };
    (roundscale, $imm:ident, $sae:ident) => {
        const { assert!($imm >= 0 && $imm < 256 && matches!($sae, 4 | 8 | 12)); }
    };
    (mantissa, $norm:ident, $sign:ident, $sae:ident) => {
        check_mantissa_control!($norm, $sign);
        const { assert!(matches!($sae, 4 | 8 | 12)); }
    };
}

macro_rules! packed_sae_transforms {
    ($($vec:ident, $count:literal, $mask:ty, $feature:literal, $op:ident;
        [$($control:ident: $ty:ty),+] [$($check:tt)+];
        $plain:ident($($i:literal),+), $merge:ident($($j:literal),+), $zero:ident($($k:literal),+);)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($($i),+)]
        pub fn $plain<$(const $control: $ty),+>(value: $vec) -> $vec {
            check_sae_transform!($($check)+);
            transform_lanes!($vec, $count, $op, $($control),+; value.0, u64::MAX, value)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($($j),+)]
        pub fn $merge<$(const $control: $ty),+>(source: $vec, mask: $mask, value: $vec) -> $vec {
            check_sae_transform!($($check)+);
            transform_lanes!($vec, $count, $op, $($control),+; source.0, mask, value)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($($k),+)]
        pub fn $zero<$(const $control: $ty),+>(mask: $mask, value: $vec) -> $vec {
            check_sae_transform!($($check)+);
            transform_lanes!($vec, $count, $op, $($control),+; [0.0; $count], mask, value)
        }
    )+};
}

macro_rules! scalar_sae_transforms {
    ($($vec:ident, $feature:literal, $op:ident;
        [$($control:ident: $ty:ty),+] [$($check:tt)+];
        $plain:ident($($i:literal),+), $merge:ident($($j:literal),+), $zero:ident($($k:literal),+);)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($($i),+)]
        pub fn $plain<$(const $control: $ty),+>(mut a: $vec, b: $vec) -> $vec {
            check_sae_transform!($($check)+);
            a.0[0] = $op::<$($control),+>(b.0[0]);
            a
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($($j),+)]
        pub fn $merge<$(const $control: $ty),+>(source: $vec, mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            check_sae_transform!($($check)+);
            a.0[0] = if mask & 1 != 0 { $op::<$($control),+>(b.0[0]) } else { source.0[0] };
            a
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($($k),+)]
        pub fn $zero<$(const $control: $ty),+>(mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            check_sae_transform!($($check)+);
            a.0[0] = if mask & 1 != 0 { $op::<$($control),+>(b.0[0]) } else { 0.0 };
            a
        }
    )+};
}

packed_sae_transforms! {
    __m512, 16, __mmask16, "avx512f", exponent_sae_f32;
    [SAE: i32] [SAE];
    _mm512_getexp_round_ps(1), _mm512_mask_getexp_round_ps(3), _mm512_maskz_getexp_round_ps(2);
    __m512d, 8, __mmask8, "avx512f", exponent_sae_f64;
    [SAE: i32] [SAE];
    _mm512_getexp_round_pd(1), _mm512_mask_getexp_round_pd(3), _mm512_maskz_getexp_round_pd(2);
    __m512, 16, __mmask16, "avx512f", scale_round_sae_f32;
    [IMM: i32, SAE: i32] [roundscale, IMM, SAE];
    _mm512_roundscale_round_ps(1, 2), _mm512_mask_roundscale_round_ps(3, 4), _mm512_maskz_roundscale_round_ps(2, 3);
    __m512d, 8, __mmask8, "avx512f", scale_round_sae_f64;
    [IMM: i32, SAE: i32] [roundscale, IMM, SAE];
    _mm512_roundscale_round_pd(1, 2), _mm512_mask_roundscale_round_pd(3, 4), _mm512_maskz_roundscale_round_pd(2, 3);
    __m512, 16, __mmask16, "avx512dq", range_reduce_sae_f32;
    [IMM: i32, SAE: i32] [reduce, IMM, SAE];
    _mm512_reduce_round_ps(1, 2), _mm512_mask_reduce_round_ps(3, 4), _mm512_maskz_reduce_round_ps(2, 3);
    __m512d, 8, __mmask8, "avx512dq", range_reduce_sae_f64;
    [IMM: i32, SAE: i32] [reduce, IMM, SAE];
    _mm512_reduce_round_pd(1, 2), _mm512_mask_reduce_round_pd(3, 4), _mm512_maskz_reduce_round_pd(2, 3);
    __m512, 16, __mmask16, "avx512f", mantissa_sae_f32;
    [NORM: _MM_MANTISSA_NORM_ENUM, SIGN: _MM_MANTISSA_SIGN_ENUM, SAE: i32] [mantissa, NORM, SIGN, SAE];
    _mm512_getmant_round_ps(1, 2, 3), _mm512_mask_getmant_round_ps(3, 4, 5), _mm512_maskz_getmant_round_ps(2, 3, 4);
    __m512d, 8, __mmask8, "avx512f", mantissa_sae_f64;
    [NORM: _MM_MANTISSA_NORM_ENUM, SIGN: _MM_MANTISSA_SIGN_ENUM, SAE: i32] [mantissa, NORM, SIGN, SAE];
    _mm512_getmant_round_pd(1, 2, 3), _mm512_mask_getmant_round_pd(3, 4, 5), _mm512_maskz_getmant_round_pd(2, 3, 4);
}

scalar_sae_transforms! {
    __m128, "avx512f", exponent_sae_f32;
    [SAE: i32] [SAE];
    _mm_getexp_round_ss(2), _mm_mask_getexp_round_ss(4), _mm_maskz_getexp_round_ss(3);
    __m128d, "avx512f", exponent_sae_f64;
    [SAE: i32] [SAE];
    _mm_getexp_round_sd(2), _mm_mask_getexp_round_sd(4), _mm_maskz_getexp_round_sd(3);
    __m128, "avx512f", scale_round_sae_f32;
    [IMM: i32, SAE: i32] [roundscale, IMM, SAE];
    _mm_roundscale_round_ss(2, 3), _mm_mask_roundscale_round_ss(4, 5), _mm_maskz_roundscale_round_ss(3, 4);
    __m128d, "avx512f", scale_round_sae_f64;
    [IMM: i32, SAE: i32] [roundscale, IMM, SAE];
    _mm_roundscale_round_sd(2, 3), _mm_mask_roundscale_round_sd(4, 5), _mm_maskz_roundscale_round_sd(3, 4);
    __m128, "avx512dq", range_reduce_sae_f32;
    [IMM: i32, SAE: i32] [reduce, IMM, SAE];
    _mm_reduce_round_ss(2, 3), _mm_mask_reduce_round_ss(4, 5), _mm_maskz_reduce_round_ss(3, 4);
    __m128d, "avx512dq", range_reduce_sae_f64;
    [IMM: i32, SAE: i32] [reduce, IMM, SAE];
    _mm_reduce_round_sd(2, 3), _mm_mask_reduce_round_sd(4, 5), _mm_maskz_reduce_round_sd(3, 4);
    __m128, "avx512f", mantissa_sae_f32;
    [NORM: _MM_MANTISSA_NORM_ENUM, SIGN: _MM_MANTISSA_SIGN_ENUM, SAE: i32] [mantissa, NORM, SIGN, SAE];
    _mm_getmant_round_ss(2, 3, 4), _mm_mask_getmant_round_ss(4, 5, 6), _mm_maskz_getmant_round_ss(3, 4, 5);
    __m128d, "avx512f", mantissa_sae_f64;
    [NORM: _MM_MANTISSA_NORM_ENUM, SIGN: _MM_MANTISSA_SIGN_ENUM, SAE: i32] [mantissa, NORM, SIGN, SAE];
    _mm_getmant_round_sd(2, 3, 4), _mm_mask_getmant_round_sd(4, 5, 6), _mm_maskz_getmant_round_sd(3, 4, 5);
}

macro_rules! packed_mantissas {
    ($($vec:ident, $count:literal, $mask:ty, $feature:literal, $op:ident;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(1, 2)]
        pub fn $plain<const NORM: _MM_MANTISSA_NORM_ENUM, const SIGN: _MM_MANTISSA_SIGN_ENUM>(value: $vec) -> $vec {
            check_mantissa_control!(NORM, SIGN);
            transform_lanes!($vec, $count, $op, NORM, SIGN; value.0, u64::MAX, value)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3, 4)]
        pub fn $merge<const NORM: _MM_MANTISSA_NORM_ENUM, const SIGN: _MM_MANTISSA_SIGN_ENUM>(
            source: $vec, mask: $mask, value: $vec,
        ) -> $vec {
            check_mantissa_control!(NORM, SIGN);
            transform_lanes!($vec, $count, $op, NORM, SIGN; source.0, mask, value)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2, 3)]
        pub fn $zero<const NORM: _MM_MANTISSA_NORM_ENUM, const SIGN: _MM_MANTISSA_SIGN_ENUM>(
            mask: $mask, value: $vec,
        ) -> $vec {
            check_mantissa_control!(NORM, SIGN);
            transform_lanes!($vec, $count, $op, NORM, SIGN; [0.0; $count], mask, value)
        }
    )+};
}

macro_rules! scalar_mantissas {
    ($($vec:ident, $op:ident; $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(2, 3)]
        pub fn $plain<const NORM: _MM_MANTISSA_NORM_ENUM, const SIGN: _MM_MANTISSA_SIGN_ENUM>(mut a: $vec, b: $vec) -> $vec {
            check_mantissa_control!(NORM, SIGN);
            a.0[0] = $op::<NORM, SIGN>(b.0[0]);
            a
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4, 5)]
        pub fn $merge<const NORM: _MM_MANTISSA_NORM_ENUM, const SIGN: _MM_MANTISSA_SIGN_ENUM>(
            source: $vec, mask: __mmask8, mut a: $vec, b: $vec,
        ) -> $vec {
            check_mantissa_control!(NORM, SIGN);
            a.0[0] = if mask & 1 != 0 { $op::<NORM, SIGN>(b.0[0]) } else { source.0[0] };
            a
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(3, 4)]
        pub fn $zero<const NORM: _MM_MANTISSA_NORM_ENUM, const SIGN: _MM_MANTISSA_SIGN_ENUM>(
            mask: __mmask8, mut a: $vec, b: $vec,
        ) -> $vec {
            check_mantissa_control!(NORM, SIGN);
            a.0[0] = if mask & 1 != 0 { $op::<NORM, SIGN>(b.0[0]) } else { 0.0 };
            a
        }
    )+};
}

packed_transforms! {
    __m128, 4, __mmask8, "avx512f,avx512vl", exponent_f32;
    _mm_getexp_ps, _mm_mask_getexp_ps, _mm_maskz_getexp_ps;
    __m128, 4, __mmask8, "avx512f,avx512vl", reciprocal_f32;
    _mm_rcp14_ps, _mm_mask_rcp14_ps, _mm_maskz_rcp14_ps;
    __m128, 4, __mmask8, "avx512f,avx512vl", reciprocal_root_f32;
    _mm_rsqrt14_ps, _mm_mask_rsqrt14_ps, _mm_maskz_rsqrt14_ps;
    __m128d, 2, __mmask8, "avx512f,avx512vl", exponent_f64;
    _mm_getexp_pd, _mm_mask_getexp_pd, _mm_maskz_getexp_pd;
    __m128d, 2, __mmask8, "avx512f,avx512vl", reciprocal_f64;
    _mm_rcp14_pd, _mm_mask_rcp14_pd, _mm_maskz_rcp14_pd;
    __m128d, 2, __mmask8, "avx512f,avx512vl", reciprocal_root_f64;
    _mm_rsqrt14_pd, _mm_mask_rsqrt14_pd, _mm_maskz_rsqrt14_pd;
    __m256, 8, __mmask8, "avx512f,avx512vl", exponent_f32;
    _mm256_getexp_ps, _mm256_mask_getexp_ps, _mm256_maskz_getexp_ps;
    __m256, 8, __mmask8, "avx512f,avx512vl", reciprocal_f32;
    _mm256_rcp14_ps, _mm256_mask_rcp14_ps, _mm256_maskz_rcp14_ps;
    __m256, 8, __mmask8, "avx512f,avx512vl", reciprocal_root_f32;
    _mm256_rsqrt14_ps, _mm256_mask_rsqrt14_ps, _mm256_maskz_rsqrt14_ps;
    __m256d, 4, __mmask8, "avx512f,avx512vl", exponent_f64;
    _mm256_getexp_pd, _mm256_mask_getexp_pd, _mm256_maskz_getexp_pd;
    __m256d, 4, __mmask8, "avx512f,avx512vl", reciprocal_f64;
    _mm256_rcp14_pd, _mm256_mask_rcp14_pd, _mm256_maskz_rcp14_pd;
    __m256d, 4, __mmask8, "avx512f,avx512vl", reciprocal_root_f64;
    _mm256_rsqrt14_pd, _mm256_mask_rsqrt14_pd, _mm256_maskz_rsqrt14_pd;
    __m512, 16, __mmask16, "avx512f", exponent_f32;
    _mm512_getexp_ps, _mm512_mask_getexp_ps, _mm512_maskz_getexp_ps;
    __m512, 16, __mmask16, "avx512f", reciprocal_f32;
    _mm512_rcp14_ps, _mm512_mask_rcp14_ps, _mm512_maskz_rcp14_ps;
    __m512, 16, __mmask16, "avx512f", reciprocal_root_f32;
    _mm512_rsqrt14_ps, _mm512_mask_rsqrt14_ps, _mm512_maskz_rsqrt14_ps;
    __m512d, 8, __mmask8, "avx512f", exponent_f64;
    _mm512_getexp_pd, _mm512_mask_getexp_pd, _mm512_maskz_getexp_pd;
    __m512d, 8, __mmask8, "avx512f", reciprocal_f64;
    _mm512_rcp14_pd, _mm512_mask_rcp14_pd, _mm512_maskz_rcp14_pd;
    __m512d, 8, __mmask8, "avx512f", reciprocal_root_f64;
    _mm512_rsqrt14_pd, _mm512_mask_rsqrt14_pd, _mm512_maskz_rsqrt14_pd;
}

packed_mantissas! {
    __m128, 4, __mmask8, "avx512f,avx512vl", mantissa_f32;
    _mm_getmant_ps, _mm_mask_getmant_ps, _mm_maskz_getmant_ps;
    __m128d, 2, __mmask8, "avx512f,avx512vl", mantissa_f64;
    _mm_getmant_pd, _mm_mask_getmant_pd, _mm_maskz_getmant_pd;
    __m256, 8, __mmask8, "avx512f,avx512vl", mantissa_f32;
    _mm256_getmant_ps, _mm256_mask_getmant_ps, _mm256_maskz_getmant_ps;
    __m256d, 4, __mmask8, "avx512f,avx512vl", mantissa_f64;
    _mm256_getmant_pd, _mm256_mask_getmant_pd, _mm256_maskz_getmant_pd;
    __m512, 16, __mmask16, "avx512f", mantissa_f32;
    _mm512_getmant_ps, _mm512_mask_getmant_ps, _mm512_maskz_getmant_ps;
    __m512d, 8, __mmask8, "avx512f", mantissa_f64;
    _mm512_getmant_pd, _mm512_mask_getmant_pd, _mm512_maskz_getmant_pd;
}

packed_controlled_transforms! {
    __m128, 4, __mmask8, "avx512dq,avx512vl", range_reduce_f32;
    _mm_reduce_ps, _mm_mask_reduce_ps, _mm_maskz_reduce_ps;
    __m128, 4, __mmask8, "avx512f,avx512vl", scale_round_f32;
    _mm_roundscale_ps, _mm_mask_roundscale_ps, _mm_maskz_roundscale_ps;
    __m128d, 2, __mmask8, "avx512dq,avx512vl", range_reduce_f64;
    _mm_reduce_pd, _mm_mask_reduce_pd, _mm_maskz_reduce_pd;
    __m128d, 2, __mmask8, "avx512f,avx512vl", scale_round_f64;
    _mm_roundscale_pd, _mm_mask_roundscale_pd, _mm_maskz_roundscale_pd;
    __m256, 8, __mmask8, "avx512dq,avx512vl", range_reduce_f32;
    _mm256_reduce_ps, _mm256_mask_reduce_ps, _mm256_maskz_reduce_ps;
    __m256, 8, __mmask8, "avx512f,avx512vl", scale_round_f32;
    _mm256_roundscale_ps, _mm256_mask_roundscale_ps, _mm256_maskz_roundscale_ps;
    __m256d, 4, __mmask8, "avx512dq,avx512vl", range_reduce_f64;
    _mm256_reduce_pd, _mm256_mask_reduce_pd, _mm256_maskz_reduce_pd;
    __m256d, 4, __mmask8, "avx512f,avx512vl", scale_round_f64;
    _mm256_roundscale_pd, _mm256_mask_roundscale_pd, _mm256_maskz_roundscale_pd;
    __m512, 16, __mmask16, "avx512dq", range_reduce_f32;
    _mm512_reduce_ps, _mm512_mask_reduce_ps, _mm512_maskz_reduce_ps;
    __m512, 16, __mmask16, "avx512f", scale_round_f32;
    _mm512_roundscale_ps, _mm512_mask_roundscale_ps, _mm512_maskz_roundscale_ps;
    __m512d, 8, __mmask8, "avx512dq", range_reduce_f64;
    _mm512_reduce_pd, _mm512_mask_reduce_pd, _mm512_maskz_reduce_pd;
    __m512d, 8, __mmask8, "avx512f", scale_round_f64;
    _mm512_roundscale_pd, _mm512_mask_roundscale_pd, _mm512_maskz_roundscale_pd;
}

scalar_transforms! {
    __m128, "avx512f", exponent_f32;
    _mm_getexp_ss, _mm_mask_getexp_ss, _mm_maskz_getexp_ss;
    __m128, "avx512f", reciprocal_f32;
    _mm_rcp14_ss, _mm_mask_rcp14_ss, _mm_maskz_rcp14_ss;
    __m128, "avx512f", reciprocal_root_f32;
    _mm_rsqrt14_ss, _mm_mask_rsqrt14_ss, _mm_maskz_rsqrt14_ss;
    __m128d, "avx512f", exponent_f64;
    _mm_getexp_sd, _mm_mask_getexp_sd, _mm_maskz_getexp_sd;
    __m128d, "avx512f", reciprocal_f64;
    _mm_rcp14_sd, _mm_mask_rcp14_sd, _mm_maskz_rcp14_sd;
    __m128d, "avx512f", reciprocal_root_f64;
    _mm_rsqrt14_sd, _mm_mask_rsqrt14_sd, _mm_maskz_rsqrt14_sd;
}

scalar_mantissas! {
    __m128, mantissa_f32;
    _mm_getmant_ss, _mm_mask_getmant_ss, _mm_maskz_getmant_ss;
    __m128d, mantissa_f64;
    _mm_getmant_sd, _mm_mask_getmant_sd, _mm_maskz_getmant_sd;
}

scalar_controlled_transforms! {
    __m128, "avx512dq", range_reduce_f32;
    _mm_reduce_ss, _mm_mask_reduce_ss, _mm_maskz_reduce_ss;
    __m128, "avx512f", scale_round_f32;
    _mm_roundscale_ss, _mm_mask_roundscale_ss, _mm_maskz_roundscale_ss;
    __m128d, "avx512dq", range_reduce_f64;
    _mm_reduce_sd, _mm_mask_reduce_sd, _mm_maskz_reduce_sd;
    __m128d, "avx512f", scale_round_f64;
    _mm_roundscale_sd, _mm_mask_roundscale_sd, _mm_maskz_roundscale_sd;
}
