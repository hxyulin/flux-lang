//! Range selection and floating-point fixups using MXCSR and instruction controls.
use super::{
    __m128, __m128d, __m128i, __m256, __m256d, __m256i, __m512, __m512d, __m512i,
    __mmask8, __mmask16,
};
use crate::{arch::asm, mem::transmute};

macro_rules! range_asm {
    ($op:literal, $decorator:literal, $a:ident, $b:ident, $imm:ident) => {
        // SAFETY: the target feature and immediate support this register-only instruction.
        unsafe {
            asm!(concat!($op, " {0:x}, {0:x}, {1:x}", $decorator, ", {2}"),
                inout(xmm_reg) $a, in(xmm_reg) $b, const $imm, options(nomem, nostack));
        }
    };
}

macro_rules! fixup_asm {
    ($op:literal, $decorator:literal, $a:ident, $b:ident, $table:ident, $imm:ident) => {
        // SAFETY: the target feature and immediate support this register-only instruction.
        unsafe {
            asm!(concat!($op, " {0:x}, {1:x}, {2:x}", $decorator, ", {3}"),
                inout(xmm_reg) $a, in(xmm_reg) $b, in(xmm_reg) $table, const $imm,
                options(nomem, nostack));
        }
    };
}

macro_rules! range_lanes {
    ($($name:ident, $lane:ty, $opcode:literal;)+) => {$(
        #[inline]
        #[target_feature(enable = "avx512dq")]
        fn $name<const IMM: i32, const SAE: i32>(mut a: $lane, b: $lane) -> $lane {
            rounding_instruction!(exceptions, SAE, range_asm, $opcode, a, b, IMM);
            a
        }
    )+};
}

macro_rules! fixup_lanes {
    ($($name:ident, $lane:ident, $bits:ty, $opcode:literal;)+) => {$(
        #[inline]
        #[target_feature(enable = "avx512f")]
        fn $name<const IMM: i32, const SAE: i32>(mut a: $lane, b: $lane, bits: $bits) -> $lane {
            let table = $lane::from_bits(bits);
            rounding_instruction!(exceptions, SAE, fixup_asm, $opcode, a, b, table, IMM);
            a
        }
    )+};
}

range_lanes! { range32, f32, "vrangess"; range64, f64, "vrangesd"; }
fixup_lanes! { fixup32, f32, u32, "vfixupimmss"; fixup64, f64, u64, "vfixupimmsd"; }

macro_rules! with_float_imm {
    ($op:ident, $imm:ident, []; $($arg:expr),+) => { $op::<$imm, 4>($($arg),+) };
    ($op:ident, $imm:ident, [$sae:ident]; $($arg:expr),+) => { $op::<$imm, $sae>($($arg),+) };
}

macro_rules! check_range_imm {
    ($imm:ident $(, $sae:ident)?) => {
        const { assert!($imm >= 0 && $imm < 16); }
        $(check_rounding!(exceptions, $sae);)?
    };
}

macro_rules! check_fixup_imm {
    ($imm:ident $(, $sae:ident)?) => {
        const { assert!($imm >= 0 && $imm < 256); }
        $(const { assert!(matches!($sae, 4 | 8 | 12)); })?
    };
}

macro_rules! packed_range_values {
    ($vec:ident, $count:literal, $op:ident, $imm:ident, [$($sae:ident)?];
        $fallback:expr, $mask:expr; $a:ident, $b:ident) => {{
        check_range_imm!($imm $(, $sae)?);
        let mut output = $fallback;
        for i in 0..$count {
            if ($mask >> i) & 1 != 0 {
                output[i] = with_float_imm!($op, $imm, [$($sae)?]; $a.0[i], $b.0[i]);
            }
        }
        $vec(output)
    }};
}

macro_rules! packed_range {
    ($($vec:ident, $count:literal, $mask:ty, $feature:literal, $op:ident;
        [$($sae:ident; $i:literal, $j:literal, $k:literal)?]
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2 $(, $i)?)]
        pub fn $plain<const IMM: i32 $(, const $sae: i32)?>(a: $vec, b: $vec) -> $vec {
            packed_range_values!($vec, $count, $op, IMM, [$($sae)?]; a.0, u64::MAX; a, b)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(4 $(, $j)?)]
        pub fn $merge<const IMM: i32 $(, const $sae: i32)?>(source: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
            packed_range_values!($vec, $count, $op, IMM, [$($sae)?]; source.0, mask; a, b)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3 $(, $k)?)]
        pub fn $zero<const IMM: i32 $(, const $sae: i32)?>(mask: $mask, a: $vec, b: $vec) -> $vec {
            packed_range_values!($vec, $count, $op, IMM, [$($sae)?]; [0.0; $count], mask; a, b)
        }
    )+};
}

