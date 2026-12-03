//! Packed and scalar floating-point arithmetic with explicit lane selection.
use super::{__m128, __m128d, __m256, __m256d, __m512, __m512d, __mmask8, __mmask16};
use crate::arch::asm;

macro_rules! scalar_binary_instructions {
    ($($name:ident, $lane:ty, $instruction:literal;)+) => {$(
        #[inline]
        fn $name(mut a: $lane, b: $lane) -> $lane {
            // SAFETY: these instructions are available on x86-64 and use only the declared registers.
            unsafe { asm!($instruction, inout(xmm_reg) a, in(xmm_reg) b, options(nomem, nostack)) };
            a
        }
    )+};
}

scalar_binary_instructions! {
    minimum_f32, f32, "minss {0:x}, {1:x}";
    maximum_f32, f32, "maxss {0:x}, {1:x}";
    minimum_f64, f64, "minsd {0:x}, {1:x}";
    maximum_f64, f64, "maxsd {0:x}, {1:x}";
}

macro_rules! eval_binary {
    ($function:ident; $a:expr, $b:expr) => { $function($a, $b) };
    ($op:tt; $a:expr, $b:expr) => { $a $op $b };
}

macro_rules! alternating_arithmetic {
    ($($name:ident, $vec:ident, $count:literal, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec, b: $vec) -> $vec {
            let mut result = a.0;
            for i in 0..$count {
                result[i] = if i & 1 == 0 { a.0[i] - b.0[i] } else { a.0[i] + b.0[i] };
            }
            $vec(result)
        }
    )+};
}

alternating_arithmetic! {
    _mm_addsub_ps, __m128, 4, "sse3";
    _mm_addsub_pd, __m128d, 2, "sse3";
    _mm256_addsub_ps, __m256, 8, "avx";
    _mm256_addsub_pd, __m256d, 4, "avx";
}

macro_rules! absolute_values {
    ($($vec:ident, $count:literal, $mask:ty; $plain:ident, $masked:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        pub fn $plain(value: $vec) -> $vec { $masked(value, !0, value) }

        #[target_feature(enable = "avx512f")]
        pub fn $masked(mut source: $vec, mask: $mask, value: $vec) -> $vec {
            for i in 0..$count {
                if (mask >> i) & 1 != 0 {
                    source.0[i] = value.0[i].abs();
                }
            }
            source
        }
    )+};
}

absolute_values! {
    __m512, 16, __mmask16; _mm512_abs_ps, _mm512_mask_abs_ps;
    __m512d, 8, __mmask8; _mm512_abs_pd, _mm512_mask_abs_pd;
}

macro_rules! float_reductions {
    ($($vec:ident, $lane:ty, $count:literal, $mask:ty;
        $operation:tt, $identity:expr; $plain:ident, $masked:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        pub fn $plain(mut value: $vec) -> $lane {
            // Pair the low and high halves at each width, as in the standard intrinsics.
            let mut half = $count / 2;
            while half != 0 {
                for i in 0..half {
                    value.0[i] = eval_binary!($operation; value.0[i], value.0[i + half]);
                }
                half /= 2;
            }
            value.0[0]
        }

        #[target_feature(enable = "avx512f")]
        pub fn $masked(mask: $mask, mut value: $vec) -> $lane {
            for i in 0..$count {
                if (mask >> i) & 1 == 0 {
                    value.0[i] = $identity;
                }
            }
            $plain(value)
        }
    )+};
}

