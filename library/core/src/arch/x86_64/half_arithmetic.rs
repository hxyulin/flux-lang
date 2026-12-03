//! Native AVX-512 binary16 arithmetic.
use super::{
    _MM_MANTISSA_NORM_ENUM, _MM_MANTISSA_SIGN_ENUM, __m128h, __m256h, __m512h, __mmask8,
    __mmask16, __mmask32,
};
use crate::arch::asm;

// The bootstrap assembler does not parse FP16 mnemonics or these vector moves.
// The EVEX encoding below uses fixed registers so each operand has known bits.
// P0 selects the opcode map, P1 encodes the source, and P2 controls length,
// rounding, and writemasking. Each instruction row names its mnemonic.
macro_rules! packed_half_kernels {
    ($($name:ident, $vec:ident, $feature:literal, $length:literal
        $(, ($imm:ident, $sign:ident, $tail:literal))?;)+) => {$(
        #[target_feature(enable = $feature)]
        fn $name<const P0: i32, const P1: i32, const OPCODE: i32, const P2: i32
            $(, const $imm: i32, const $sign: i32)?>(
            mut source: $vec, mask: u32, a: $vec, b: $vec,
        ) -> $vec {
            // SAFETY: the three pointers cover one vector of this width. The
            // instructions save and restore k1 and declare all other clobbers.
            unsafe {
                asm!(
                    ".byte 0x62, 0xf1, 0xfe, {width}, 0x6f, 0x07", // vmovdqu64 v0, [rdi]
                    ".byte 0x62, 0xf1, 0xfe, {width}, 0x6f, 0x0e", // vmovdqu64 v1, [rsi]
                    ".byte 0x62, 0xf1, 0xfe, {width}, 0x6f, 0x12", // vmovdqu64 v2, [rdx]
                    ".byte 0xc4, 0xe1, 0xfb, 0x93, 0xc1", // kmovq rax, k1
                    ".byte 0xc5, 0xfb, 0x92, 0xc9", // kmovd k1, ecx
                    concat!(".byte 0x62, {p0}, {p1}, {p2}, {opcode}, 0xc2" $(, $tail)?),
                    ".byte 0xc4, 0xe1, 0xfb, 0x92, 0xc8", // kmovq k1, rax
                    ".byte 0x62, 0xf1, 0xfe, {width}, 0x7f, 0x07", // vmovdqu64 [rdi], v0
                    width = const $length, p0 = const P0, p1 = const P1,
                    p2 = const P2, opcode = const OPCODE,
                    $(immediate = const const { ($sign << 2) | $imm },)?
                    in("rdi") &raw mut source, in("rsi") &raw const a, in("rdx") &raw const b,
                    in("ecx") mask, out("rax") _, out("xmm0") _, out("xmm1") _, out("xmm2") _,
                    options(nostack, preserves_flags),
                );
            }
            source
        }
    )+};
}

packed_half_kernels! {
    packed128, __m128h, "avx512fp16,avx512vl", 0x08;
    packed256, __m256h, "avx512fp16,avx512vl", 0x28;
    packed512, __m512h, "avx512fp16", 0x48;
    packed128_immediate, __m128h, "avx512fp16,avx512vl", 0x08, (IMM, SIGN, ", {immediate}");
    packed256_immediate, __m256h, "avx512fp16,avx512vl", 0x28, (IMM, SIGN, ", {immediate}");
    packed512_immediate, __m512h, "avx512fp16", 0x48, (IMM, SIGN, ", {immediate}");
}

macro_rules! scalar_half_kernels {
    ($($name:ident $(, ($imm:ident, $sign:ident, $tail:literal))?;)+) => {$(
        #[target_feature(enable = "avx512fp16")]
        fn $name<const P0: i32, const P1: i32, const OPCODE: i32, const P2: i32
            $(, const $imm: i32, const $sign: i32)?>(a: u16, b: u16) -> u16 {
            let mut dst = f32::from_bits(a as u32);
            let rhs = f32::from_bits(b as u32);
            // SAFETY: the binary16 bit patterns occupy the low lanes of XMM0 and XMM1.
            unsafe {
                asm!(
                    concat!(".byte 0x62, {p0}, {p1}, {p2}, {opcode}, 0xc1" $(, $tail)?),
                    p0 = const P0, p1 = const P1, p2 = const P2, opcode = const OPCODE,
                    $(immediate = const const { ($sign << 2) | $imm },)?
                    inout("xmm0") dst, in("xmm1") rhs, options(nomem, nostack, preserves_flags),
                );
            }
            dst.to_bits() as u16
        }
    )+};
}

scalar_half_kernels! {
    scalar;
    scalar_immediate, (IMM, SIGN, ", {immediate}");
}

#[target_feature(enable = "avx512fp16")]
fn scalar_three<const P0: i32, const P1: i32, const OPCODE: i32, const P2: i32>(
    a: u32, b: u32, c: u32,
) -> u32 {
    let mut dst = f32::from_bits(a);
    let src1 = f32::from_bits(b);
    let src2 = f32::from_bits(c);
    // SAFETY: only XMM0, XMM1, and XMM2 hold the instruction's operands.
    unsafe {
        asm!(
            ".byte 0x62, {p0}, {p1}, {p2}, {opcode}, 0xc2",
            p0 = const P0, p1 = const P1, p2 = const P2, opcode = const OPCODE,
            inout("xmm0") dst, in("xmm1") src1, in("xmm2") src2,
            options(nomem, nostack, preserves_flags),
        );
    }
    dst.to_bits()
}

macro_rules! half_instruction {
    ([]; $kernel:ident, $p0:literal, $p1:literal, $op:literal $(, $imm:tt)*;
        [$default:literal, $rn:literal, $rd:literal, $ru:literal, $rz:literal]; $($arg:expr),+) => {
        $kernel::<$p0, $p1, $op, $default $(, $imm)*>($($arg),+)
    };
    ([embedded $control:ident]; $kernel:ident, $p0:literal, $p1:literal, $op:literal;
        [$default:literal, $rn:literal, $rd:literal, $ru:literal, $rz:literal]; $($arg:expr),+) => {{
        match $control {
            4 => $kernel::<$p0, $p1, $op, $default>($($arg),+),
            8 => $kernel::<$p0, $p1, $op, $rn>($($arg),+),
            9 => $kernel::<$p0, $p1, $op, $rd>($($arg),+),
            10 => $kernel::<$p0, $p1, $op, $ru>($($arg),+),
            11 => $kernel::<$p0, $p1, $op, $rz>($($arg),+),
            _ => unreachable!(),
        }
    }};
    ([exceptions $control:ident]; $kernel:ident, $p0:literal, $p1:literal, $op:literal $(, $imm:tt)*;
        [$default:literal, $sae:literal, $rd:literal, $ru:literal, $rz:literal]; $($arg:expr),+) => {{
        if $control == 8 {
            $kernel::<$p0, $p1, $op, $sae $(, $imm)*>($($arg),+)
        } else {
            $kernel::<$p0, $p1, $op, $default $(, $imm)*>($($arg),+)
        }
    }};
}

