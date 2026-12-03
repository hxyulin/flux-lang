//! AVX-512FP16 scalar conversions with the original vector's upper lanes.
use super::{__m128h, __mmask8};
use super::super::{__m128, __m128d};
use crate::arch::asm;

#[target_feature(enable = "avx512fp16")]
fn integer_to_half<const P0: i32, const P1: i32, const OPCODE: i32, const P2: i32>(bits: u64) -> u16 {
    let mut result = 0.0f32;
    // SAFETY: RAX holds a signed or unsigned integer of the width encoded by P1.
    unsafe {
        asm!(
            ".byte 0x62, {p0}, {p1}, {p2}, {opcode}, 0xc0", // xmm0, xmm0, rax/eax
            p0 = const P0, p1 = const P1, p2 = const P2, opcode = const OPCODE,
            inout("xmm0") result, in("rax") bits, options(nomem, nostack, preserves_flags),
        );
    }
    result.to_bits() as u16
}

#[target_feature(enable = "avx512fp16")]
fn half_to_integer<const P0: i32, const P1: i32, const OPCODE: i32, const P2: i32>(value: u16) -> u64 {
    let result: u64;
    // SAFETY: the binary16 operand occupies the low 16 bits of XMM1.
    unsafe {
        asm!(
            ".byte 0x62, {p0}, {p1}, {p2}, {opcode}, 0xc1", // rax/eax, xmm1
            p0 = const P0, p1 = const P1, p2 = const P2, opcode = const OPCODE,
            lateout("rax") result, in("xmm1") f32::from_bits(value as u32),
            options(nomem, nostack, preserves_flags),
        );
    }
    result
}

#[target_feature(enable = "avx512fp16")]
fn float_lane<const P0: i32, const P1: i32, const OPCODE: i32, const P2: i32>(bits: u64) -> u64 {
    let mut result = 0.0f64;
    // SAFETY: XMM1 carries an initialized lane of the float type selected by the opcode.
    unsafe {
        asm!(
            ".byte 0x62, {p0}, {p1}, {p2}, {opcode}, 0xc1", // xmm0, xmm0, xmm1
            p0 = const P0, p1 = const P1, p2 = const P2, opcode = const OPCODE,
            inout("xmm0") result, in("xmm1") f64::from_bits(bits),
            options(nomem, nostack, preserves_flags),
        );
    }
    result.to_bits()
}

macro_rules! half_integer_inputs {
    ($($ty:ty, $mnemonic:literal, $p1:literal, $opcode:literal; $plain:ident, $round:ident;)+) => {$(
        #[target_feature(enable = "avx512fp16")]
        pub fn $plain(a: __m128h, value: $ty) -> __m128h {
            $round::<4>(a, value)
        }

        #[target_feature(enable = "avx512fp16")]
        #[rustc_legacy_const_generics(2)]
        pub fn $round<const ROUNDING: i32>(mut a: __m128h, value: $ty) -> __m128h {
            check_rounding!(embedded, ROUNDING);
            a.0[0] = half_instruction!([embedded ROUNDING]; integer_to_half, 0xf5, $p1, $opcode;
                [0x08, 0x18, 0x38, 0x58, 0x78]; value as u64);
            a
        }
    )+};
}

half_integer_inputs! {
    i32, "vcvtsi2sh", 0x7e, 0x2a; _mm_cvti32_sh, _mm_cvt_roundi32_sh;
    i64, "vcvtsi2sh", 0xfe, 0x2a; _mm_cvti64_sh, _mm_cvt_roundi64_sh;
    u32, "vcvtusi2sh", 0x7e, 0x7b; _mm_cvtu32_sh, _mm_cvt_roundu32_sh;
    u64, "vcvtusi2sh", 0xfe, 0x7b; _mm_cvtu64_sh, _mm_cvt_roundu64_sh;
}

macro_rules! half_integer_outputs {
    ($($ty:ty, $mnemonic:literal, $p1:literal, $opcode:literal, $mode:ident; $plain:ident, $round:ident;)+) => {$(
        #[target_feature(enable = "avx512fp16")]
        pub fn $plain(a: __m128h) -> $ty {
            $round::<4>(a)
        }

        #[target_feature(enable = "avx512fp16")]
        #[rustc_legacy_const_generics(1)]
        pub fn $round<const CONTROL: i32>(a: __m128h) -> $ty {
            check_rounding!($mode, CONTROL);
            half_instruction!([$mode CONTROL]; half_to_integer, 0xf5, $p1, $opcode;
                [0x08, 0x18, 0x38, 0x58, 0x78]; a.0[0]) as $ty
        }
    )+};
}