macro_rules! scalar_range {
    ($($vec:ident, $op:ident; [$($sae:ident; $j:literal, $k:literal)?] $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512dq")]
        #[rustc_legacy_const_generics(4 $(, $j)?)]
        pub fn $merge<const IMM: i32 $(, const $sae: i32)?>(source: $vec, mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            check_range_imm!(IMM $(, $sae)?);
            a.0[0] = if mask & 1 != 0 { with_float_imm!($op, IMM, [$($sae)?]; a.0[0], b.0[0]) } else { source.0[0] };
            a
        }

        #[target_feature(enable = "avx512dq")]
        #[rustc_legacy_const_generics(3 $(, $k)?)]
        pub fn $zero<const IMM: i32 $(, const $sae: i32)?>(mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            check_range_imm!(IMM $(, $sae)?);
            a.0[0] = if mask & 1 != 0 { with_float_imm!($op, IMM, [$($sae)?]; a.0[0], b.0[0]) } else { 0.0 };
            a
        }
    )+};
}

#[target_feature(enable = "avx512dq")]
#[rustc_legacy_const_generics(2, 3)]
pub fn _mm_range_round_ss<const IMM: i32, const SAE: i32>(a: __m128, b: __m128) -> __m128 {
    _mm_mask_range_round_ss::<IMM, SAE>(a, 1, a, b)
}

#[target_feature(enable = "avx512dq")]
#[rustc_legacy_const_generics(2, 3)]
pub fn _mm_range_round_sd<const IMM: i32, const SAE: i32>(a: __m128d, b: __m128d) -> __m128d {
    _mm_mask_range_round_sd::<IMM, SAE>(a, 1, a, b)
}

macro_rules! packed_fixup_values {
    ($vec:ident, $bits:ty, $count:literal, $op:ident, $imm:ident, [$($sae:ident)?];
        $fallback:expr, $mask:expr; $a:ident, $b:ident, $c:ident) => {{
        check_fixup_imm!($imm $(, $sae)?);
        // SAFETY: each lane table is an integer of the same width as its float lane.
        let table: [$bits; $count] = unsafe { transmute($c) };
        let mut output = $fallback;
        for i in 0..$count {
            if ($mask >> i) & 1 != 0 {
                output[i] = with_float_imm!($op, $imm, [$($sae)?]; $a.0[i], $b.0[i], table[i]);
            }
        }
        $vec(output)
    }};
}

macro_rules! packed_fixup {
    ($($vec:ident, $int:ty, $bits:ty, $count:literal, $mask:ty, $feature:literal, $op:ident;
        [$($sae:ident; $i:literal, $j:literal)?] $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3 $(, $i)?)]
        pub fn $plain<const IMM: i32 $(, const $sae: i32)?>(a: $vec, b: $vec, c: $int) -> $vec {
            packed_fixup_values!($vec, $bits, $count, $op, IMM, [$($sae)?]; a.0, u64::MAX; a, b, c)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(4 $(, $j)?)]
        pub fn $merge<const IMM: i32 $(, const $sae: i32)?>(a: $vec, mask: $mask, b: $vec, c: $int) -> $vec {
            packed_fixup_values!($vec, $bits, $count, $op, IMM, [$($sae)?]; a.0, mask; a, b, c)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(4 $(, $j)?)]
        pub fn $zero<const IMM: i32 $(, const $sae: i32)?>(mask: $mask, a: $vec, b: $vec, c: $int) -> $vec {
            packed_fixup_values!($vec, $bits, $count, $op, IMM, [$($sae)?]; [0.0; $count], mask; a, b, c)
        }
    )+};
}

macro_rules! scalar_fixup {
    ($($vec:ident, $bits:ty, $count:literal, $op:ident;
        [$($sae:ident; $i:literal, $j:literal)?] $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(3 $(, $i)?)]
        pub fn $plain<const IMM: i32 $(, const $sae: i32)?>(a: $vec, mut b: $vec, c: __m128i) -> $vec {
            check_fixup_imm!(IMM $(, $sae)?);
            // SAFETY: the array and input vector contain the same initialized bits.
            let table: [$bits; $count] = unsafe { transmute(c) };
            b.0[0] = with_float_imm!($op, IMM, [$($sae)?]; a.0[0], b.0[0], table[0]);
            b
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4 $(, $j)?)]
        pub fn $merge<const IMM: i32 $(, const $sae: i32)?>(a: $vec, mask: __mmask8, mut b: $vec, c: __m128i) -> $vec {
            check_fixup_imm!(IMM $(, $sae)?);
            if mask & 1 != 0 {
                $plain::<IMM $(, $sae)?>(a, b, c)
            } else {
                b.0[0] = a.0[0];
                b
            }
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4 $(, $j)?)]
        pub fn $zero<const IMM: i32 $(, const $sae: i32)?>(mask: __mmask8, a: $vec, mut b: $vec, c: __m128i) -> $vec {
            check_fixup_imm!(IMM $(, $sae)?);
            if mask & 1 != 0 {
                $plain::<IMM $(, $sae)?>(a, b, c)
            } else {
                b.0[0] = 0.0;
                b
            }
        }
    )+};
}

