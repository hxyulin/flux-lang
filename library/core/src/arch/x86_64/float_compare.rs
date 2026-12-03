//! Ordered and unordered floating-point comparisons.
use super::{__m128, __m128d, __m256, __m256d, __m512, __m512d, __mmask8, __mmask16};
use crate::arch::asm;

macro_rules! compare_lanes {
    ($($name:ident, $lane:ty, $feature:literal, $instruction:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        #[inline]
        fn $name<const PREDICATE: i32>(mut a: $lane, b: $lane) -> $lane {
            // SAFETY: the target feature enables the compare, and the template uses only
            // the declared registers and the checked immediate.
            unsafe {
                asm!($instruction, inout(xmm_reg) a, in(xmm_reg) b, const PREDICATE,
                    options(nomem, nostack));
            }
            a
        }
    )+};
}

compare_lanes! {
    legacy_f32, f32, "sse", "cmpss {0:x}, {1:x}, {2}";
    legacy_f64, f64, "sse2", "cmpsd {0:x}, {1:x}, {2}";
    avx_f32, f32, "avx", "vcmpss {0:x}, {0:x}, {1:x}, {2}";
    avx_f64, f64, "avx", "vcmpsd {0:x}, {0:x}, {1:x}, {2}";
}

macro_rules! legacy_comparisons {
    ($vec:ident, $active:literal, $compare:ident, $feature:literal;
        $($name:ident, $predicate:literal, $swap:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(mut a: $vec, b: $vec) -> $vec {
            for i in 0..$active {
                let (left, right) = if $swap { (b.0[i], a.0[i]) } else { (a.0[i], b.0[i]) };
                a.0[i] = $compare::<$predicate>(left, right);
            }
            a
        }
    )+};
}

macro_rules! avx_comparisons {
    ($($name:ident, $vec:ident, $active:literal, $compare:ident;)+) => {$(
        #[target_feature(enable = "avx")]
        #[rustc_legacy_const_generics(2)]
        pub fn $name<const PREDICATE: i32>(mut a: $vec, b: $vec) -> $vec {
            const { assert!(PREDICATE >= 0 && PREDICATE < 32); }
            for i in 0..$active {
                a.0[i] = $compare::<PREDICATE>(a.0[i], b.0[i]);
            }
            a
        }
    )+};
}

macro_rules! mask_comparisons {
    ($($vec:ident, $active:literal, $mask:ty, $compare:ident, $feature:literal;
        $plain:ident, $masked:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $plain<const PREDICATE: i32>(a: $vec, b: $vec) -> $mask {
            $masked::<PREDICATE>(!0, a, b)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3)]
        pub fn $masked<const PREDICATE: i32>(mask: $mask, a: $vec, b: $vec) -> $mask {
            const { assert!(PREDICATE >= 0 && PREDICATE < 32); }
            let mut result: $mask = 0;
            for i in 0..$active {
                if (mask >> i) & 1 != 0 {
                    let compared = $compare::<PREDICATE>(a.0[i], b.0[i]);
                    result |= ((compared.to_bits() != 0) as $mask) << i;
                }
            }
            result
        }
    )+};
}

macro_rules! named_masks {
    ($vec:ident, $mask:ty, $compare:ident, $compare_masked:ident;
        $($name:ident, $masked:ident, $predicate:literal;)+) => {$(
        #[target_feature(enable = "avx512f")]
        pub fn $name(a: $vec, b: $vec) -> $mask {
            $compare::<$predicate>(a, b)
        }

        #[target_feature(enable = "avx512f")]
        pub fn $masked(mask: $mask, a: $vec, b: $vec) -> $mask {
            $compare_masked::<$predicate>(mask, a, b)
        }
    )+};
}

legacy_comparisons! {
    __m128, 1, legacy_f32, "sse";
    _mm_cmpeq_ss, 0, false;
    _mm_cmpge_ss, 2, true;
    _mm_cmpgt_ss, 1, true;
    _mm_cmple_ss, 2, false;
    _mm_cmplt_ss, 1, false;
    _mm_cmpneq_ss, 4, false;
    _mm_cmpnge_ss, 6, true;
    _mm_cmpngt_ss, 5, true;
    _mm_cmpnle_ss, 6, false;
    _mm_cmpnlt_ss, 5, false;
    _mm_cmpord_ss, 7, false;
    _mm_cmpunord_ss, 3, false;
}