macro_rules! half_rhs {
    ($a:ident) => { $a };
    ($a:ident, $b:ident) => { $b };
}

macro_rules! packed_half_intrinsics {
    ($($vec:ident, $count:literal, $mask:ty, $feature:literal, $kernel:ident, $default:literal;
        $mnemonic:literal, $p0:literal, $p1:literal, $op:literal, ($a:ident $(, $b:ident)?);
        $([$mode:ident $control:ident; $i:literal, $j:literal, $k:literal])?
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($i)])?
        pub fn $plain $(<const $control: i32>)? ($a: $vec $(, $b: $vec)?) -> $vec {
            $(check_rounding!($mode, $control);)?
            half_instruction!([$($mode $control)?]; $kernel, $p0, $p1, $op;
                [$default, 0x19, 0x39, 0x59, 0x79]; $a, u32::MAX, $a, half_rhs!($a $(, $b)?))
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($j)])?
        pub fn $merge $(<const $control: i32>)? (source: $vec, mask: $mask, $a: $vec $(, $b: $vec)?) -> $vec {
            $(check_rounding!($mode, $control);)?
            half_instruction!([$($mode $control)?]; $kernel, $p0, $p1, $op;
                [$default, 0x19, 0x39, 0x59, 0x79]; source, mask as u32, $a, half_rhs!($a $(, $b)?))
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($k)])?
        pub fn $zero $(<const $control: i32>)? (mask: $mask, $a: $vec $(, $b: $vec)?) -> $vec {
            $(check_rounding!($mode, $control);)?
            half_instruction!([$($mode $control)?]; $kernel, $p0, $p1, $op;
                [$default, 0x19, 0x39, 0x59, 0x79]; $vec([0; $count]), mask as u32, $a, half_rhs!($a $(, $b)?))
        }
    )+};
}

macro_rules! scalar_half_intrinsics {
    ($($mnemonic:literal, $p0:literal, $p1:literal, $op:literal, $feature:literal;
        $([$mode:ident $control:ident; $i:literal, $j:literal, $k:literal])?
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($i)])?
        pub fn $plain $(<const $control: i32>)? (mut a: __m128h, b: __m128h) -> __m128h {
            $(check_rounding!($mode, $control);)?
            a.0[0] = half_instruction!([$($mode $control)?]; scalar, $p0, $p1, $op;
                [0x08, 0x18, 0x38, 0x58, 0x78]; a.0[0], b.0[0]);
            a
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($j)])?
        pub fn $merge $(<const $control: i32>)? (source: __m128h, mask: __mmask8, mut a: __m128h, b: __m128h) -> __m128h {
            $(check_rounding!($mode, $control);)?
            a.0[0] = if mask & 1 != 0 {
                half_instruction!([$($mode $control)?]; scalar, $p0, $p1, $op;
                    [0x08, 0x18, 0x38, 0x58, 0x78]; a.0[0], b.0[0])
            } else {
                source.0[0]
            };
            a
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($k)])?
        pub fn $zero $(<const $control: i32>)? (mask: __mmask8, mut a: __m128h, b: __m128h) -> __m128h {
            $(check_rounding!($mode, $control);)?
            a.0[0] = if mask & 1 != 0 {
                half_instruction!([$($mode $control)?]; scalar, $p0, $p1, $op;
                    [0x08, 0x18, 0x38, 0x58, 0x78]; a.0[0], b.0[0])
            } else {
                0
            };
            a
        }
    )+};
}