float_reductions! {
    __m512, f32, 16, __mmask16;
    +, 0.0; _mm512_reduce_add_ps, _mm512_mask_reduce_add_ps;
    __m512, f32, 16, __mmask16;
    *, 1.0; _mm512_reduce_mul_ps, _mm512_mask_reduce_mul_ps;
    __m512, f32, 16, __mmask16;
    minimum_f32, f32::MAX; _mm512_reduce_min_ps, _mm512_mask_reduce_min_ps;
    __m512, f32, 16, __mmask16;
    maximum_f32, f32::MIN; _mm512_reduce_max_ps, _mm512_mask_reduce_max_ps;
    __m512d, f64, 8, __mmask8;
    +, 0.0; _mm512_reduce_add_pd, _mm512_mask_reduce_add_pd;
    __m512d, f64, 8, __mmask8;
    *, 1.0; _mm512_reduce_mul_pd, _mm512_mask_reduce_mul_pd;
    __m512d, f64, 8, __mmask8;
    minimum_f64, f64::MAX; _mm512_reduce_min_pd, _mm512_mask_reduce_min_pd;
    __m512d, f64, 8, __mmask8;
    maximum_f64, f64::MIN; _mm512_reduce_max_pd, _mm512_mask_reduce_max_pd;
}

macro_rules! narrow_dot_products {
    ($($name:ident, $vec:ident, $instruction:literal;)+) => {$(
        #[target_feature(enable = "sse4.1")]
        #[rustc_legacy_const_generics(2)]
        pub fn $name<const CONTROL: i32>(mut a: $vec, b: $vec) -> $vec {
            const { assert!(CONTROL >= 0 && CONTROL < 256); }
            // SAFETY: the instruction only uses the declared SSE registers and immediate.
            unsafe {
                asm!($instruction, inout(xmm_reg) a, in(xmm_reg) b, const CONTROL, options(nomem, nostack));
            }
            a
        }
    )+};
}

narrow_dot_products! {
    _mm_dp_ps, __m128, "dpps {0:x}, {1:x}, {2}";
    _mm_dp_pd, __m128d, "dppd {0:x}, {1:x}, {2}";
}

#[target_feature(enable = "avx")]
#[rustc_legacy_const_generics(2)]
pub fn _mm256_dp_ps<const CONTROL: i32>(a: __m256, b: __m256) -> __m256 {
    const { assert!(CONTROL >= 0 && CONTROL < 256); }
    let mut result = [0.0; 8];
    for start in [0usize, 4] {
        let x = __m128([a.0[start], a.0[start + 1], a.0[start + 2], a.0[start + 3]]);
        let y = __m128([b.0[start], b.0[start + 1], b.0[start + 2], b.0[start + 3]]);
        result[start..start + 4].copy_from_slice(&_mm_dp_ps::<CONTROL>(x, y).0);
    }
    __m256(result)
}

macro_rules! packed_arithmetic {
    (
        $vec:ident, $count:literal, $mask:ty, $feature:literal, $masked_feature:literal;
        $($op:tt, $name:ident, $merge:ident, $zero:ident;)+
    ) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec, b: $vec) -> $vec {
            let mut lanes = a.0;
            for i in 0..$count {
                lanes[i] = eval_binary!($op; a.0[i], b.0[i]);
            }
            $vec(lanes)
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $merge(source: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
            let mut lanes = source.0;
            for i in 0..$count {
                if (mask >> i) & 1 != 0 {
                    lanes[i] = eval_binary!($op; a.0[i], b.0[i]);
                }
            }
            $vec(lanes)
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $zero(mask: $mask, a: $vec, b: $vec) -> $vec {
            $merge($vec([0.0; $count]), mask, a, b)
        }
    )+};
}