packed_range! {
    __m128, 4, __mmask8, "avx512dq,avx512vl", range32;
    [] _mm_range_ps, _mm_mask_range_ps, _mm_maskz_range_ps;
    __m128d, 2, __mmask8, "avx512dq,avx512vl", range64;
    [] _mm_range_pd, _mm_mask_range_pd, _mm_maskz_range_pd;
    __m256, 8, __mmask8, "avx512dq,avx512vl", range32;
    [] _mm256_range_ps, _mm256_mask_range_ps, _mm256_maskz_range_ps;
    __m256d, 4, __mmask8, "avx512dq,avx512vl", range64;
    [] _mm256_range_pd, _mm256_mask_range_pd, _mm256_maskz_range_pd;
    __m512, 16, __mmask16, "avx512dq", range32;
    [] _mm512_range_ps, _mm512_mask_range_ps, _mm512_maskz_range_ps;
    __m512, 16, __mmask16, "avx512dq", range32;
    [SAE; 3, 5, 4] _mm512_range_round_ps, _mm512_mask_range_round_ps, _mm512_maskz_range_round_ps;
    __m512d, 8, __mmask8, "avx512dq", range64;
    [] _mm512_range_pd, _mm512_mask_range_pd, _mm512_maskz_range_pd;
    __m512d, 8, __mmask8, "avx512dq", range64;
    [SAE; 3, 5, 4] _mm512_range_round_pd, _mm512_mask_range_round_pd, _mm512_maskz_range_round_pd;
}

scalar_range! {
    __m128, range32;
    [] _mm_mask_range_ss, _mm_maskz_range_ss;
    __m128, range32;
    [SAE; 5, 4] _mm_mask_range_round_ss, _mm_maskz_range_round_ss;
    __m128d, range64;
    [] _mm_mask_range_sd, _mm_maskz_range_sd;
    __m128d, range64;
    [SAE; 5, 4] _mm_mask_range_round_sd, _mm_maskz_range_round_sd;
}

packed_fixup! {
    __m128, __m128i, u32, 4, __mmask8, "avx512f,avx512vl", fixup32;
    [] _mm_fixupimm_ps, _mm_mask_fixupimm_ps, _mm_maskz_fixupimm_ps;
    __m128d, __m128i, u64, 2, __mmask8, "avx512f,avx512vl", fixup64;
    [] _mm_fixupimm_pd, _mm_mask_fixupimm_pd, _mm_maskz_fixupimm_pd;
    __m256, __m256i, u32, 8, __mmask8, "avx512f,avx512vl", fixup32;
    [] _mm256_fixupimm_ps, _mm256_mask_fixupimm_ps, _mm256_maskz_fixupimm_ps;
    __m256d, __m256i, u64, 4, __mmask8, "avx512f,avx512vl", fixup64;
    [] _mm256_fixupimm_pd, _mm256_mask_fixupimm_pd, _mm256_maskz_fixupimm_pd;
    __m512, __m512i, u32, 16, __mmask16, "avx512f", fixup32;
    [] _mm512_fixupimm_ps, _mm512_mask_fixupimm_ps, _mm512_maskz_fixupimm_ps;
    __m512, __m512i, u32, 16, __mmask16, "avx512f", fixup32;
    [SAE; 4, 5] _mm512_fixupimm_round_ps, _mm512_mask_fixupimm_round_ps, _mm512_maskz_fixupimm_round_ps;
    __m512d, __m512i, u64, 8, __mmask8, "avx512f", fixup64;
    [] _mm512_fixupimm_pd, _mm512_mask_fixupimm_pd, _mm512_maskz_fixupimm_pd;
    __m512d, __m512i, u64, 8, __mmask8, "avx512f", fixup64;
    [SAE; 4, 5] _mm512_fixupimm_round_pd, _mm512_mask_fixupimm_round_pd, _mm512_maskz_fixupimm_round_pd;
}

scalar_fixup! {
    __m128, u32, 4, fixup32;
    [] _mm_fixupimm_ss, _mm_mask_fixupimm_ss, _mm_maskz_fixupimm_ss;
    __m128, u32, 4, fixup32;
    [SAE; 4, 5] _mm_fixupimm_round_ss, _mm_mask_fixupimm_round_ss, _mm_maskz_fixupimm_round_ss;
    __m128d, u64, 2, fixup64;
    [] _mm_fixupimm_sd, _mm_mask_fixupimm_sd, _mm_maskz_fixupimm_sd;
    __m128d, u64, 2, fixup64;
    [SAE; 4, 5] _mm_fixupimm_round_sd, _mm_mask_fixupimm_round_sd, _mm_maskz_fixupimm_round_sd;
}