packed_half_intrinsics! {
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vaddph", 0xf5, 0x74, 0x58, (a, b);
    _mm_add_ph, _mm_mask_add_ph, _mm_maskz_add_ph;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vdivph", 0xf5, 0x74, 0x5e, (a, b);
    _mm_div_ph, _mm_mask_div_ph, _mm_maskz_div_ph;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vgetexpph", 0xf6, 0x7d, 0x42, (a);
    _mm_getexp_ph, _mm_mask_getexp_ph, _mm_maskz_getexp_ph;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vmaxph", 0xf5, 0x74, 0x5f, (a, b);
    _mm_max_ph, _mm_mask_max_ph, _mm_maskz_max_ph;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vminph", 0xf5, 0x74, 0x5d, (a, b);
    _mm_min_ph, _mm_mask_min_ph, _mm_maskz_min_ph;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vmulph", 0xf5, 0x74, 0x59, (a, b);
    _mm_mul_ph, _mm_mask_mul_ph, _mm_maskz_mul_ph;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vrcpph", 0xf6, 0x7d, 0x4c, (a);
    _mm_rcp_ph, _mm_mask_rcp_ph, _mm_maskz_rcp_ph;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vrsqrtph", 0xf6, 0x7d, 0x4e, (a);
    _mm_rsqrt_ph, _mm_mask_rsqrt_ph, _mm_maskz_rsqrt_ph;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vscalefph", 0xf6, 0x75, 0x2c, (a, b);
    _mm_scalef_ph, _mm_mask_scalef_ph, _mm_maskz_scalef_ph;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vsqrtph", 0xf5, 0x7c, 0x51, (a);
    _mm_sqrt_ph, _mm_mask_sqrt_ph, _mm_maskz_sqrt_ph;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vsubph", 0xf5, 0x74, 0x5c, (a, b);
    _mm_sub_ph, _mm_mask_sub_ph, _mm_maskz_sub_ph;
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256, 0x29;
    "vaddph", 0xf5, 0x74, 0x58, (a, b);
    _mm256_add_ph, _mm256_mask_add_ph, _mm256_maskz_add_ph;
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256, 0x29;
    "vdivph", 0xf5, 0x74, 0x5e, (a, b);
    _mm256_div_ph, _mm256_mask_div_ph, _mm256_maskz_div_ph;
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256, 0x29;
    "vgetexpph", 0xf6, 0x7d, 0x42, (a);
    _mm256_getexp_ph, _mm256_mask_getexp_ph, _mm256_maskz_getexp_ph;
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256, 0x29;
    "vmaxph", 0xf5, 0x74, 0x5f, (a, b);
    _mm256_max_ph, _mm256_mask_max_ph, _mm256_maskz_max_ph;
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256, 0x29;
    "vminph", 0xf5, 0x74, 0x5d, (a, b);
    _mm256_min_ph, _mm256_mask_min_ph, _mm256_maskz_min_ph;
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256, 0x29;
    "vmulph", 0xf5, 0x74, 0x59, (a, b);
    _mm256_mul_ph, _mm256_mask_mul_ph, _mm256_maskz_mul_ph;
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256, 0x29;
    "vrcpph", 0xf6, 0x7d, 0x4c, (a);
    _mm256_rcp_ph, _mm256_mask_rcp_ph, _mm256_maskz_rcp_ph;
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256, 0x29;
    "vrsqrtph", 0xf6, 0x7d, 0x4e, (a);
    _mm256_rsqrt_ph, _mm256_mask_rsqrt_ph, _mm256_maskz_rsqrt_ph;
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256, 0x29;
    "vscalefph", 0xf6, 0x75, 0x2c, (a, b);
    _mm256_scalef_ph, _mm256_mask_scalef_ph, _mm256_maskz_scalef_ph;
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256, 0x29;
    "vsqrtph", 0xf5, 0x7c, 0x51, (a);
    _mm256_sqrt_ph, _mm256_mask_sqrt_ph, _mm256_maskz_sqrt_ph;
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256, 0x29;
    "vsubph", 0xf5, 0x74, 0x5c, (a, b);
    _mm256_sub_ph, _mm256_mask_sub_ph, _mm256_maskz_sub_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vaddph", 0xf5, 0x74, 0x58, (a, b);
    _mm512_add_ph, _mm512_mask_add_ph, _mm512_maskz_add_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vaddph", 0xf5, 0x74, 0x58, (a, b);
    [embedded ROUNDING; 2, 4, 3]
    _mm512_add_round_ph, _mm512_mask_add_round_ph, _mm512_maskz_add_round_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vdivph", 0xf5, 0x74, 0x5e, (a, b);
    _mm512_div_ph, _mm512_mask_div_ph, _mm512_maskz_div_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vdivph", 0xf5, 0x74, 0x5e, (a, b);
    [embedded ROUNDING; 2, 4, 3]
    _mm512_div_round_ph, _mm512_mask_div_round_ph, _mm512_maskz_div_round_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vgetexpph", 0xf6, 0x7d, 0x42, (a);
    _mm512_getexp_ph, _mm512_mask_getexp_ph, _mm512_maskz_getexp_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vgetexpph", 0xf6, 0x7d, 0x42, (a);
    [exceptions SAE; 1, 3, 2]
    _mm512_getexp_round_ph, _mm512_mask_getexp_round_ph, _mm512_maskz_getexp_round_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vmaxph", 0xf5, 0x74, 0x5f, (a, b);
    _mm512_max_ph, _mm512_mask_max_ph, _mm512_maskz_max_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vmaxph", 0xf5, 0x74, 0x5f, (a, b);
    [exceptions SAE; 2, 4, 3]
    _mm512_max_round_ph, _mm512_mask_max_round_ph, _mm512_maskz_max_round_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vminph", 0xf5, 0x74, 0x5d, (a, b);
    _mm512_min_ph, _mm512_mask_min_ph, _mm512_maskz_min_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vminph", 0xf5, 0x74, 0x5d, (a, b);
    [exceptions SAE; 2, 4, 3]
    _mm512_min_round_ph, _mm512_mask_min_round_ph, _mm512_maskz_min_round_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vmulph", 0xf5, 0x74, 0x59, (a, b);
    _mm512_mul_ph, _mm512_mask_mul_ph, _mm512_maskz_mul_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vmulph", 0xf5, 0x74, 0x59, (a, b);
    [embedded ROUNDING; 2, 4, 3]
    _mm512_mul_round_ph, _mm512_mask_mul_round_ph, _mm512_maskz_mul_round_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vrcpph", 0xf6, 0x7d, 0x4c, (a);
    _mm512_rcp_ph, _mm512_mask_rcp_ph, _mm512_maskz_rcp_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vrsqrtph", 0xf6, 0x7d, 0x4e, (a);
    _mm512_rsqrt_ph, _mm512_mask_rsqrt_ph, _mm512_maskz_rsqrt_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vscalefph", 0xf6, 0x75, 0x2c, (a, b);
    _mm512_scalef_ph, _mm512_mask_scalef_ph, _mm512_maskz_scalef_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vscalefph", 0xf6, 0x75, 0x2c, (a, b);
    [embedded ROUNDING; 2, 4, 3]
    _mm512_scalef_round_ph, _mm512_mask_scalef_round_ph, _mm512_maskz_scalef_round_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vsqrtph", 0xf5, 0x7c, 0x51, (a);
    _mm512_sqrt_ph, _mm512_mask_sqrt_ph, _mm512_maskz_sqrt_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vsqrtph", 0xf5, 0x7c, 0x51, (a);
    [embedded ROUNDING; 1, 3, 2]
    _mm512_sqrt_round_ph, _mm512_mask_sqrt_round_ph, _mm512_maskz_sqrt_round_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vsubph", 0xf5, 0x74, 0x5c, (a, b);
    _mm512_sub_ph, _mm512_mask_sub_ph, _mm512_maskz_sub_ph;
    __m512h, 32, __mmask32, "avx512fp16", packed512, 0x49;
    "vsubph", 0xf5, 0x74, 0x5c, (a, b);
    [embedded ROUNDING; 2, 4, 3]
    _mm512_sub_round_ph, _mm512_mask_sub_round_ph, _mm512_maskz_sub_round_ph;
}