packed_arithmetic! {
    __m128, 4, __mmask8, "sse", "avx512f,avx512vl";
    +, _mm_add_ps, _mm_mask_add_ps, _mm_maskz_add_ps;
    -, _mm_sub_ps, _mm_mask_sub_ps, _mm_maskz_sub_ps;
    *, _mm_mul_ps, _mm_mask_mul_ps, _mm_maskz_mul_ps;
    /, _mm_div_ps, _mm_mask_div_ps, _mm_maskz_div_ps;
    minimum_f32, _mm_min_ps, _mm_mask_min_ps, _mm_maskz_min_ps;
    maximum_f32, _mm_max_ps, _mm_mask_max_ps, _mm_maskz_max_ps;
}
packed_arithmetic! {
    __m128d, 2, __mmask8, "sse2", "avx512f,avx512vl";
    +, _mm_add_pd, _mm_mask_add_pd, _mm_maskz_add_pd;
    -, _mm_sub_pd, _mm_mask_sub_pd, _mm_maskz_sub_pd;
    *, _mm_mul_pd, _mm_mask_mul_pd, _mm_maskz_mul_pd;
    /, _mm_div_pd, _mm_mask_div_pd, _mm_maskz_div_pd;
    minimum_f64, _mm_min_pd, _mm_mask_min_pd, _mm_maskz_min_pd;
    maximum_f64, _mm_max_pd, _mm_mask_max_pd, _mm_maskz_max_pd;
}
packed_arithmetic! {
    __m256, 8, __mmask8, "avx", "avx512f,avx512vl";
    +, _mm256_add_ps, _mm256_mask_add_ps, _mm256_maskz_add_ps;
    -, _mm256_sub_ps, _mm256_mask_sub_ps, _mm256_maskz_sub_ps;
    *, _mm256_mul_ps, _mm256_mask_mul_ps, _mm256_maskz_mul_ps;
    /, _mm256_div_ps, _mm256_mask_div_ps, _mm256_maskz_div_ps;
    minimum_f32, _mm256_min_ps, _mm256_mask_min_ps, _mm256_maskz_min_ps;
    maximum_f32, _mm256_max_ps, _mm256_mask_max_ps, _mm256_maskz_max_ps;
}
packed_arithmetic! {
    __m256d, 4, __mmask8, "avx", "avx512f,avx512vl";
    +, _mm256_add_pd, _mm256_mask_add_pd, _mm256_maskz_add_pd;
    -, _mm256_sub_pd, _mm256_mask_sub_pd, _mm256_maskz_sub_pd;
    *, _mm256_mul_pd, _mm256_mask_mul_pd, _mm256_maskz_mul_pd;
    /, _mm256_div_pd, _mm256_mask_div_pd, _mm256_maskz_div_pd;
    minimum_f64, _mm256_min_pd, _mm256_mask_min_pd, _mm256_maskz_min_pd;
    maximum_f64, _mm256_max_pd, _mm256_mask_max_pd, _mm256_maskz_max_pd;
}
packed_arithmetic! {
    __m512, 16, __mmask16, "avx512f", "avx512f";
    +, _mm512_add_ps, _mm512_mask_add_ps, _mm512_maskz_add_ps;
    -, _mm512_sub_ps, _mm512_mask_sub_ps, _mm512_maskz_sub_ps;
    *, _mm512_mul_ps, _mm512_mask_mul_ps, _mm512_maskz_mul_ps;
    /, _mm512_div_ps, _mm512_mask_div_ps, _mm512_maskz_div_ps;
    minimum_f32, _mm512_min_ps, _mm512_mask_min_ps, _mm512_maskz_min_ps;
    maximum_f32, _mm512_max_ps, _mm512_mask_max_ps, _mm512_maskz_max_ps;
}
packed_arithmetic! {
    __m512d, 8, __mmask8, "avx512f", "avx512f";
    +, _mm512_add_pd, _mm512_mask_add_pd, _mm512_maskz_add_pd;
    -, _mm512_sub_pd, _mm512_mask_sub_pd, _mm512_maskz_sub_pd;
    *, _mm512_mul_pd, _mm512_mask_mul_pd, _mm512_maskz_mul_pd;
    /, _mm512_div_pd, _mm512_mask_div_pd, _mm512_maskz_div_pd;
    minimum_f64, _mm512_min_pd, _mm512_mask_min_pd, _mm512_maskz_min_pd;
    maximum_f64, _mm512_max_pd, _mm512_mask_max_pd, _mm512_maskz_max_pd;
}