half_integer_outputs! {
    i32, "vcvtsh2si", 0x7e, 0x2d, embedded; _mm_cvtsh_i32, _mm_cvt_roundsh_i32;
    i64, "vcvtsh2si", 0xfe, 0x2d, embedded; _mm_cvtsh_i64, _mm_cvt_roundsh_i64;
    u32, "vcvtsh2usi", 0x7e, 0x79, embedded; _mm_cvtsh_u32, _mm_cvt_roundsh_u32;
    u64, "vcvtsh2usi", 0xfe, 0x79, embedded; _mm_cvtsh_u64, _mm_cvt_roundsh_u64;
    i32, "vcvttsh2si", 0x7e, 0x2c, exceptions; _mm_cvttsh_i32, _mm_cvtt_roundsh_i32;
    i64, "vcvttsh2si", 0xfe, 0x2c, exceptions; _mm_cvttsh_i64, _mm_cvtt_roundsh_i64;
    u32, "vcvttsh2usi", 0x7e, 0x78, exceptions; _mm_cvttsh_u32, _mm_cvtt_roundsh_u32;
    u64, "vcvttsh2usi", 0xfe, 0x78, exceptions; _mm_cvttsh_u64, _mm_cvtt_roundsh_u64;
}

macro_rules! float_input_bits {
    (u16, $value:expr) => { $value as u64 };
    (f32, $value:expr) => { $value.to_bits() as u64 };
    (f64, $value:expr) => { $value.to_bits() };
}

macro_rules! float_output_bits {
    (u16, $value:expr) => { $value as u16 };
    (f32, $value:expr) => { f32::from_bits($value as u32) };
    (f64, $value:expr) => { f64::from_bits($value) };
}

macro_rules! half_scalar_float_conversions {
    ($($src:ident $src_lane:ident, $dst:ident $dst_lane:ident, $zero_lane:literal;
        $mnemonic:literal, $p0:literal, $p1:literal, $opcode:literal, $mode:ident;
        $plain:ident, $merge:ident, $zero:ident;
        $round:ident, $round_merge:ident, $round_zero:ident;)+) => {$(
        #[target_feature(enable = "avx512fp16")]
        pub fn $plain(a: $dst, b: $src) -> $dst { $round::<4>(a, b) }

        #[target_feature(enable = "avx512fp16")]
        pub fn $merge(source: $dst, mask: __mmask8, a: $dst, b: $src) -> $dst {
            $round_merge::<4>(source, mask, a, b)
        }

        #[target_feature(enable = "avx512fp16")]
        pub fn $zero(mask: __mmask8, a: $dst, b: $src) -> $dst { $round_zero::<4>(mask, a, b) }

        #[target_feature(enable = "avx512fp16")]
        #[rustc_legacy_const_generics(2)]
        pub fn $round<const CONTROL: i32>(mut a: $dst, b: $src) -> $dst {
            check_rounding!($mode, CONTROL);
            let bits = half_instruction!([$mode CONTROL]; float_lane, $p0, $p1, $opcode;
                [0x08, 0x18, 0x38, 0x58, 0x78]; float_input_bits!($src_lane, b.0[0]));
            a.0[0] = float_output_bits!($dst_lane, bits);
            a
        }

        #[target_feature(enable = "avx512fp16")]
        #[rustc_legacy_const_generics(4)]
        pub fn $round_merge<const CONTROL: i32>(source: $dst, mask: __mmask8, mut a: $dst, b: $src) -> $dst {
            check_rounding!($mode, CONTROL);
            if mask & 1 != 0 {
                $round::<CONTROL>(a, b)
            } else {
                a.0[0] = source.0[0];
                a
            }
        }

        #[target_feature(enable = "avx512fp16")]
        #[rustc_legacy_const_generics(3)]
        pub fn $round_zero<const CONTROL: i32>(mask: __mmask8, mut a: $dst, b: $src) -> $dst {
            check_rounding!($mode, CONTROL);
            if mask & 1 != 0 {
                $round::<CONTROL>(a, b)
            } else {
                a.0[0] = $zero_lane;
                a
            }
        }
    )+};
}

half_scalar_float_conversions! {
    __m128 f32, __m128h u16, 0;
    "vcvtss2sh", 0xf5, 0x7c, 0x1d, embedded;
    _mm_cvtss_sh, _mm_mask_cvtss_sh, _mm_maskz_cvtss_sh;
    _mm_cvt_roundss_sh, _mm_mask_cvt_roundss_sh, _mm_maskz_cvt_roundss_sh;
    __m128d f64, __m128h u16, 0;
    "vcvtsd2sh", 0xf5, 0xff, 0x5a, embedded;
    _mm_cvtsd_sh, _mm_mask_cvtsd_sh, _mm_maskz_cvtsd_sh;
    _mm_cvt_roundsd_sh, _mm_mask_cvt_roundsd_sh, _mm_maskz_cvt_roundsd_sh;
    __m128h u16, __m128 f32, 0.0;
    "vcvtsh2ss", 0xf6, 0x7c, 0x13, exceptions;
    _mm_cvtsh_ss, _mm_mask_cvtsh_ss, _mm_maskz_cvtsh_ss;
    _mm_cvt_roundsh_ss, _mm_mask_cvt_roundsh_ss, _mm_maskz_cvt_roundsh_ss;
    __m128h u16, __m128d f64, 0.0;
    "vcvtsh2sd", 0xf5, 0x7e, 0x5a, exceptions;
    _mm_cvtsh_sd, _mm_mask_cvtsh_sd, _mm_maskz_cvtsh_sd;
    _mm_cvt_roundsh_sd, _mm_mask_cvt_roundsh_sd, _mm_maskz_cvt_roundsh_sd;
}