scalar_half_intrinsics! {
    "vaddsh", 0xf5, 0x7e, 0x58, "avx512fp16";
    _mm_add_sh, _mm_mask_add_sh, _mm_maskz_add_sh;
    "vaddsh", 0xf5, 0x7e, 0x58, "avx512fp16";
    [embedded ROUNDING; 2, 4, 3]
    _mm_add_round_sh, _mm_mask_add_round_sh, _mm_maskz_add_round_sh;
    "vdivsh", 0xf5, 0x7e, 0x5e, "avx512fp16";
    _mm_div_sh, _mm_mask_div_sh, _mm_maskz_div_sh;
    "vdivsh", 0xf5, 0x7e, 0x5e, "avx512fp16";
    [embedded ROUNDING; 2, 4, 3]
    _mm_div_round_sh, _mm_mask_div_round_sh, _mm_maskz_div_round_sh;
    "vgetexpsh", 0xf6, 0x7d, 0x43, "avx512fp16";
    _mm_getexp_sh, _mm_mask_getexp_sh, _mm_maskz_getexp_sh;
    "vgetexpsh", 0xf6, 0x7d, 0x43, "avx512fp16";
    [exceptions SAE; 2, 4, 3]
    _mm_getexp_round_sh, _mm_mask_getexp_round_sh, _mm_maskz_getexp_round_sh;
    "vmaxsh", 0xf5, 0x7e, 0x5f, "avx512fp16,avx512vl";
    _mm_max_sh, _mm_mask_max_sh, _mm_maskz_max_sh;
    "vmaxsh", 0xf5, 0x7e, 0x5f, "avx512fp16,avx512vl";
    [exceptions SAE; 2, 4, 3]
    _mm_max_round_sh, _mm_mask_max_round_sh, _mm_maskz_max_round_sh;
    "vminsh", 0xf5, 0x7e, 0x5d, "avx512fp16,avx512vl";
    _mm_min_sh, _mm_mask_min_sh, _mm_maskz_min_sh;
    "vminsh", 0xf5, 0x7e, 0x5d, "avx512fp16,avx512vl";
    [exceptions SAE; 2, 4, 3]
    _mm_min_round_sh, _mm_mask_min_round_sh, _mm_maskz_min_round_sh;
    "vmulsh", 0xf5, 0x7e, 0x59, "avx512fp16";
    _mm_mul_sh, _mm_mask_mul_sh, _mm_maskz_mul_sh;
    "vmulsh", 0xf5, 0x7e, 0x59, "avx512fp16";
    [embedded ROUNDING; 2, 4, 3]
    _mm_mul_round_sh, _mm_mask_mul_round_sh, _mm_maskz_mul_round_sh;
    "vrcpsh", 0xf6, 0x7d, 0x4d, "avx512fp16";
    _mm_rcp_sh, _mm_mask_rcp_sh, _mm_maskz_rcp_sh;
    "vrsqrtsh", 0xf6, 0x7d, 0x4f, "avx512fp16";
    _mm_rsqrt_sh, _mm_mask_rsqrt_sh, _mm_maskz_rsqrt_sh;
    "vscalefsh", 0xf6, 0x7d, 0x2d, "avx512fp16";
    _mm_scalef_sh, _mm_mask_scalef_sh, _mm_maskz_scalef_sh;
    "vscalefsh", 0xf6, 0x7d, 0x2d, "avx512fp16";
    [embedded ROUNDING; 2, 4, 3]
    _mm_scalef_round_sh, _mm_mask_scalef_round_sh, _mm_maskz_scalef_round_sh;
    "vsqrtsh", 0xf5, 0x7e, 0x51, "avx512fp16";
    _mm_sqrt_sh, _mm_mask_sqrt_sh, _mm_maskz_sqrt_sh;
    "vsqrtsh", 0xf5, 0x7e, 0x51, "avx512fp16";
    [embedded ROUNDING; 2, 4, 3]
    _mm_sqrt_round_sh, _mm_mask_sqrt_round_sh, _mm_maskz_sqrt_round_sh;
    "vsubsh", 0xf5, 0x7e, 0x5c, "avx512fp16";
    _mm_sub_sh, _mm_mask_sub_sh, _mm_maskz_sub_sh;
    "vsubsh", 0xf5, 0x7e, 0x5c, "avx512fp16";
    [embedded ROUNDING; 2, 4, 3]
    _mm_sub_round_sh, _mm_mask_sub_round_sh, _mm_maskz_sub_round_sh;
}

macro_rules! half_sign_and_undefined {
    ($($vec:ident, $count:literal, $feature:literal; $abs:ident, $undefined:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $abs(mut value: $vec) -> $vec {
            for lane in &mut value.0 {
                *lane &= 0x7fff;
            }
            value
        }

        #[target_feature(enable = $feature)]
        pub fn $undefined() -> $vec {
            $vec([0; $count])
        }
    )+};
}

half_sign_and_undefined! {
    __m128h, 8, "avx512fp16,avx512vl"; _mm_abs_ph, _mm_undefined_ph;
    __m256h, 16, "avx512fp16,avx512vl"; _mm256_abs_ph, _mm256_undefined_ph;
    __m512h, 32, "avx512fp16"; _mm512_abs_ph, _mm512_undefined_ph;
}

#[target_feature(enable = "avx512fp16")]
pub fn _mm_move_sh(mut a: __m128h, b: __m128h) -> __m128h {
    a.0[0] = b.0[0];
    a
}

#[target_feature(enable = "avx512fp16")]
pub fn _mm_mask_move_sh(source: __m128h, mask: __mmask8, mut a: __m128h, b: __m128h) -> __m128h {
    a.0[0] = if mask & 1 != 0 { b.0[0] } else { source.0[0] };
    a
}

#[target_feature(enable = "avx512fp16")]
pub fn _mm_maskz_move_sh(mask: __mmask8, mut a: __m128h, b: __m128h) -> __m128h {
    a.0[0] = if mask & 1 != 0 { b.0[0] } else { 0 };
    a
}

macro_rules! check_half_immediate {
    ($imm:ident, 0) => { const { assert!($imm >= 0 && $imm < 256); } };
    ($norm:ident, $sign:ident) => {
        const { assert!($norm >= 0 && $norm < 16 && $sign >= 0 && $sign < 4); }
    };
}