legacy_comparisons! {
    __m128, 4, legacy_f32, "sse";
    _mm_cmpeq_ps, 0, false;
    _mm_cmpge_ps, 2, true;
    _mm_cmpgt_ps, 1, true;
    _mm_cmple_ps, 2, false;
    _mm_cmplt_ps, 1, false;
    _mm_cmpneq_ps, 4, false;
    _mm_cmpnge_ps, 6, true;
    _mm_cmpngt_ps, 5, true;
    _mm_cmpnle_ps, 6, false;
    _mm_cmpnlt_ps, 5, false;
    _mm_cmpord_ps, 7, false;
    _mm_cmpunord_ps, 3, false;
}

legacy_comparisons! {
    __m128d, 1, legacy_f64, "sse2";
    _mm_cmpeq_sd, 0, false;
    _mm_cmpge_sd, 2, true;
    _mm_cmpgt_sd, 1, true;
    _mm_cmple_sd, 2, false;
    _mm_cmplt_sd, 1, false;
    _mm_cmpneq_sd, 4, false;
    _mm_cmpnge_sd, 6, true;
    _mm_cmpngt_sd, 5, true;
    _mm_cmpnle_sd, 6, false;
    _mm_cmpnlt_sd, 5, false;
    _mm_cmpord_sd, 7, false;
    _mm_cmpunord_sd, 3, false;
}

legacy_comparisons! {
    __m128d, 2, legacy_f64, "sse2";
    _mm_cmpeq_pd, 0, false;
    _mm_cmpge_pd, 2, true;
    _mm_cmpgt_pd, 1, true;
    _mm_cmple_pd, 2, false;
    _mm_cmplt_pd, 1, false;
    _mm_cmpneq_pd, 4, false;
    _mm_cmpnge_pd, 6, true;
    _mm_cmpngt_pd, 5, true;
    _mm_cmpnle_pd, 6, false;
    _mm_cmpnlt_pd, 5, false;
    _mm_cmpord_pd, 7, false;
    _mm_cmpunord_pd, 3, false;
}

avx_comparisons! {
    _mm256_cmp_pd, __m256d, 4, avx_f64;
    _mm256_cmp_ps, __m256, 8, avx_f32;
    _mm_cmp_pd, __m128d, 2, avx_f64;
    _mm_cmp_ps, __m128, 4, avx_f32;
    _mm_cmp_sd, __m128d, 1, avx_f64;
    _mm_cmp_ss, __m128, 1, avx_f32;
}

mask_comparisons! {
    __m128, 1, __mmask8, avx_f32, "avx512f";
    _mm_cmp_ss_mask, _mm_mask_cmp_ss_mask;
    __m128, 4, __mmask8, avx_f32, "avx512f,avx512vl";
    _mm_cmp_ps_mask, _mm_mask_cmp_ps_mask;
    __m128d, 1, __mmask8, avx_f64, "avx512f";
    _mm_cmp_sd_mask, _mm_mask_cmp_sd_mask;
    __m128d, 2, __mmask8, avx_f64, "avx512f,avx512vl";
    _mm_cmp_pd_mask, _mm_mask_cmp_pd_mask;
    __m256, 8, __mmask8, avx_f32, "avx512f,avx512vl";
    _mm256_cmp_ps_mask, _mm256_mask_cmp_ps_mask;
    __m256d, 4, __mmask8, avx_f64, "avx512f,avx512vl";
    _mm256_cmp_pd_mask, _mm256_mask_cmp_pd_mask;
    __m512, 16, __mmask16, avx_f32, "avx512f";
    _mm512_cmp_ps_mask, _mm512_mask_cmp_ps_mask;
    __m512d, 8, __mmask8, avx_f64, "avx512f";
    _mm512_cmp_pd_mask, _mm512_mask_cmp_pd_mask;
}