macro_rules! scalar_arithmetic {
    (
        $vec:ident, $count:literal, $feature:literal;
        $($op:tt, $name:ident, $merge:ident, $zero:ident;)+
    ) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec, b: $vec) -> $vec {
            let mut lanes = a.0;
            lanes[0] = eval_binary!($op; a.0[0], b.0[0]);
            $vec(lanes)
        }

        #[target_feature(enable = "avx512f")]
        pub fn $merge(source: $vec, mask: __mmask8, a: $vec, b: $vec) -> $vec {
            let mut lanes = a.0;
            lanes[0] = if mask & 1 != 0 { eval_binary!($op; a.0[0], b.0[0]) } else { source.0[0] };
            $vec(lanes)
        }

        #[target_feature(enable = "avx512f")]
        pub fn $zero(mask: __mmask8, a: $vec, b: $vec) -> $vec {
            $merge($vec([0.0; $count]), mask, a, b)
        }
    )+};
}

scalar_arithmetic! {
    __m128, 4, "sse";
    +, _mm_add_ss, _mm_mask_add_ss, _mm_maskz_add_ss;
    -, _mm_sub_ss, _mm_mask_sub_ss, _mm_maskz_sub_ss;
    *, _mm_mul_ss, _mm_mask_mul_ss, _mm_maskz_mul_ss;
    /, _mm_div_ss, _mm_mask_div_ss, _mm_maskz_div_ss;
    minimum_f32, _mm_min_ss, _mm_mask_min_ss, _mm_maskz_min_ss;
    maximum_f32, _mm_max_ss, _mm_mask_max_ss, _mm_maskz_max_ss;
}
scalar_arithmetic! {
    __m128d, 2, "sse2";
    +, _mm_add_sd, _mm_mask_add_sd, _mm_maskz_add_sd;
    -, _mm_sub_sd, _mm_mask_sub_sd, _mm_maskz_sub_sd;
    *, _mm_mul_sd, _mm_mask_mul_sd, _mm_maskz_mul_sd;
    /, _mm_div_sd, _mm_mask_div_sd, _mm_maskz_div_sd;
    minimum_f64, _mm_min_sd, _mm_mask_min_sd, _mm_maskz_min_sd;
    maximum_f64, _mm_max_sd, _mm_mask_max_sd, _mm_maskz_max_sd;
}

#[inline]
fn sqrt_f32(mut value: f32) -> f32 {
    // SAFETY: SSE is available on x86-64 and the operand is a single float register.
    unsafe { asm!("sqrtss {0:x}, {0:x}", inout(xmm_reg) value, options(nomem, nostack)) };
    value
}

#[inline]
fn sqrt_f64(mut value: f64) -> f64 {
    // SAFETY: SSE2 is available on x86-64 and the operand is a single float register.
    unsafe { asm!("sqrtsd {0:x}, {0:x}", inout(xmm_reg) value, options(nomem, nostack)) };
    value
}