macro_rules! packed_half_transforms {
    ($($vec:ident, $count:literal, $mask:ty, $feature:literal, $kernel:ident, $default:literal;
        $mnemonic:literal, $op:literal, [$imm:ident, $sign:tt $(, $sae:ident)?];
        [$($control:ident: $ty:ty),+];
        $plain:ident($($i:literal),+), $merge:ident($($j:literal),+), $zero:ident($($k:literal),+);)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($($i),+)]
        pub fn $plain<$(const $control: $ty),+>(value: $vec) -> $vec {
            check_half_immediate!($imm, $sign);
            $(check_rounding!(exceptions, $sae);)?
            half_instruction!([$(exceptions $sae)?]; $kernel, 0xf3, 0x7c, $op, $imm, $sign;
                [$default, 0x19, 0x39, 0x59, 0x79]; value, u32::MAX, value, value)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($($j),+)]
        pub fn $merge<$(const $control: $ty),+>(source: $vec, mask: $mask, value: $vec) -> $vec {
            check_half_immediate!($imm, $sign);
            $(check_rounding!(exceptions, $sae);)?
            half_instruction!([$(exceptions $sae)?]; $kernel, 0xf3, 0x7c, $op, $imm, $sign;
                [$default, 0x19, 0x39, 0x59, 0x79]; source, mask as u32, value, value)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($($k),+)]
        pub fn $zero<$(const $control: $ty),+>(mask: $mask, value: $vec) -> $vec {
            check_half_immediate!($imm, $sign);
            $(check_rounding!(exceptions, $sae);)?
            half_instruction!([$(exceptions $sae)?]; $kernel, 0xf3, 0x7c, $op, $imm, $sign;
                [$default, 0x19, 0x39, 0x59, 0x79]; $vec([0; $count]), mask as u32, value, value)
        }
    )+};
}

macro_rules! scalar_half_transforms {
    ($($mnemonic:literal, $op:literal, $feature:literal, [$imm:ident, $sign:tt $(, $sae:ident)?];
        [$($control:ident: $ty:ty),+];
        $plain:ident($($i:literal),+), $merge:ident($($j:literal),+), $zero:ident($($k:literal),+);)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($($i),+)]
        pub fn $plain<$(const $control: $ty),+>(mut a: __m128h, b: __m128h) -> __m128h {
            check_half_immediate!($imm, $sign);
            $(check_rounding!(exceptions, $sae);)?
            a.0[0] = half_instruction!([$(exceptions $sae)?]; scalar_immediate, 0xf3, 0x7c, $op, $imm, $sign;
                [0x08, 0x18, 0x38, 0x58, 0x78]; a.0[0], b.0[0]);
            a
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($($j),+)]
        pub fn $merge<$(const $control: $ty),+>(source: __m128h, mask: __mmask8, mut a: __m128h, b: __m128h) -> __m128h {
            check_half_immediate!($imm, $sign);
            $(check_rounding!(exceptions, $sae);)?
            a.0[0] = if mask & 1 != 0 {
                half_instruction!([$(exceptions $sae)?]; scalar_immediate, 0xf3, 0x7c, $op, $imm, $sign;
                    [0x08, 0x18, 0x38, 0x58, 0x78]; a.0[0], b.0[0])
            } else {
                source.0[0]
            };
            a
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($($k),+)]
        pub fn $zero<$(const $control: $ty),+>(mask: __mmask8, mut a: __m128h, b: __m128h) -> __m128h {
            check_half_immediate!($imm, $sign);
            $(check_rounding!(exceptions, $sae);)?
            a.0[0] = if mask & 1 != 0 {
                half_instruction!([$(exceptions $sae)?]; scalar_immediate, 0xf3, 0x7c, $op, $imm, $sign;
                    [0x08, 0x18, 0x38, 0x58, 0x78]; a.0[0], b.0[0])
            } else {
                0
            };
            a
        }
    )+};
}

packed_half_transforms! {
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128_immediate, 0x09;
    "vgetmantph", 0x26, [NORM, SIGN];
    [NORM: _MM_MANTISSA_NORM_ENUM, SIGN: _MM_MANTISSA_SIGN_ENUM];
    _mm_getmant_ph(1, 2), _mm_mask_getmant_ph(3, 4), _mm_maskz_getmant_ph(2, 3);
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128_immediate, 0x09;
    "vreduceph", 0x56, [IMM, 0];
    [IMM: i32];
    _mm_reduce_ph(1), _mm_mask_reduce_ph(3), _mm_maskz_reduce_ph(2);
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128_immediate, 0x09;
    "vrndscaleph", 0x08, [IMM, 0];
    [IMM: i32];
    _mm_roundscale_ph(1), _mm_mask_roundscale_ph(3), _mm_maskz_roundscale_ph(2);
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256_immediate, 0x29;
    "vgetmantph", 0x26, [NORM, SIGN];
    [NORM: _MM_MANTISSA_NORM_ENUM, SIGN: _MM_MANTISSA_SIGN_ENUM];
    _mm256_getmant_ph(1, 2), _mm256_mask_getmant_ph(3, 4), _mm256_maskz_getmant_ph(2, 3);
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256_immediate, 0x29;
    "vreduceph", 0x56, [IMM, 0];
    [IMM: i32];
    _mm256_reduce_ph(1), _mm256_mask_reduce_ph(3), _mm256_maskz_reduce_ph(2);
    __m256h, 16, __mmask16, "avx512fp16,avx512vl", packed256_immediate, 0x29;
    "vrndscaleph", 0x08, [IMM, 0];
    [IMM: i32];
    _mm256_roundscale_ph(1), _mm256_mask_roundscale_ph(3), _mm256_maskz_roundscale_ph(2);
    __m512h, 32, __mmask32, "avx512fp16", packed512_immediate, 0x49;
    "vgetmantph", 0x26, [NORM, SIGN];
    [NORM: _MM_MANTISSA_NORM_ENUM, SIGN: _MM_MANTISSA_SIGN_ENUM];
    _mm512_getmant_ph(1, 2), _mm512_mask_getmant_ph(3, 4), _mm512_maskz_getmant_ph(2, 3);
    __m512h, 32, __mmask32, "avx512fp16", packed512_immediate, 0x49;
    "vgetmantph", 0x26, [NORM, SIGN, SAE];
    [NORM: _MM_MANTISSA_NORM_ENUM, SIGN: _MM_MANTISSA_SIGN_ENUM, SAE: i32];
    _mm512_getmant_round_ph(1, 2, 3), _mm512_mask_getmant_round_ph(3, 4, 5), _mm512_maskz_getmant_round_ph(2, 3, 4);
    __m512h, 32, __mmask32, "avx512fp16", packed512_immediate, 0x49;
    "vreduceph", 0x56, [IMM, 0];
    [IMM: i32];
    _mm512_reduce_ph(1), _mm512_mask_reduce_ph(3), _mm512_maskz_reduce_ph(2);
    __m512h, 32, __mmask32, "avx512fp16", packed512_immediate, 0x49;
    "vreduceph", 0x56, [IMM, 0, SAE];
    [IMM: i32, SAE: i32];
    _mm512_reduce_round_ph(1, 2), _mm512_mask_reduce_round_ph(3, 4), _mm512_maskz_reduce_round_ph(2, 3);
    __m512h, 32, __mmask32, "avx512fp16", packed512_immediate, 0x49;
    "vrndscaleph", 0x08, [IMM, 0];
    [IMM: i32];
    _mm512_roundscale_ph(1), _mm512_mask_roundscale_ph(3), _mm512_maskz_roundscale_ph(2);
    __m512h, 32, __mmask32, "avx512fp16", packed512_immediate, 0x49;
    "vrndscaleph", 0x08, [IMM, 0, SAE];
    [IMM: i32, SAE: i32];
    _mm512_roundscale_round_ph(1, 2), _mm512_mask_roundscale_round_ph(3, 4), _mm512_maskz_roundscale_round_ph(2, 3);
}