named_masks! {
    __m512, __mmask16, _mm512_cmp_ps_mask, _mm512_mask_cmp_ps_mask;
    _mm512_cmpeq_ps_mask, _mm512_mask_cmpeq_ps_mask, 0;
    _mm512_cmplt_ps_mask, _mm512_mask_cmplt_ps_mask, 1;
    _mm512_cmple_ps_mask, _mm512_mask_cmple_ps_mask, 2;
    _mm512_cmpunord_ps_mask, _mm512_mask_cmpunord_ps_mask, 3;
    _mm512_cmpneq_ps_mask, _mm512_mask_cmpneq_ps_mask, 4;
    _mm512_cmpnlt_ps_mask, _mm512_mask_cmpnlt_ps_mask, 5;
    _mm512_cmpnle_ps_mask, _mm512_mask_cmpnle_ps_mask, 6;
    _mm512_cmpord_ps_mask, _mm512_mask_cmpord_ps_mask, 7;
}

named_masks! {
    __m512d, __mmask8, _mm512_cmp_pd_mask, _mm512_mask_cmp_pd_mask;
    _mm512_cmpeq_pd_mask, _mm512_mask_cmpeq_pd_mask, 0;
    _mm512_cmplt_pd_mask, _mm512_mask_cmplt_pd_mask, 1;
    _mm512_cmple_pd_mask, _mm512_mask_cmple_pd_mask, 2;
    _mm512_cmpunord_pd_mask, _mm512_mask_cmpunord_pd_mask, 3;
    _mm512_cmpneq_pd_mask, _mm512_mask_cmpneq_pd_mask, 4;
    _mm512_cmpnlt_pd_mask, _mm512_mask_cmpnlt_pd_mask, 5;
    _mm512_cmpnle_pd_mask, _mm512_mask_cmpnle_pd_mask, 6;
    _mm512_cmpord_pd_mask, _mm512_mask_cmpord_pd_mask, 7;
}

enum Relation {
    Less,
    Equal,
    Greater,
    Unordered,
}

impl Relation {
    fn from_flags(parity: u8, carry: u8, zero: u8) -> Self {
        if parity != 0 {
            Self::Unordered
        } else if carry != 0 {
            Self::Less
        } else if zero != 0 {
            Self::Equal
        } else {
            Self::Greater
        }
    }

    fn test(self, predicate: i32) -> bool {
        let less = matches!(self, Self::Less);
        let equal = matches!(self, Self::Equal);
        let greater = matches!(self, Self::Greater);
        let unordered = matches!(self, Self::Unordered);
        // The upper predicate bit changes signaling and leaves the truth table intact.
        match predicate & 15 {
            0 => equal,
            1 => less,
            2 => less || equal,
            3 => unordered,
            4 => !equal,
            5 => !less,
            6 => !less && !equal,
            7 => !unordered,
            8 => unordered || equal,
            9 => unordered || less,
            10 => unordered || less || equal,
            11 => false,
            12 => less || greater,
            13 => greater || equal,
            14 => greater,
            _ => true,
        }
    }
}

macro_rules! flag_comparisons {
    ($($name:ident, $lane:ty, $feature:literal, $instruction:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        fn $name(a: $lane, b: $lane) -> Relation {
            let (parity, carry, zero);
            // SAFETY: the compare uses the declared vector registers. SETcc reads its flags.
            unsafe {
                asm!(
                    $instruction, "setp {p}", "setb {c}", "sete {z}",
                    a = in(xmm_reg) a, b = in(xmm_reg) b,
                    p = lateout(reg_byte) parity, c = lateout(reg_byte) carry, z = lateout(reg_byte) zero,
                    options(nomem, nostack),
                );
            }
            Relation::from_flags(parity, carry, zero)
        }
    )+};
}

flag_comparisons! {
    signaling32, f32, "sse", "comiss {a:x}, {b:x}";
    quiet32, f32, "sse", "ucomiss {a:x}, {b:x}";
    signaling64, f64, "sse2", "comisd {a:x}, {b:x}";
    quiet64, f64, "sse2", "ucomisd {a:x}, {b:x}";
}

macro_rules! suppressed_flag_comparisons {
    ($($name:ident, $lane:ty, $encoding:literal;)+) => {$(
        #[target_feature(enable = "avx512f")]
        fn $name(a: $lane, b: $lane) -> Relation {
            let (parity, carry, zero);
            // SAFETY: the AVX-512 instruction compares XMM0 and XMM1 with SAE.
            unsafe {
                asm!(
                    $encoding, "setp {p}", "setb {c}", "sete {z}",
                    p = lateout(reg_byte) parity, c = lateout(reg_byte) carry, z = lateout(reg_byte) zero,
                    in("xmm0") a, in("xmm1") b, options(nomem, nostack),
                );
            }
            Relation::from_flags(parity, carry, zero)
        }
    )+};
}

