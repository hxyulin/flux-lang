//! Native binary16 comparison and class masks.
use super::{__m128h, __m256h, __m512h, __mmask8, __mmask16, __mmask32};
use super::super::{
    _CMP_EQ_OQ, _CMP_EQ_OS, _CMP_GE_OQ, _CMP_GE_OS, _CMP_GT_OQ, _CMP_GT_OS, _CMP_LE_OQ,
    _CMP_LE_OS, _CMP_LT_OQ, _CMP_LT_OS, _CMP_NEQ_UQ, _CMP_NEQ_US,
};
use crate::arch::asm;

macro_rules! half_mask_kernels {
    ($($name:ident, $vec:ident $width:tt, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        fn $name<const P1: i32, const P2: i32, const OPCODE: i32, const IMM: i32>(
            mask: u32, a: $vec, b: $vec,
        ) -> u32 {
            let result: u32;
            // SAFETY: the input pointers cover exactly this vector width.
            // The instruction reads and writes k1, whose value is restored afterwards.
            unsafe {
                asm!(
                    load_v0_from_rdi!($width),
                    load_v2_from_rsi!($width),
                    ".byte 0xc4, 0xe1, 0xfb, 0x93, 0xc1", // kmovq rax, k1
                    ".byte 0xc5, 0xfb, 0x92, 0xc9", // kmovd k1, ecx
                    ".byte 0x62, 0xf3, {p1}, {p2}, {opcode}, 0xca, {immediate}",
                    ".byte 0xc5, 0xfb, 0x93, 0xd1", // kmovd edx, k1
                    ".byte 0xc4, 0xe1, 0xfb, 0x92, 0xc8", // kmovq k1, rax
                    p1 = const P1, p2 = const P2, opcode = const OPCODE, immediate = const IMM,
                    in("rdi") &raw const a, in("rsi") &raw const b, in("ecx") mask, lateout("edx") result,
                    out("rax") _, out("xmm0") _, out("xmm2") _, options(readonly, nostack, preserves_flags),
                );
            }
            result
        }
    )+};
}

half_mask_kernels! {
    mask128, __m128h 128, "avx512fp16,avx512vl";
    mask256, __m256h 256, "avx512fp16,avx512vl";
    mask512, __m512h 512, "avx512fp16";
    scalar_mask, __m128h 128, "avx512fp16";
}

macro_rules! half_compare {
    ($($vec:ident, $mask:ty, $feature:literal, $kernel:ident, $p1:literal, $size:literal;
        $plain:ident, $merge:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $plain<const PREDICATE: i32>(a: $vec, b: $vec) -> $mask {
            $merge::<PREDICATE>(!0, a, b)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3)]
        pub fn $merge<const PREDICATE: i32>(mask: $mask, a: $vec, b: $vec) -> $mask {
            const { assert!(PREDICATE >= 0 && PREDICATE < 32); }
            $kernel::<$p1, $size, 0xc2, PREDICATE>(mask as u32, a, b) as $mask
        }
    )+};
}

half_compare! {
    __m128h, __mmask8, "avx512fp16,avx512vl", mask128, 0x7c, 0x09;
    _mm_cmp_ph_mask, _mm_mask_cmp_ph_mask;
    __m256h, __mmask16, "avx512fp16,avx512vl", mask256, 0x7c, 0x29;
    _mm256_cmp_ph_mask, _mm256_mask_cmp_ph_mask;
    __m512h, __mmask32, "avx512fp16", mask512, 0x7c, 0x49;
    _mm512_cmp_ph_mask, _mm512_mask_cmp_ph_mask;
    __m128h, __mmask8, "avx512fp16", scalar_mask, 0x7e, 0x09;
    _mm_cmp_sh_mask, _mm_mask_cmp_sh_mask;
}