scalar_half_transforms! {
    "vgetmantsh", 0x27, "avx512fp16", [NORM, SIGN];
    [NORM: _MM_MANTISSA_NORM_ENUM, SIGN: _MM_MANTISSA_SIGN_ENUM];
    _mm_getmant_sh(2, 3), _mm_mask_getmant_sh(4, 5), _mm_maskz_getmant_sh(3, 4);
    "vgetmantsh", 0x27, "avx512fp16", [NORM, SIGN, SAE];
    [NORM: _MM_MANTISSA_NORM_ENUM, SIGN: _MM_MANTISSA_SIGN_ENUM, SAE: i32];
    _mm_getmant_round_sh(2, 3, 4), _mm_mask_getmant_round_sh(4, 5, 6), _mm_maskz_getmant_round_sh(3, 4, 5);
    "vreducesh", 0x57, "avx512fp16", [IMM, 0];
    [IMM: i32];
    _mm_reduce_sh(2), _mm_mask_reduce_sh(4), _mm_maskz_reduce_sh(3);
    "vreducesh", 0x57, "avx512fp16", [IMM, 0, SAE];
    [IMM: i32, SAE: i32];
    _mm_reduce_round_sh(2, 3), _mm_mask_reduce_round_sh(4, 5), _mm_maskz_reduce_round_sh(3, 4);
    "vrndscalesh", 0x0a, "avx512fp16", [IMM, 0];
    [IMM: i32];
    _mm_roundscale_sh(2), _mm_mask_roundscale_sh(4), _mm_maskz_roundscale_sh(3);
    "vrndscalesh", 0x0a, "avx512fp16", [IMM, 0, SAE];
    [IMM: i32, SAE: i32];
    _mm_roundscale_round_sh(2, 3), _mm_mask_roundscale_round_sh(4, 5), _mm_maskz_roundscale_round_sh(3, 4);
}

macro_rules! packed_half_fused {
    ($($vec:ident, $mask:ty, $feature:literal, $kernel:ident, $default:literal, $default_zero:literal;
        $mnemonic:literal, $op132:literal, $op231:literal;
        $([$control:ident; $unmasked:literal, $masked:literal])?
        $plain:ident, $merge:ident, $third:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($unmasked)])?
        pub fn $plain $(<const $control: i32>)? (a: $vec, b: $vec, c: $vec) -> $vec {
            $(check_rounding!(embedded, $control);)?
            half_instruction!([$(embedded $control)?]; $kernel, 0xf6, 0x75, $op132;
                [$default, 0x19, 0x39, 0x59, 0x79]; a, u32::MAX, c, b)
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($masked)])?
        pub fn $merge $(<const $control: i32>)? (a: $vec, mask: $mask, b: $vec, c: $vec) -> $vec {
            $(check_rounding!(embedded, $control);)?
            half_instruction!([$(embedded $control)?]; $kernel, 0xf6, 0x75, $op132;
                [$default, 0x19, 0x39, 0x59, 0x79]; a, mask as u32, c, b)
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($masked)])?
        pub fn $third $(<const $control: i32>)? (a: $vec, b: $vec, c: $vec, mask: $mask) -> $vec {
            $(check_rounding!(embedded, $control);)?
            half_instruction!([$(embedded $control)?]; $kernel, 0xf6, 0x75, $op231;
                [$default, 0x19, 0x39, 0x59, 0x79]; c, mask as u32, a, b)
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($masked)])?
        pub fn $zero $(<const $control: i32>)? (mask: $mask, a: $vec, b: $vec, c: $vec) -> $vec {
            $(check_rounding!(embedded, $control);)?
            half_instruction!([$(embedded $control)?]; $kernel, 0xf6, 0x75, $op132;
                [$default_zero, 0x99, 0xB9, 0xD9, 0xF9]; a, mask as u32, c, b)
        }
    )+};
}