suppressed_flag_comparisons! {
    suppressed32, f32, ".byte 0x62, 0xf1, 0x7c, 0x18, 0x2f, 0xc1"; // vcomiss xmm0, xmm1, {sae}
    suppressed64, f64, ".byte 0x62, 0xf1, 0xfd, 0x18, 0x2f, 0xc1"; // vcomisd xmm0, xmm1, {sae}
}

macro_rules! named_flag_comparisons {
    ($vec:ty, $feature:literal, $compare:ident;
        $($name:ident, $predicate:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec, b: $vec) -> i32 {
            $compare(a.0[0], b.0[0]).test($predicate) as i32
        }
    )+};
}

named_flag_comparisons! {
    __m128, "sse", signaling32;
    _mm_comieq_ss, 0; _mm_comilt_ss, 1; _mm_comile_ss, 2;
    _mm_comineq_ss, 4; _mm_comige_ss, 13; _mm_comigt_ss, 14;
}
named_flag_comparisons! {
    __m128, "sse", quiet32;
    _mm_ucomieq_ss, 0; _mm_ucomilt_ss, 1; _mm_ucomile_ss, 2;
    _mm_ucomineq_ss, 4; _mm_ucomige_ss, 13; _mm_ucomigt_ss, 14;
}
named_flag_comparisons! {
    __m128d, "sse2", signaling64;
    _mm_comieq_sd, 0; _mm_comilt_sd, 1; _mm_comile_sd, 2;
    _mm_comineq_sd, 4; _mm_comige_sd, 13; _mm_comigt_sd, 14;
}
named_flag_comparisons! {
    __m128d, "sse2", quiet64;
    _mm_ucomieq_sd, 0; _mm_ucomilt_sd, 1; _mm_ucomile_sd, 2;
    _mm_ucomineq_sd, 4; _mm_ucomige_sd, 13; _mm_ucomigt_sd, 14;
}

macro_rules! suppressible_float_masks {
    ($($vec:ty, $active:literal, $mask:ty, $ordinary:ident, $suppressed:ident;
        $plain:ident, $masked:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(2, 3)]
        pub fn $plain<const PREDICATE: i32, const SAE: i32>(a: $vec, b: $vec) -> $mask {
            $masked::<PREDICATE, SAE>(!0, a, b)
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(3, 4)]
        pub fn $masked<const PREDICATE: i32, const SAE: i32>(mask: $mask, a: $vec, b: $vec) -> $mask {
            const { assert!(PREDICATE >= 0 && PREDICATE < 32 && matches!(SAE, 4 | 8 | 12)); }
            let mut result: $mask = 0;
            for i in 0..$active {
                if (mask >> i) & 1 != 0 {
                    let comparison = if SAE & 8 != 0 {
                        $suppressed(a.0[i], b.0[i]).test(PREDICATE)
                    } else {
                        $ordinary::<PREDICATE>(a.0[i], b.0[i]).to_bits() != 0
                    };
                    result |= (comparison as $mask) << i;
                }
            }
            result
        }
    )+};
}

suppressible_float_masks! {
    __m128, 1, __mmask8, avx_f32, suppressed32; _mm_cmp_round_ss_mask, _mm_mask_cmp_round_ss_mask;
    __m128d, 1, __mmask8, avx_f64, suppressed64; _mm_cmp_round_sd_mask, _mm_mask_cmp_round_sd_mask;
    __m512, 16, __mmask16, avx_f32, suppressed32; _mm512_cmp_round_ps_mask, _mm512_mask_cmp_round_ps_mask;
    __m512d, 8, __mmask8, avx_f64, suppressed64; _mm512_cmp_round_pd_mask, _mm512_mask_cmp_round_pd_mask;
}

#[target_feature(enable = "avx512f")]
#[rustc_legacy_const_generics(2, 3)]
pub fn _mm_comi_round_ss<const PREDICATE: i32, const SAE: i32>(a: __m128, b: __m128) -> i32 {
    _mm_cmp_round_ss_mask::<PREDICATE, SAE>(a, b) as i32
}