macro_rules! half_compare_sae {
    ($($vec:ident, $mask:ty, $kernel:ident, $p1:literal, $size:literal; $plain:ident, $merge:ident;)+) => {$(
        #[target_feature(enable = "avx512fp16")]
        #[rustc_legacy_const_generics(2, 3)]
        pub fn $plain<const PREDICATE: i32, const SAE: i32>(a: $vec, b: $vec) -> $mask {
            $merge::<PREDICATE, SAE>(!0, a, b)
        }

        #[target_feature(enable = "avx512fp16")]
        #[rustc_legacy_const_generics(3, 4)]
        pub fn $merge<const PREDICATE: i32, const SAE: i32>(mask: $mask, a: $vec, b: $vec) -> $mask {
            const { assert!(PREDICATE >= 0 && PREDICATE < 32); }
            check_rounding!(exceptions, SAE);
            let result = if SAE == 8 {
                $kernel::<$p1, 0x19, 0xc2, PREDICATE>(mask as u32, a, b)
            } else {
                $kernel::<$p1, $size, 0xc2, PREDICATE>(mask as u32, a, b)
            };
            result as $mask
        }
    )+};
}

half_compare_sae! {
    __m128h, __mmask8, scalar_mask, 0x7e, 0x09; _mm_cmp_round_sh_mask, _mm_mask_cmp_round_sh_mask;
    __m512h, __mmask32, mask512, 0x7c, 0x49; _mm512_cmp_round_ph_mask, _mm512_mask_cmp_round_ph_mask;
}

macro_rules! half_classify {
    ($($vec:ident, $mask:ty, $feature:literal, $kernel:ident, $size:literal, $opcode:literal;
        $plain:ident, $merge:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(1)]
        pub fn $plain<const CLASS: i32>(a: $vec) -> $mask {
            $merge::<CLASS>(!0, a)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $merge<const CLASS: i32>(mask: $mask, a: $vec) -> $mask {
            const { assert!(CLASS >= 0 && CLASS < 256); }
            $kernel::<0x7c, $size, $opcode, CLASS>(mask as u32, a, a) as $mask
        }
    )+};
}

half_classify! {
    __m128h, __mmask8, "avx512fp16,avx512vl", mask128, 0x09, 0x66;
    _mm_fpclass_ph_mask, _mm_mask_fpclass_ph_mask;
    __m256h, __mmask16, "avx512fp16,avx512vl", mask256, 0x29, 0x66;
    _mm256_fpclass_ph_mask, _mm256_mask_fpclass_ph_mask;
    __m512h, __mmask32, "avx512fp16", mask512, 0x49, 0x66;
    _mm512_fpclass_ph_mask, _mm512_mask_fpclass_ph_mask;
    __m128h, __mmask8, "avx512fp16", scalar_mask, 0x09, 0x67;
    _mm_fpclass_sh_mask, _mm_mask_fpclass_sh_mask;
}

#[target_feature(enable = "avx512fp16")]
#[rustc_legacy_const_generics(2)]
pub fn _mm_comi_sh<const PREDICATE: i32>(a: __m128h, b: __m128h) -> i32 {
    _mm_cmp_sh_mask::<PREDICATE>(a, b) as i32
}

#[target_feature(enable = "avx512fp16")]
#[rustc_legacy_const_generics(2, 3)]
pub fn _mm_comi_round_sh<const PREDICATE: i32, const SAE: i32>(a: __m128h, b: __m128h) -> i32 {
    _mm_cmp_round_sh_mask::<PREDICATE, SAE>(a, b) as i32
}

macro_rules! named_half_comparisons {
    ($($name:ident, $predicate:ident;)+) => {$(
        #[target_feature(enable = "avx512fp16")]
        pub fn $name(a: __m128h, b: __m128h) -> i32 {
            _mm_comi_sh::<$predicate>(a, b)
        }
    )+};
}

named_half_comparisons! {
    _mm_comieq_sh, _CMP_EQ_OS;
    _mm_comige_sh, _CMP_GE_OS;
    _mm_comigt_sh, _CMP_GT_OS;
    _mm_comile_sh, _CMP_LE_OS;
    _mm_comilt_sh, _CMP_LT_OS;
    _mm_comineq_sh, _CMP_NEQ_US;
    _mm_ucomieq_sh, _CMP_EQ_OQ;
    _mm_ucomige_sh, _CMP_GE_OQ;
    _mm_ucomigt_sh, _CMP_GT_OQ;
    _mm_ucomile_sh, _CMP_LE_OQ;
    _mm_ucomilt_sh, _CMP_LT_OQ;
    _mm_ucomineq_sh, _CMP_NEQ_UQ;
}