macro_rules! scalar_half_fused {
    ($($mnemonic:literal, $opcode:literal;
        $([$control:ident; $unmasked:literal, $masked:literal])?
        $plain:ident, $merge:ident, $third:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512fp16")]
        $(#[rustc_legacy_const_generics($unmasked)])?
        pub fn $plain $(<const $control: i32>)? (mut a: __m128h, b: __m128h, c: __m128h) -> __m128h {
            $(check_rounding!(embedded, $control);)?
            a.0[0] = half_instruction!([$(embedded $control)?]; scalar_three, 0xf6, 0x75, $opcode;
                [0x08, 0x18, 0x38, 0x58, 0x78]; a.0[0] as u32, c.0[0] as u32, b.0[0] as u32) as u16;
            a
        }

        #[target_feature(enable = "avx512fp16")]
        $(#[rustc_legacy_const_generics($masked)])?
        pub fn $merge $(<const $control: i32>)? (mut a: __m128h, mask: __mmask8, b: __m128h, c: __m128h) -> __m128h {
            $(check_rounding!(embedded, $control);)?
            if mask & 1 != 0 {
                a.0[0] = half_instruction!([$(embedded $control)?]; scalar_three, 0xf6, 0x75, $opcode;
                    [0x08, 0x18, 0x38, 0x58, 0x78]; a.0[0] as u32, c.0[0] as u32, b.0[0] as u32) as u16;
            }
            a
        }

        #[target_feature(enable = "avx512fp16")]
        $(#[rustc_legacy_const_generics($masked)])?
        pub fn $third $(<const $control: i32>)? (a: __m128h, b: __m128h, mut c: __m128h, mask: __mmask8) -> __m128h {
            $(check_rounding!(embedded, $control);)?
            if mask & 1 != 0 {
                c.0[0] = half_instruction!([$(embedded $control)?]; scalar_three, 0xf6, 0x75, $opcode;
                    [0x08, 0x18, 0x38, 0x58, 0x78]; a.0[0] as u32, c.0[0] as u32, b.0[0] as u32) as u16;
            }
            c
        }

        #[target_feature(enable = "avx512fp16")]
        $(#[rustc_legacy_const_generics($masked)])?
        pub fn $zero $(<const $control: i32>)? (mask: __mmask8, mut a: __m128h, b: __m128h, c: __m128h) -> __m128h {
            $(check_rounding!(embedded, $control);)?
            a.0[0] = if mask & 1 != 0 {
                half_instruction!([$(embedded $control)?]; scalar_three, 0xf6, 0x75, $opcode;
                    [0x08, 0x18, 0x38, 0x58, 0x78]; a.0[0] as u32, c.0[0] as u32, b.0[0] as u32) as u16
            } else {
                0
            };
            a
        }
    )+};
}

packed_half_fused! {
    __m128h, __mmask8, "avx512fp16,avx512vl", packed128, 0x09, 0x89;
    "vfmadd132ph / vfmadd231ph", 0x98, 0xb8;
    _mm_fmadd_ph, _mm_mask_fmadd_ph, _mm_mask3_fmadd_ph, _mm_maskz_fmadd_ph;
    __m128h, __mmask8, "avx512fp16,avx512vl", packed128, 0x09, 0x89;
    "vfmaddsub132ph / vfmaddsub231ph", 0x96, 0xb6;
    _mm_fmaddsub_ph, _mm_mask_fmaddsub_ph, _mm_mask3_fmaddsub_ph, _mm_maskz_fmaddsub_ph;
    __m128h, __mmask8, "avx512fp16,avx512vl", packed128, 0x09, 0x89;
    "vfmsub132ph / vfmsub231ph", 0x9a, 0xba;
    _mm_fmsub_ph, _mm_mask_fmsub_ph, _mm_mask3_fmsub_ph, _mm_maskz_fmsub_ph;
    __m128h, __mmask8, "avx512fp16,avx512vl", packed128, 0x09, 0x89;
    "vfmsubadd132ph / vfmsubadd231ph", 0x97, 0xb7;
    _mm_fmsubadd_ph, _mm_mask_fmsubadd_ph, _mm_mask3_fmsubadd_ph, _mm_maskz_fmsubadd_ph;
    __m128h, __mmask8, "avx512fp16,avx512vl", packed128, 0x09, 0x89;
    "vfnmadd132ph / vfnmadd231ph", 0x9c, 0xbc;
    _mm_fnmadd_ph, _mm_mask_fnmadd_ph, _mm_mask3_fnmadd_ph, _mm_maskz_fnmadd_ph;
    __m128h, __mmask8, "avx512fp16,avx512vl", packed128, 0x09, 0x89;
    "vfnmsub132ph / vfnmsub231ph", 0x9e, 0xbe;
    _mm_fnmsub_ph, _mm_mask_fnmsub_ph, _mm_mask3_fnmsub_ph, _mm_maskz_fnmsub_ph;
    __m256h, __mmask16, "avx512fp16,avx512vl", packed256, 0x29, 0xa9;
    "vfmadd132ph / vfmadd231ph", 0x98, 0xb8;
    _mm256_fmadd_ph, _mm256_mask_fmadd_ph, _mm256_mask3_fmadd_ph, _mm256_maskz_fmadd_ph;
    __m256h, __mmask16, "avx512fp16,avx512vl", packed256, 0x29, 0xa9;
    "vfmaddsub132ph / vfmaddsub231ph", 0x96, 0xb6;
    _mm256_fmaddsub_ph, _mm256_mask_fmaddsub_ph, _mm256_mask3_fmaddsub_ph, _mm256_maskz_fmaddsub_ph;
    __m256h, __mmask16, "avx512fp16,avx512vl", packed256, 0x29, 0xa9;
    "vfmsub132ph / vfmsub231ph", 0x9a, 0xba;
    _mm256_fmsub_ph, _mm256_mask_fmsub_ph, _mm256_mask3_fmsub_ph, _mm256_maskz_fmsub_ph;
    __m256h, __mmask16, "avx512fp16,avx512vl", packed256, 0x29, 0xa9;
    "vfmsubadd132ph / vfmsubadd231ph", 0x97, 0xb7;
    _mm256_fmsubadd_ph, _mm256_mask_fmsubadd_ph, _mm256_mask3_fmsubadd_ph, _mm256_maskz_fmsubadd_ph;
    __m256h, __mmask16, "avx512fp16,avx512vl", packed256, 0x29, 0xa9;
    "vfnmadd132ph / vfnmadd231ph", 0x9c, 0xbc;
    _mm256_fnmadd_ph, _mm256_mask_fnmadd_ph, _mm256_mask3_fnmadd_ph, _mm256_maskz_fnmadd_ph;
    __m256h, __mmask16, "avx512fp16,avx512vl", packed256, 0x29, 0xa9;
    "vfnmsub132ph / vfnmsub231ph", 0x9e, 0xbe;
    _mm256_fnmsub_ph, _mm256_mask_fnmsub_ph, _mm256_mask3_fnmsub_ph, _mm256_maskz_fnmsub_ph;
    __m512h, __mmask32, "avx512fp16", packed512, 0x49, 0xc9;
    "vfmadd132ph / vfmadd231ph", 0x98, 0xb8;
    _mm512_fmadd_ph, _mm512_mask_fmadd_ph, _mm512_mask3_fmadd_ph, _mm512_maskz_fmadd_ph;
    __m512h, __mmask32, "avx512fp16", packed512, 0x49, 0xc9;
    "vfmadd132ph / vfmadd231ph", 0x98, 0xb8;
    [ROUNDING; 3, 4]
    _mm512_fmadd_round_ph, _mm512_mask_fmadd_round_ph, _mm512_mask3_fmadd_round_ph, _mm512_maskz_fmadd_round_ph;
    __m512h, __mmask32, "avx512fp16", packed512, 0x49, 0xc9;
    "vfmaddsub132ph / vfmaddsub231ph", 0x96, 0xb6;
    _mm512_fmaddsub_ph, _mm512_mask_fmaddsub_ph, _mm512_mask3_fmaddsub_ph, _mm512_maskz_fmaddsub_ph;
    __m512h, __mmask32, "avx512fp16", packed512, 0x49, 0xc9;
    "vfmaddsub132ph / vfmaddsub231ph", 0x96, 0xb6;
    [ROUNDING; 3, 4]
    _mm512_fmaddsub_round_ph, _mm512_mask_fmaddsub_round_ph, _mm512_mask3_fmaddsub_round_ph, _mm512_maskz_fmaddsub_round_ph;
    __m512h, __mmask32, "avx512fp16", packed512, 0x49, 0xc9;
    "vfmsub132ph / vfmsub231ph", 0x9a, 0xba;
    _mm512_fmsub_ph, _mm512_mask_fmsub_ph, _mm512_mask3_fmsub_ph, _mm512_maskz_fmsub_ph;
    __m512h, __mmask32, "avx512fp16", packed512, 0x49, 0xc9;
    "vfmsub132ph / vfmsub231ph", 0x9a, 0xba;
    [ROUNDING; 3, 4]
    _mm512_fmsub_round_ph, _mm512_mask_fmsub_round_ph, _mm512_mask3_fmsub_round_ph, _mm512_maskz_fmsub_round_ph;
    __m512h, __mmask32, "avx512fp16", packed512, 0x49, 0xc9;
    "vfmsubadd132ph / vfmsubadd231ph", 0x97, 0xb7;
    _mm512_fmsubadd_ph, _mm512_mask_fmsubadd_ph, _mm512_mask3_fmsubadd_ph, _mm512_maskz_fmsubadd_ph;
    __m512h, __mmask32, "avx512fp16", packed512, 0x49, 0xc9;
    "vfmsubadd132ph / vfmsubadd231ph", 0x97, 0xb7;
    [ROUNDING; 3, 4]
    _mm512_fmsubadd_round_ph, _mm512_mask_fmsubadd_round_ph, _mm512_mask3_fmsubadd_round_ph, _mm512_maskz_fmsubadd_round_ph;
    __m512h, __mmask32, "avx512fp16", packed512, 0x49, 0xc9;
    "vfnmadd132ph / vfnmadd231ph", 0x9c, 0xbc;
    _mm512_fnmadd_ph, _mm512_mask_fnmadd_ph, _mm512_mask3_fnmadd_ph, _mm512_maskz_fnmadd_ph;
    __m512h, __mmask32, "avx512fp16", packed512, 0x49, 0xc9;
    "vfnmadd132ph / vfnmadd231ph", 0x9c, 0xbc;
    [ROUNDING; 3, 4]
    _mm512_fnmadd_round_ph, _mm512_mask_fnmadd_round_ph, _mm512_mask3_fnmadd_round_ph, _mm512_maskz_fnmadd_round_ph;
    __m512h, __mmask32, "avx512fp16", packed512, 0x49, 0xc9;
    "vfnmsub132ph / vfnmsub231ph", 0x9e, 0xbe;
    _mm512_fnmsub_ph, _mm512_mask_fnmsub_ph, _mm512_mask3_fnmsub_ph, _mm512_maskz_fnmsub_ph;
    __m512h, __mmask32, "avx512fp16", packed512, 0x49, 0xc9;
    "vfnmsub132ph / vfnmsub231ph", 0x9e, 0xbe;
    [ROUNDING; 3, 4]
    _mm512_fnmsub_round_ph, _mm512_mask_fnmsub_round_ph, _mm512_mask3_fnmsub_round_ph, _mm512_maskz_fnmsub_round_ph;
}

scalar_half_fused! {
    "vfmadd132sh", 0x99;
    _mm_fmadd_sh, _mm_mask_fmadd_sh, _mm_mask3_fmadd_sh, _mm_maskz_fmadd_sh;
    "vfmadd132sh", 0x99;
    [ROUNDING; 3, 4]
    _mm_fmadd_round_sh, _mm_mask_fmadd_round_sh, _mm_mask3_fmadd_round_sh, _mm_maskz_fmadd_round_sh;
    "vfmsub132sh", 0x9b;
    _mm_fmsub_sh, _mm_mask_fmsub_sh, _mm_mask3_fmsub_sh, _mm_maskz_fmsub_sh;
    "vfmsub132sh", 0x9b;
    [ROUNDING; 3, 4]
    _mm_fmsub_round_sh, _mm_mask_fmsub_round_sh, _mm_mask3_fmsub_round_sh, _mm_maskz_fmsub_round_sh;
    "vfnmadd132sh", 0x9d;
    _mm_fnmadd_sh, _mm_mask_fnmadd_sh, _mm_mask3_fnmadd_sh, _mm_maskz_fnmadd_sh;
    "vfnmadd132sh", 0x9d;
    [ROUNDING; 3, 4]
    _mm_fnmadd_round_sh, _mm_mask_fnmadd_round_sh, _mm_mask3_fnmadd_round_sh, _mm_maskz_fnmadd_round_sh;
    "vfnmsub132sh", 0x9f;
    _mm_fnmsub_sh, _mm_mask_fnmsub_sh, _mm_mask3_fnmsub_sh, _mm_maskz_fnmsub_sh;
    "vfnmsub132sh", 0x9f;
    [ROUNDING; 3, 4]
    _mm_fnmsub_round_sh, _mm_mask_fnmsub_round_sh, _mm_mask3_fnmsub_round_sh, _mm_maskz_fnmsub_round_sh;
}

mod complex;
pub use complex::*;
mod compare;
pub use compare::*;
mod conversion;
pub use conversion::*;
mod scalar_conversion;
pub use scalar_conversion::*;