#[target_feature(enable = "avx512f")]
#[rustc_legacy_const_generics(2, 3)]
pub fn _mm_comi_round_sd<const PREDICATE: i32, const SAE: i32>(a: __m128d, b: __m128d) -> i32 {
    _mm_cmp_round_sd_mask::<PREDICATE, SAE>(a, b) as i32
}

// VFPCLASS treats a negative subnormal as both denormal and negative finite.
// MXCSR.DAZ makes either sign of subnormal take its corresponding zero class.
fn classify(bits: u64, sign: u64, infinity: u64, min_normal: u64, daz: bool) -> i32 {
    let negative = bits & sign != 0;
    let magnitude = bits & (sign - 1);
    if magnitude > infinity {
        if magnitude & (min_normal >> 1) != 0 { 1 } else { 0x80 }
    } else if magnitude == infinity {
        if negative { 0x10 } else { 8 }
    } else if magnitude == 0 || (daz && magnitude < min_normal) {
        if negative { 4 } else { 2 }
    } else {
        let sign_class = if negative { 0x40 } else { 0 };
        let subnormal = if magnitude < min_normal { 0x20 } else { 0 };
        sign_class | subnormal
    }
}

macro_rules! class_masks {
    ($($vec:ty, $active:literal, $mask:ty, $feature:literal, $sign:literal, $inf:literal, $normal:literal;
        $plain:ident, $masked:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(1)]
        pub fn $plain<const CONTROL: i32>(value: $vec) -> $mask { $masked::<CONTROL>(!0, value) }

        #[allow(deprecated)]
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $masked<const CONTROL: i32>(mask: $mask, value: $vec) -> $mask {
            const { assert!(CONTROL >= 0 && CONTROL < 256); }
            // SAFETY: SSE is present, and reading MXCSR leaves the flags unchanged.
            let daz = unsafe { super::_mm_getcsr() } & 0x40 != 0;
            let mut result: $mask = 0;
            for i in 0..$active {
                if (mask >> i) & 1 != 0 {
                    let classes = classify(value.0[i].to_bits() as u64, $sign, $inf, $normal, daz);
                    result |= ((classes & CONTROL != 0) as $mask) << i;
                }
            }
            result
        }
    )+};
}

class_masks! {
    __m128, 1, __mmask8, "avx512dq", 0x8000_0000, 0x7f80_0000, 0x0080_0000;
    _mm_fpclass_ss_mask, _mm_mask_fpclass_ss_mask;
    __m128d, 1, __mmask8, "avx512dq", 0x8000_0000_0000_0000, 0x7ff0_0000_0000_0000, 0x0010_0000_0000_0000;
    _mm_fpclass_sd_mask, _mm_mask_fpclass_sd_mask;
    __m128, 4, __mmask8, "avx512dq,avx512vl", 0x8000_0000, 0x7f80_0000, 0x0080_0000;
    _mm_fpclass_ps_mask, _mm_mask_fpclass_ps_mask;
    __m128d, 2, __mmask8, "avx512dq,avx512vl", 0x8000_0000_0000_0000, 0x7ff0_0000_0000_0000, 0x0010_0000_0000_0000;
    _mm_fpclass_pd_mask, _mm_mask_fpclass_pd_mask;
    __m256, 8, __mmask8, "avx512dq,avx512vl", 0x8000_0000, 0x7f80_0000, 0x0080_0000;
    _mm256_fpclass_ps_mask, _mm256_mask_fpclass_ps_mask;
    __m256d, 4, __mmask8, "avx512dq,avx512vl", 0x8000_0000_0000_0000, 0x7ff0_0000_0000_0000, 0x0010_0000_0000_0000;
    _mm256_fpclass_pd_mask, _mm256_mask_fpclass_pd_mask;
    __m512, 16, __mmask16, "avx512dq", 0x8000_0000, 0x7f80_0000, 0x0080_0000;
    _mm512_fpclass_ps_mask, _mm512_mask_fpclass_ps_mask;
    __m512d, 8, __mmask8, "avx512dq", 0x8000_0000_0000_0000, 0x7ff0_0000_0000_0000, 0x0010_0000_0000_0000;
    _mm512_fpclass_pd_mask, _mm512_mask_fpclass_pd_mask;
}