macro_rules! packed_sqrt {
    ($($vec:ident, $count:literal, $mask:ty, $op:ident, $feature:literal, $masked_feature:literal;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(value: $vec) -> $vec {
            let mut lanes = value.0;
            for lane in &mut lanes {
                *lane = $op(*lane);
            }
            $vec(lanes)
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $merge(source: $vec, mask: $mask, value: $vec) -> $vec {
            let mut lanes = source.0;
            for i in 0..$count {
                if (mask >> i) & 1 != 0 {
                    lanes[i] = $op(value.0[i]);
                }
            }
            $vec(lanes)
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $zero(mask: $mask, value: $vec) -> $vec {
            $merge($vec([0.0; $count]), mask, value)
        }
    )+};
}

packed_sqrt! {
    __m128, 4, __mmask8, sqrt_f32, "sse", "avx512f,avx512vl";
    _mm_sqrt_ps, _mm_mask_sqrt_ps, _mm_maskz_sqrt_ps;
    __m128d, 2, __mmask8, sqrt_f64, "sse2", "avx512f,avx512vl";
    _mm_sqrt_pd, _mm_mask_sqrt_pd, _mm_maskz_sqrt_pd;
    __m256, 8, __mmask8, sqrt_f32, "avx", "avx512f,avx512vl";
    _mm256_sqrt_ps, _mm256_mask_sqrt_ps, _mm256_maskz_sqrt_ps;
    __m256d, 4, __mmask8, sqrt_f64, "avx", "avx512f,avx512vl";
    _mm256_sqrt_pd, _mm256_mask_sqrt_pd, _mm256_maskz_sqrt_pd;
    __m512, 16, __mmask16, sqrt_f32, "avx512f", "avx512f";
    _mm512_sqrt_ps, _mm512_mask_sqrt_ps, _mm512_maskz_sqrt_ps;
    __m512d, 8, __mmask8, sqrt_f64, "avx512f", "avx512f";
    _mm512_sqrt_pd, _mm512_mask_sqrt_pd, _mm512_maskz_sqrt_pd;
}

#[target_feature(enable = "sse")]
pub fn _mm_sqrt_ss(mut value: __m128) -> __m128 {
    value.0[0] = sqrt_f32(value.0[0]);
    value
}

#[target_feature(enable = "sse2")]
pub fn _mm_sqrt_sd(mut a: __m128d, b: __m128d) -> __m128d {
    a.0[0] = sqrt_f64(b.0[0]);
    a
}

macro_rules! masked_scalar_sqrt {
    ($($vec:ident, $count:literal, $op:ident; $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        pub fn $merge(source: $vec, mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            a.0[0] = if mask & 1 != 0 { $op(b.0[0]) } else { source.0[0] };
            a
        }

        #[target_feature(enable = "avx512f")]
        pub fn $zero(mask: __mmask8, a: $vec, b: $vec) -> $vec {
            $merge($vec([0.0; $count]), mask, a, b)
        }
    )+};
}

masked_scalar_sqrt! {
    __m128, 4, sqrt_f32; _mm_mask_sqrt_ss, _mm_maskz_sqrt_ss;
    __m128d, 2, sqrt_f64; _mm_mask_sqrt_sd, _mm_maskz_sqrt_sd;
}

macro_rules! approximate_reciprocals {
    ($($scalar:ident, $scalar_inst:literal;
        $packed:ident, $packed_inst:literal; $wide:ident;)+) => {$(
        #[target_feature(enable = "sse")]
        pub fn $scalar(mut value: __m128) -> __m128 {
            // SAFETY: SSE is available and the instruction uses only the declared vector register.
            unsafe { asm!($scalar_inst, inout(xmm_reg) value, options(nomem, nostack)) };
            value
        }

        #[target_feature(enable = "sse")]
        pub fn $packed(mut value: __m128) -> __m128 {
            // SAFETY: SSE is available and the instruction uses only the declared vector register.
            unsafe { asm!($packed_inst, inout(xmm_reg) value, options(nomem, nostack)) };
            value
        }

        #[target_feature(enable = "avx")]
        pub fn $wide(value: __m256) -> __m256 {
            let lanes = value.0;
            let low = $packed(__m128([lanes[0], lanes[1], lanes[2], lanes[3]])).0;
            let high = $packed(__m128([lanes[4], lanes[5], lanes[6], lanes[7]])).0;
            __m256([low[0], low[1], low[2], low[3], high[0], high[1], high[2], high[3]])
        }
    )+};
}

approximate_reciprocals! {
    _mm_rcp_ss, "rcpss {0:x}, {0:x}";
    _mm_rcp_ps, "rcpps {0:x}, {0:x}"; _mm256_rcp_ps;
    _mm_rsqrt_ss, "rsqrtss {0:x}, {0:x}";
    _mm_rsqrt_ps, "rsqrtps {0:x}, {0:x}"; _mm256_rsqrt_ps;
}
