//! x86 conversions between packed binary16, bfloat16, and wider lane types.
use super::{__m128h, __m256h, __m512h, __mmask8, __mmask16, __mmask32};
use super::super::{
    __m128, __m128bh, __m128d, __m128i, __m256, __m256bh, __m256d, __m256i, __m512, __m512bh,
    __m512d, __m512i,
};
use crate::{arch::asm, mem::transmute};

macro_rules! vector_conversion {
    ($result:expr, $to:tt, $mask:expr, $value:expr, $from:tt;
        $p0:expr, $p1:expr, $p2:expr, $opcode:expr) => {{
        let mut result = $result;
        let value = $value;
        // SAFETY: the source and destination widths match the vector types.
        // The instruction saves and restores k1 and uses the declared registers.
        unsafe {
            asm!(
                load_v0_from_rdi!($to),
                load_v2_from_rsi!($from),
                ".byte 0xc4, 0xe1, 0xfb, 0x93, 0xc1", // kmovq rax, k1
                ".byte 0xc5, 0xfb, 0x92, 0xc9", // kmovd k1, ecx
                ".byte 0x62, {p0}, {p1}, {p2}, {opcode}, 0xc2", // convert v0{k1}, v2
                ".byte 0xc4, 0xe1, 0xfb, 0x92, 0xc8", // kmovq k1, rax
                store_v0_to_rdi!($to),
                p0 = const $p0, p1 = const $p1, p2 = const $p2, opcode = const $opcode,
                in("rdi") &raw mut result, in("rsi") &raw const value, in("ecx") $mask as u32,
                out("rax") _, out("xmm0") _, out("xmm2") _, options(nostack, preserves_flags),
            );
        }
        result
    }};
}

macro_rules! unmasked_conversion {
    ($result:expr, $to:tt, $value:expr, $from:tt; $instruction:literal $(, $immediate:ident)?) => {{
        let mut result = $result;
        let value = $value;
        // SAFETY: RSI points to the initialized input vector and RDI to the full output vector.
        unsafe {
            asm!(
                load_v2_from_rsi!($from),
                $instruction,
                store_v0_to_rdi!($to),
                $(immediate = const $immediate,)?
                in("rdi") &raw mut result, in("rsi") &raw const value,
                out("xmm0") _, out("xmm2") _, options(nostack, preserves_flags),
            );
        }
        result
    }};
}

packed_half_kernels! {
    packed_bfloat128, __m128, "avx512bf16,avx512vl", 0x08;
    packed_bfloat256, __m256, "avx512bf16,avx512vl", 0x28;
    packed_bfloat512, __m512, "avx512bf16,avx512f", 0x48;
}

macro_rules! bfloat_binary_operations {
    ($($vec:ident, $bf:ident, $lanes:literal, $mask:ty, $pair_mask:ty, $feature:literal, $kernel:ident, $size:literal, $size_zero:literal;
        $convert:ident, $convert_merge:ident, $convert_zero:ident;
        $dot:ident, $dot_merge:ident, $dot_zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $convert(a: $vec, b: $vec) -> $bf {
            $convert_merge($bf([0; $lanes]), !0, a, b)
        }

        #[target_feature(enable = $feature)]
        pub fn $convert_merge(source: $bf, mask: $pair_mask, a: $vec, b: $vec) -> $bf {
            // SAFETY: the vector types have equal sizes and accept every initialized bit pattern.
            unsafe { transmute($kernel::<0xf2, 0x77, 0x72, $size>(transmute(source), mask as u32, a, b)) }
        }

        #[target_feature(enable = $feature)]
        pub fn $convert_zero(mask: $pair_mask, a: $vec, b: $vec) -> $bf {
            $convert_merge($bf([0; $lanes]), mask, a, b)
        }

        #[target_feature(enable = $feature)]
        pub fn $dot(source: $vec, a: $bf, b: $bf) -> $vec {
            $dot_merge(source, !0, a, b)
        }

        #[target_feature(enable = $feature)]
        pub fn $dot_merge(source: $vec, mask: $mask, a: $bf, b: $bf) -> $vec {
            // SAFETY: the vector types have equal sizes and accept every initialized bit pattern.
            unsafe { $kernel::<0xf2, 0x76, 0x52, $size>(source, mask as u32, transmute(a), transmute(b)) }
        }

        #[target_feature(enable = $feature)]
        pub fn $dot_zero(mask: $mask, source: $vec, a: $bf, b: $bf) -> $vec {
            // SAFETY: the vector types have equal sizes and accept every initialized bit pattern.
            unsafe { $kernel::<0xf2, 0x76, 0x52, $size_zero>(source, mask as u32, transmute(a), transmute(b)) }
        }
    )+};
}

macro_rules! avx_ne_convert_narrow {
    ($($name:ident, $vec:ident, $from:tt, $length:literal;)+) => {$(
        #[target_feature(enable = "avxneconvert")]
        pub fn $name(value: $vec) -> __m128bh {
            let mut result = __m128bh([0; 8]);
            // SAFETY: the source and destination pointers each cover a full vector.
            unsafe {
                asm!(
                    load_v2_from_rsi!($from),
                    ".byte 0xc4, 0xe2, {encoding}, 0x72, 0xc2", // vcvtneps2bf16 xmm0, v2
                    store_v0_to_rdi!(128),
                    encoding = const $length,
                    in("rdi") &raw mut result, in("rsi") &raw const value,
                    out("xmm0") _, out("xmm2") _, options(nostack, preserves_flags),
                );
            }
            result
        }
    )+};
}

avx_ne_convert_narrow! {
    _mm_cvtneps_avx_pbh, __m128, 128, 0x7a;
    _mm256_cvtneps_avx_pbh, __m256, 256, 0x7e;
}

bfloat_binary_operations! {
    __m128, __m128bh, 8, __mmask8, __mmask8, "avx512bf16,avx512vl", packed_bfloat128, 0x09, 0x89;
    _mm_cvtne2ps_pbh, _mm_mask_cvtne2ps_pbh, _mm_maskz_cvtne2ps_pbh;
    _mm_dpbf16_ps, _mm_mask_dpbf16_ps, _mm_maskz_dpbf16_ps;
    __m256, __m256bh, 16, __mmask8, __mmask16, "avx512bf16,avx512vl", packed_bfloat256, 0x29, 0xa9;
    _mm256_cvtne2ps_pbh, _mm256_mask_cvtne2ps_pbh, _mm256_maskz_cvtne2ps_pbh;
    _mm256_dpbf16_ps, _mm256_mask_dpbf16_ps, _mm256_maskz_dpbf16_ps;
    __m512, __m512bh, 32, __mmask16, __mmask32, "avx512bf16,avx512f", packed_bfloat512, 0x49, 0xc9;
    _mm512_cvtne2ps_pbh, _mm512_mask_cvtne2ps_pbh, _mm512_maskz_cvtne2ps_pbh;
    _mm512_dpbf16_ps, _mm512_mask_dpbf16_ps, _mm512_maskz_dpbf16_ps;
}

macro_rules! conversion_encoding {
    ([], $size:literal) => { $size };
    ([embedded $control:ident], $size:literal) => {
        const { if $control == 4 { $size } else { 0x19 | (($control - 8) << 5) } }
    };
    ([exceptions $control:ident], $size:literal) => {
        const { if $control == 4 { $size } else { 0x19 } }
    };
}

macro_rules! half_vector_conversions {
    ($($input:ident $from:tt, $output:ident $to:tt, [$zero_lane:literal; $lanes:literal], $mask:ty, $feature:literal;
        $mnemonic:literal, $p0:literal, $p1:literal, $size:literal, $opcode:literal;
        $([$mode:ident $control:ident; $i:literal, $j:literal, $k:literal])?
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($i)])?
        pub fn $plain $(<const $control: i32>)? (value: $input) -> $output {
            $(check_rounding!($mode, $control);)?
            vector_conversion!($output([$zero_lane; $lanes]), $to, u32::MAX, value, $from;
                $p0, $p1, conversion_encoding!([$($mode $control)?], $size), $opcode)
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($j)])?
        pub fn $merge $(<const $control: i32>)? (source: $output, mask: $mask, value: $input) -> $output {
            $(check_rounding!($mode, $control);)?
            vector_conversion!(source, $to, mask, value, $from;
                $p0, $p1, conversion_encoding!([$($mode $control)?], $size), $opcode)
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($k)])?
        pub fn $zero $(<const $control: i32>)? (mask: $mask, value: $input) -> $output {
            $(check_rounding!($mode, $control);)?
            vector_conversion!($output([$zero_lane; $lanes]), $to, mask, value, $from;
                $p0, $p1, conversion_encoding!([$($mode $control)?], $size), $opcode)
        }
    )+};
}

macro_rules! f16c_widen {
    ($($name:ident, $vec:ident $to:tt, $count:literal, $instruction:literal;)+) => {$(
        #[target_feature(enable = "f16c")]
        pub fn $name(value: __m128i) -> $vec {
            unmasked_conversion!($vec([0.0; $count]), $to, value, 128; $instruction)
        }
    )+};
}

f16c_widen! {
    _mm_cvtph_ps, __m128 128, 4, ".byte 0xc4, 0xe2, 0x79, 0x13, 0xc2";
    _mm256_cvtph_ps, __m256 256, 8, ".byte 0xc4, 0xe2, 0x7d, 0x13, 0xc2";
}

#[target_feature(enable = "avx512f")]
#[rustc_legacy_const_generics(1)]
pub fn _mm512_cvt_roundph_ps<const SAE: i32>(value: __m256i) -> __m512 {
    check_rounding!(exceptions, SAE);
    if SAE == 8 {
        unmasked_conversion!(__m512([0.0; 16]), 512, value, 256; ".byte 0x62, 0xf2, 0x7d, 0x18, 0x13, 0xc2")
    } else {
        unmasked_conversion!(__m512([0.0; 16]), 512, value, 256; ".byte 0x62, 0xf2, 0x7d, 0x48, 0x13, 0xc2")
    }
}

#[target_feature(enable = "avx512f")]
pub fn _mm512_cvtph_ps(value: __m256i) -> __m512 {
    _mm512_cvt_roundph_ps::<4>(value)
}

macro_rules! legacy_widen_masks {
    ($($input:ident, $input_lanes:literal, $vec:ident, $count:literal, $mask:ty, $feature:literal;
        $plain:ident, $merge:ident, $zero:ident $([$sae:ident; $merge_pos:literal, $zero_pos:literal])?;)+) => {$(
        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($merge_pos)])?
        pub fn $merge $(<const $sae: i32>)? (source: $vec, mask: $mask, value: $input) -> $vec {
            // SAFETY: the arrays cover the complete initialized vector.
            let mut lanes: [u16; $input_lanes] = unsafe { transmute(value) };
            // Zeroing masked inputs before conversion also suppresses their exceptions.
            for i in 0..$count {
                if (mask >> i) & 1 == 0 {
                    lanes[i] = 0;
                }
            }
            // SAFETY: the initialized array has the same size as the input vector.
            let mut result = $plain $(::<$sae>)? (unsafe { transmute(lanes) });
            for i in 0..$count {
                if (mask >> i) & 1 == 0 {
                    result.0[i] = source.0[i];
                }
            }
            result
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($zero_pos)])?
        pub fn $zero $(<const $sae: i32>)? (mask: $mask, value: $input) -> $vec {
            $merge $(::<$sae>)? ($vec([0.0; $count]), mask, value)
        }
    )+};
}

legacy_widen_masks! {
    __m128i, 8, __m128, 4, __mmask8, "avx512f,avx512vl";
    _mm_cvtph_ps, _mm_mask_cvtph_ps, _mm_maskz_cvtph_ps;
    __m128i, 8, __m256, 8, __mmask8, "avx512f,avx512vl";
    _mm256_cvtph_ps, _mm256_mask_cvtph_ps, _mm256_maskz_cvtph_ps;
    __m256i, 16, __m512, 16, __mmask16, "avx512f";
    _mm512_cvtph_ps, _mm512_mask_cvtph_ps, _mm512_maskz_cvtph_ps;
    __m256i, 16, __m512, 16, __mmask16, "avx512f";
    _mm512_cvt_roundph_ps, _mm512_mask_cvt_roundph_ps, _mm512_maskz_cvt_roundph_ps [SAE; 3, 2];
}

macro_rules! check_f16c_rounding {
    (ordinary, $imm:ident) => { const { assert!($imm >= 0 && $imm < 5); } };
    (extended, $imm:ident) => { const { assert!($imm & 7 < 5 && $imm & !15 == 0); } };
}

macro_rules! legacy_narrow {
    ($($name:ident, $input:ident $from:tt, $output:ident $to:tt, $bytes:literal,
        $feature:literal, $mode:ident, $instruction:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(1)]
        pub fn $name<const IMM: i32>(value: $input) -> $output {
            check_f16c_rounding!($mode, IMM);
            unmasked_conversion!($output([0; $bytes]), $to, value, $from; $instruction, IMM)
        }
    )+};
}

legacy_narrow! {
    _mm_cvtps_ph, __m128 128, __m128i 128, 16, "f16c", ordinary, ".byte 0xc4, 0xe3, 0x79, 0x1d, 0xd0, {immediate}";
    _mm256_cvtps_ph, __m256 256, __m128i 128, 16, "f16c", ordinary, ".byte 0xc4, 0xe3, 0x7d, 0x1d, 0xd0, {immediate}";
    _mm512_cvtps_ph, __m512 512, __m256i 256, 32, "avx512f", extended, ".byte 0x62, 0xf3, 0x7d, 0x48, 0x1d, 0xd0, {immediate}";
}

macro_rules! legacy_narrow_masks {
    ($($input:ident, $count:literal, $output:ident, $lanes:literal, $bytes:literal, $mask:ty, $feature:literal;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3)]
        pub fn $merge<const IMM: i32>(source: $output, mask: $mask, mut value: $input) -> $output {
            for i in 0..$count {
                if (mask >> i) & 1 == 0 {
                    value.0[i] = 0.0;
                }
            }
            // SAFETY: the arrays and vectors have equal size and fully initialized bits.
            unsafe {
                let mut result: [u16; $lanes] = transmute($plain::<IMM>(value));
                let source: [u16; $lanes] = transmute(source);
                for i in 0..$count {
                    if (mask >> i) & 1 == 0 {
                        result[i] = source[i];
                    }
                }
                transmute(result)
            }
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $zero<const IMM: i32>(mask: $mask, value: $input) -> $output {
            $merge::<IMM>($output([0; $bytes]), mask, value)
        }
    )+};
}

legacy_narrow_masks! {
    __m128, 4, __m128i, 8, 16, __mmask8, "avx512f,avx512vl";
    _mm_cvtps_ph, _mm_mask_cvtps_ph, _mm_maskz_cvtps_ph;
    __m256, 8, __m128i, 8, 16, __mmask8, "avx512f,avx512vl";
    _mm256_cvtps_ph, _mm256_mask_cvtps_ph, _mm256_maskz_cvtps_ph;
    __m512, 16, __m256i, 16, 32, __mmask16, "avx512f";
    _mm512_cvtps_ph, _mm512_mask_cvtps_ph, _mm512_maskz_cvtps_ph;
}

pub use _mm_mask_cvtps_ph as _mm_mask_cvt_roundps_ph;
pub use _mm_maskz_cvtps_ph as _mm_maskz_cvt_roundps_ph;
pub use _mm256_mask_cvtps_ph as _mm256_mask_cvt_roundps_ph;
pub use _mm256_maskz_cvtps_ph as _mm256_maskz_cvt_roundps_ph;
pub use _mm512_cvtps_ph as _mm512_cvt_roundps_ph;
pub use _mm512_mask_cvtps_ph as _mm512_mask_cvt_roundps_ph;
pub use _mm512_maskz_cvtps_ph as _mm512_maskz_cvt_roundps_ph;

macro_rules! narrow_bfloat {
    ($($vec:ident $from:tt, $bf:ident $to:tt, $count:literal, $mask:ty, $feature:literal, $size:literal;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(value: $vec) -> $bf {
            $merge($bf([0; $count]), !0, value)
        }

        #[target_feature(enable = $feature)]
        pub fn $merge(source: $bf, mask: $mask, value: $vec) -> $bf {
            vector_conversion!(source, $to, mask, value, $from; 0xf2, 0x7e, $size, 0x72)
        }

        #[target_feature(enable = $feature)]
        pub fn $zero(mask: $mask, value: $vec) -> $bf {
            $merge($bf([0; $count]), mask, value)
        }
    )+};
}

macro_rules! widen_bfloat {
    ($($bf:ident, $vec:ident, $count:literal, $mask:ty, $feature:literal;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(value: $bf) -> $vec {
            $merge($vec([0.0; $count]), !0, value)
        }

        #[target_feature(enable = $feature)]
        pub fn $merge(mut source: $vec, mask: $mask, value: $bf) -> $vec {
            for i in 0..$count {
                if (mask >> i) & 1 != 0 {
                    source.0[i] = f32::from_bits((value.0[i] as u32) << 16);
                }
            }
            source
        }

        #[target_feature(enable = $feature)]
        pub fn $zero(mask: $mask, value: $bf) -> $vec {
            $merge($vec([0.0; $count]), mask, value)
        }
    )+};
}

macro_rules! avx_ne_convert_load {
    ($($name:ident, $input:ty, $vec:ident, $count:literal, $load:literal, $width:tt;)+) => {$(
        #[target_feature(enable = "avxneconvert")]
        pub unsafe fn $name(address: *const $input) -> $vec {
            let mut result = $vec([0.0; $count]);
            // SAFETY: the caller provides a readable vector at this address.
            // RSI holds that pointer and RDI points to a full-width destination.
            unsafe {
                asm!(
                    ".byte 0xc4, 0xe2, {encoding}, 0xb0, 0x06",
                    store_v0_to_rdi!($width),
                    encoding = const $load,
                    in("rdi") &raw mut result, in("rsi") address, out("xmm0") _,
                    options(nostack, preserves_flags),
                );
            }
            result
        }
    )+};
}

avx_ne_convert_load! {
    _mm_cvtneebf16_ps, __m128bh, __m128, 4, 0x7a, 128;
    _mm_cvtneobf16_ps, __m128bh, __m128, 4, 0x7b, 128;
    _mm_cvtneeph_ps, __m128h, __m128, 4, 0x79, 128;
    _mm_cvtneoph_ps, __m128h, __m128, 4, 0x78, 128;
    _mm256_cvtneebf16_ps, __m256bh, __m256, 8, 0x7e, 256;
    _mm256_cvtneobf16_ps, __m256bh, __m256, 8, 0x7f, 256;
    _mm256_cvtneeph_ps, __m256h, __m256, 8, 0x7d, 256;
    _mm256_cvtneoph_ps, __m256h, __m256, 8, 0x7c, 256;
}

narrow_bfloat! {
    __m128 128, __m128bh 128, 8, __mmask8, "avx512bf16,avx512vl", 0x09;
    _mm_cvtneps_pbh, _mm_mask_cvtneps_pbh, _mm_maskz_cvtneps_pbh;
    __m256 256, __m128bh 128, 8, __mmask8, "avx512bf16,avx512vl", 0x29;
    _mm256_cvtneps_pbh, _mm256_mask_cvtneps_pbh, _mm256_maskz_cvtneps_pbh;
    __m512 512, __m256bh 256, 16, __mmask16, "avx512bf16,avx512f", 0x49;
    _mm512_cvtneps_pbh, _mm512_mask_cvtneps_pbh, _mm512_maskz_cvtneps_pbh;
}

widen_bfloat! {
    __m128bh, __m128, 4, __mmask8, "avx512bf16,avx512vl";
    _mm_cvtpbh_ps, _mm_mask_cvtpbh_ps, _mm_maskz_cvtpbh_ps;
    __m128bh, __m256, 8, __mmask8, "avx512bf16,avx512vl";
    _mm256_cvtpbh_ps, _mm256_mask_cvtpbh_ps, _mm256_maskz_cvtpbh_ps;
    __m256bh, __m512, 16, __mmask16, "avx512bf16,avx512f";
    _mm512_cvtpbh_ps, _mm512_mask_cvtpbh_ps, _mm512_maskz_cvtpbh_ps;
}

half_vector_conversions! {
    __m128i 128, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtw2ph", 0xf5, 0x7e, 0x09, 0x7d;
    _mm_cvtepi16_ph, _mm_mask_cvtepi16_ph, _mm_maskz_cvtepi16_ph;
    __m128i 128, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtdq2ph", 0xf5, 0x7c, 0x09, 0x5b;
    _mm_cvtepi32_ph, _mm_mask_cvtepi32_ph, _mm_maskz_cvtepi32_ph;
    __m128i 128, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtqq2ph", 0xf5, 0xfc, 0x09, 0x5b;
    _mm_cvtepi64_ph, _mm_mask_cvtepi64_ph, _mm_maskz_cvtepi64_ph;
    __m128i 128, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtuw2ph", 0xf5, 0x7f, 0x09, 0x7d;
    _mm_cvtepu16_ph, _mm_mask_cvtepu16_ph, _mm_maskz_cvtepu16_ph;
    __m128i 128, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtudq2ph", 0xf5, 0x7f, 0x09, 0x7a;
    _mm_cvtepu32_ph, _mm_mask_cvtepu32_ph, _mm_maskz_cvtepu32_ph;
    __m128i 128, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtuqq2ph", 0xf5, 0xff, 0x09, 0x7a;
    _mm_cvtepu64_ph, _mm_mask_cvtepu64_ph, _mm_maskz_cvtepu64_ph;
    __m128d 128, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtpd2ph", 0xf5, 0xfd, 0x09, 0x5a;
    _mm_cvtpd_ph, _mm_mask_cvtpd_ph, _mm_maskz_cvtpd_ph;
    __m128h 128, __m128i 128, [0; 16], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2w", 0xf5, 0x7d, 0x09, 0x7d;
    _mm_cvtph_epi16, _mm_mask_cvtph_epi16, _mm_maskz_cvtph_epi16;
    __m128h 128, __m128i 128, [0; 16], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2dq", 0xf5, 0x7d, 0x09, 0x5b;
    _mm_cvtph_epi32, _mm_mask_cvtph_epi32, _mm_maskz_cvtph_epi32;
    __m128h 128, __m128i 128, [0; 16], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2qq", 0xf5, 0x7d, 0x09, 0x7b;
    _mm_cvtph_epi64, _mm_mask_cvtph_epi64, _mm_maskz_cvtph_epi64;
    __m128h 128, __m128i 128, [0; 16], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2uw", 0xf5, 0x7c, 0x09, 0x7d;
    _mm_cvtph_epu16, _mm_mask_cvtph_epu16, _mm_maskz_cvtph_epu16;
    __m128h 128, __m128i 128, [0; 16], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2udq", 0xf5, 0x7c, 0x09, 0x79;
    _mm_cvtph_epu32, _mm_mask_cvtph_epu32, _mm_maskz_cvtph_epu32;
    __m128h 128, __m128i 128, [0; 16], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2uqq", 0xf5, 0x7d, 0x09, 0x79;
    _mm_cvtph_epu64, _mm_mask_cvtph_epu64, _mm_maskz_cvtph_epu64;
    __m128h 128, __m128d 128, [0.0; 2], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2pd", 0xf5, 0x7c, 0x09, 0x5a;
    _mm_cvtph_pd, _mm_mask_cvtph_pd, _mm_maskz_cvtph_pd;
    __m128h 128, __m128i 128, [0; 16], __mmask8, "avx512fp16,avx512vl";
    "vcvttph2w", 0xf5, 0x7d, 0x09, 0x7c;
    _mm_cvttph_epi16, _mm_mask_cvttph_epi16, _mm_maskz_cvttph_epi16;
    __m128h 128, __m128i 128, [0; 16], __mmask8, "avx512fp16,avx512vl";
    "vcvttph2dq", 0xf5, 0x7e, 0x09, 0x5b;
    _mm_cvttph_epi32, _mm_mask_cvttph_epi32, _mm_maskz_cvttph_epi32;
    __m128h 128, __m128i 128, [0; 16], __mmask8, "avx512fp16,avx512vl";
    "vcvttph2qq", 0xf5, 0x7d, 0x09, 0x7a;
    _mm_cvttph_epi64, _mm_mask_cvttph_epi64, _mm_maskz_cvttph_epi64;
    __m128h 128, __m128i 128, [0; 16], __mmask8, "avx512fp16,avx512vl";
    "vcvttph2uw", 0xf5, 0x7c, 0x09, 0x7c;
    _mm_cvttph_epu16, _mm_mask_cvttph_epu16, _mm_maskz_cvttph_epu16;
    __m128h 128, __m128i 128, [0; 16], __mmask8, "avx512fp16,avx512vl";
    "vcvttph2udq", 0xf5, 0x7c, 0x09, 0x78;
    _mm_cvttph_epu32, _mm_mask_cvttph_epu32, _mm_maskz_cvttph_epu32;
    __m128h 128, __m128i 128, [0; 16], __mmask8, "avx512fp16,avx512vl";
    "vcvttph2uqq", 0xf5, 0x7d, 0x09, 0x78;
    _mm_cvttph_epu64, _mm_mask_cvttph_epu64, _mm_maskz_cvttph_epu64;
    __m128h 128, __m128 128, [0.0; 4], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2psx", 0xf6, 0x7d, 0x09, 0x13;
    _mm_cvtxph_ps, _mm_mask_cvtxph_ps, _mm_maskz_cvtxph_ps;
    __m128 128, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtps2phx", 0xf5, 0x7d, 0x09, 0x1d;
    _mm_cvtxps_ph, _mm_mask_cvtxps_ph, _mm_maskz_cvtxps_ph;
    __m256i 256, __m256h 256, [0; 16], __mmask16, "avx512fp16,avx512vl";
    "vcvtw2ph", 0xf5, 0x7e, 0x29, 0x7d;
    _mm256_cvtepi16_ph, _mm256_mask_cvtepi16_ph, _mm256_maskz_cvtepi16_ph;
    __m256i 256, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtdq2ph", 0xf5, 0x7c, 0x29, 0x5b;
    _mm256_cvtepi32_ph, _mm256_mask_cvtepi32_ph, _mm256_maskz_cvtepi32_ph;
    __m256i 256, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtqq2ph", 0xf5, 0xfc, 0x29, 0x5b;
    _mm256_cvtepi64_ph, _mm256_mask_cvtepi64_ph, _mm256_maskz_cvtepi64_ph;
    __m256i 256, __m256h 256, [0; 16], __mmask16, "avx512fp16,avx512vl";
    "vcvtuw2ph", 0xf5, 0x7f, 0x29, 0x7d;
    _mm256_cvtepu16_ph, _mm256_mask_cvtepu16_ph, _mm256_maskz_cvtepu16_ph;
    __m256i 256, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtudq2ph", 0xf5, 0x7f, 0x29, 0x7a;
    _mm256_cvtepu32_ph, _mm256_mask_cvtepu32_ph, _mm256_maskz_cvtepu32_ph;
    __m256i 256, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtuqq2ph", 0xf5, 0xff, 0x29, 0x7a;
    _mm256_cvtepu64_ph, _mm256_mask_cvtepu64_ph, _mm256_maskz_cvtepu64_ph;
    __m256d 256, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtpd2ph", 0xf5, 0xfd, 0x29, 0x5a;
    _mm256_cvtpd_ph, _mm256_mask_cvtpd_ph, _mm256_maskz_cvtpd_ph;
    __m256h 256, __m256i 256, [0; 32], __mmask16, "avx512fp16,avx512vl";
    "vcvtph2w", 0xf5, 0x7d, 0x29, 0x7d;
    _mm256_cvtph_epi16, _mm256_mask_cvtph_epi16, _mm256_maskz_cvtph_epi16;
    __m128h 128, __m256i 256, [0; 32], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2dq", 0xf5, 0x7d, 0x29, 0x5b;
    _mm256_cvtph_epi32, _mm256_mask_cvtph_epi32, _mm256_maskz_cvtph_epi32;
    __m128h 128, __m256i 256, [0; 32], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2qq", 0xf5, 0x7d, 0x29, 0x7b;
    _mm256_cvtph_epi64, _mm256_mask_cvtph_epi64, _mm256_maskz_cvtph_epi64;
    __m256h 256, __m256i 256, [0; 32], __mmask16, "avx512fp16,avx512vl";
    "vcvtph2uw", 0xf5, 0x7c, 0x29, 0x7d;
    _mm256_cvtph_epu16, _mm256_mask_cvtph_epu16, _mm256_maskz_cvtph_epu16;
    __m128h 128, __m256i 256, [0; 32], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2udq", 0xf5, 0x7c, 0x29, 0x79;
    _mm256_cvtph_epu32, _mm256_mask_cvtph_epu32, _mm256_maskz_cvtph_epu32;
    __m128h 128, __m256i 256, [0; 32], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2uqq", 0xf5, 0x7d, 0x29, 0x79;
    _mm256_cvtph_epu64, _mm256_mask_cvtph_epu64, _mm256_maskz_cvtph_epu64;
    __m128h 128, __m256d 256, [0.0; 4], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2pd", 0xf5, 0x7c, 0x29, 0x5a;
    _mm256_cvtph_pd, _mm256_mask_cvtph_pd, _mm256_maskz_cvtph_pd;
    __m256h 256, __m256i 256, [0; 32], __mmask16, "avx512fp16,avx512vl";
    "vcvttph2w", 0xf5, 0x7d, 0x29, 0x7c;
    _mm256_cvttph_epi16, _mm256_mask_cvttph_epi16, _mm256_maskz_cvttph_epi16;
    __m128h 128, __m256i 256, [0; 32], __mmask8, "avx512fp16,avx512vl";
    "vcvttph2dq", 0xf5, 0x7e, 0x29, 0x5b;
    _mm256_cvttph_epi32, _mm256_mask_cvttph_epi32, _mm256_maskz_cvttph_epi32;
    __m128h 128, __m256i 256, [0; 32], __mmask8, "avx512fp16,avx512vl";
    "vcvttph2qq", 0xf5, 0x7d, 0x29, 0x7a;
    _mm256_cvttph_epi64, _mm256_mask_cvttph_epi64, _mm256_maskz_cvttph_epi64;
    __m256h 256, __m256i 256, [0; 32], __mmask16, "avx512fp16,avx512vl";
    "vcvttph2uw", 0xf5, 0x7c, 0x29, 0x7c;
    _mm256_cvttph_epu16, _mm256_mask_cvttph_epu16, _mm256_maskz_cvttph_epu16;
    __m128h 128, __m256i 256, [0; 32], __mmask8, "avx512fp16,avx512vl";
    "vcvttph2udq", 0xf5, 0x7c, 0x29, 0x78;
    _mm256_cvttph_epu32, _mm256_mask_cvttph_epu32, _mm256_maskz_cvttph_epu32;
    __m128h 128, __m256i 256, [0; 32], __mmask8, "avx512fp16,avx512vl";
    "vcvttph2uqq", 0xf5, 0x7d, 0x29, 0x78;
    _mm256_cvttph_epu64, _mm256_mask_cvttph_epu64, _mm256_maskz_cvttph_epu64;
    __m128h 128, __m256 256, [0.0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtph2psx", 0xf6, 0x7d, 0x29, 0x13;
    _mm256_cvtxph_ps, _mm256_mask_cvtxph_ps, _mm256_maskz_cvtxph_ps;
    __m256 256, __m128h 128, [0; 8], __mmask8, "avx512fp16,avx512vl";
    "vcvtps2phx", 0xf5, 0x7d, 0x29, 0x1d;
    _mm256_cvtxps_ph, _mm256_mask_cvtxps_ph, _mm256_maskz_cvtxps_ph;
    __m512i 512, __m512h 512, [0; 32], __mmask32, "avx512fp16";
    "vcvtw2ph", 0xf5, 0x7e, 0x49, 0x7d;
    _mm512_cvtepi16_ph, _mm512_mask_cvtepi16_ph, _mm512_maskz_cvtepi16_ph;
    __m512i 512, __m512h 512, [0; 32], __mmask32, "avx512fp16";
    "vcvtw2ph", 0xf5, 0x7e, 0x49, 0x7d;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvt_roundepi16_ph, _mm512_mask_cvt_roundepi16_ph, _mm512_maskz_cvt_roundepi16_ph;
    __m512i 512, __m256h 256, [0; 16], __mmask16, "avx512fp16";
    "vcvtdq2ph", 0xf5, 0x7c, 0x49, 0x5b;
    _mm512_cvtepi32_ph, _mm512_mask_cvtepi32_ph, _mm512_maskz_cvtepi32_ph;
    __m512i 512, __m256h 256, [0; 16], __mmask16, "avx512fp16";
    "vcvtdq2ph", 0xf5, 0x7c, 0x49, 0x5b;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvt_roundepi32_ph, _mm512_mask_cvt_roundepi32_ph, _mm512_maskz_cvt_roundepi32_ph;
    __m512i 512, __m128h 128, [0; 8], __mmask8, "avx512fp16";
    "vcvtqq2ph", 0xf5, 0xfc, 0x49, 0x5b;
    _mm512_cvtepi64_ph, _mm512_mask_cvtepi64_ph, _mm512_maskz_cvtepi64_ph;
    __m512i 512, __m128h 128, [0; 8], __mmask8, "avx512fp16";
    "vcvtqq2ph", 0xf5, 0xfc, 0x49, 0x5b;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvt_roundepi64_ph, _mm512_mask_cvt_roundepi64_ph, _mm512_maskz_cvt_roundepi64_ph;
    __m512i 512, __m512h 512, [0; 32], __mmask32, "avx512fp16";
    "vcvtuw2ph", 0xf5, 0x7f, 0x49, 0x7d;
    _mm512_cvtepu16_ph, _mm512_mask_cvtepu16_ph, _mm512_maskz_cvtepu16_ph;
    __m512i 512, __m512h 512, [0; 32], __mmask32, "avx512fp16";
    "vcvtuw2ph", 0xf5, 0x7f, 0x49, 0x7d;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvt_roundepu16_ph, _mm512_mask_cvt_roundepu16_ph, _mm512_maskz_cvt_roundepu16_ph;
    __m512i 512, __m256h 256, [0; 16], __mmask16, "avx512fp16";
    "vcvtudq2ph", 0xf5, 0x7f, 0x49, 0x7a;
    _mm512_cvtepu32_ph, _mm512_mask_cvtepu32_ph, _mm512_maskz_cvtepu32_ph;
    __m512i 512, __m256h 256, [0; 16], __mmask16, "avx512fp16";
    "vcvtudq2ph", 0xf5, 0x7f, 0x49, 0x7a;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvt_roundepu32_ph, _mm512_mask_cvt_roundepu32_ph, _mm512_maskz_cvt_roundepu32_ph;
    __m512i 512, __m128h 128, [0; 8], __mmask8, "avx512fp16";
    "vcvtuqq2ph", 0xf5, 0xff, 0x49, 0x7a;
    _mm512_cvtepu64_ph, _mm512_mask_cvtepu64_ph, _mm512_maskz_cvtepu64_ph;
    __m512i 512, __m128h 128, [0; 8], __mmask8, "avx512fp16";
    "vcvtuqq2ph", 0xf5, 0xff, 0x49, 0x7a;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvt_roundepu64_ph, _mm512_mask_cvt_roundepu64_ph, _mm512_maskz_cvt_roundepu64_ph;
    __m512d 512, __m128h 128, [0; 8], __mmask8, "avx512fp16";
    "vcvtpd2ph", 0xf5, 0xfd, 0x49, 0x5a;
    _mm512_cvtpd_ph, _mm512_mask_cvtpd_ph, _mm512_maskz_cvtpd_ph;
    __m512d 512, __m128h 128, [0; 8], __mmask8, "avx512fp16";
    "vcvtpd2ph", 0xf5, 0xfd, 0x49, 0x5a;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvt_roundpd_ph, _mm512_mask_cvt_roundpd_ph, _mm512_maskz_cvt_roundpd_ph;
    __m512h 512, __m512i 512, [0; 64], __mmask32, "avx512fp16";
    "vcvtph2w", 0xf5, 0x7d, 0x49, 0x7d;
    _mm512_cvtph_epi16, _mm512_mask_cvtph_epi16, _mm512_maskz_cvtph_epi16;
    __m512h 512, __m512i 512, [0; 64], __mmask32, "avx512fp16";
    "vcvtph2w", 0xf5, 0x7d, 0x49, 0x7d;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvt_roundph_epi16, _mm512_mask_cvt_roundph_epi16, _mm512_maskz_cvt_roundph_epi16;
    __m256h 256, __m512i 512, [0; 64], __mmask16, "avx512fp16";
    "vcvtph2dq", 0xf5, 0x7d, 0x49, 0x5b;
    _mm512_cvtph_epi32, _mm512_mask_cvtph_epi32, _mm512_maskz_cvtph_epi32;
    __m256h 256, __m512i 512, [0; 64], __mmask16, "avx512fp16";
    "vcvtph2dq", 0xf5, 0x7d, 0x49, 0x5b;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvt_roundph_epi32, _mm512_mask_cvt_roundph_epi32, _mm512_maskz_cvt_roundph_epi32;
    __m128h 128, __m512i 512, [0; 64], __mmask8, "avx512fp16";
    "vcvtph2qq", 0xf5, 0x7d, 0x49, 0x7b;
    _mm512_cvtph_epi64, _mm512_mask_cvtph_epi64, _mm512_maskz_cvtph_epi64;
    __m128h 128, __m512i 512, [0; 64], __mmask8, "avx512fp16";
    "vcvtph2qq", 0xf5, 0x7d, 0x49, 0x7b;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvt_roundph_epi64, _mm512_mask_cvt_roundph_epi64, _mm512_maskz_cvt_roundph_epi64;
    __m512h 512, __m512i 512, [0; 64], __mmask32, "avx512fp16";
    "vcvtph2uw", 0xf5, 0x7c, 0x49, 0x7d;
    _mm512_cvtph_epu16, _mm512_mask_cvtph_epu16, _mm512_maskz_cvtph_epu16;
    __m512h 512, __m512i 512, [0; 64], __mmask32, "avx512fp16";
    "vcvtph2uw", 0xf5, 0x7c, 0x49, 0x7d;
    [exceptions SAE; 1, 3, 2]
    _mm512_cvt_roundph_epu16, _mm512_mask_cvt_roundph_epu16, _mm512_maskz_cvt_roundph_epu16;
    __m256h 256, __m512i 512, [0; 64], __mmask16, "avx512fp16";
    "vcvtph2udq", 0xf5, 0x7c, 0x49, 0x79;
    _mm512_cvtph_epu32, _mm512_mask_cvtph_epu32, _mm512_maskz_cvtph_epu32;
    __m256h 256, __m512i 512, [0; 64], __mmask16, "avx512fp16";
    "vcvtph2udq", 0xf5, 0x7c, 0x49, 0x79;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvt_roundph_epu32, _mm512_mask_cvt_roundph_epu32, _mm512_maskz_cvt_roundph_epu32;
    __m128h 128, __m512i 512, [0; 64], __mmask8, "avx512fp16";
    "vcvtph2uqq", 0xf5, 0x7d, 0x49, 0x79;
    _mm512_cvtph_epu64, _mm512_mask_cvtph_epu64, _mm512_maskz_cvtph_epu64;
    __m128h 128, __m512i 512, [0; 64], __mmask8, "avx512fp16";
    "vcvtph2uqq", 0xf5, 0x7d, 0x49, 0x79;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvt_roundph_epu64, _mm512_mask_cvt_roundph_epu64, _mm512_maskz_cvt_roundph_epu64;
    __m128h 128, __m512d 512, [0.0; 8], __mmask8, "avx512fp16";
    "vcvtph2pd", 0xf5, 0x7c, 0x49, 0x5a;
    _mm512_cvtph_pd, _mm512_mask_cvtph_pd, _mm512_maskz_cvtph_pd;
    __m128h 128, __m512d 512, [0.0; 8], __mmask8, "avx512fp16";
    "vcvtph2pd", 0xf5, 0x7c, 0x49, 0x5a;
    [exceptions SAE; 1, 3, 2]
    _mm512_cvt_roundph_pd, _mm512_mask_cvt_roundph_pd, _mm512_maskz_cvt_roundph_pd;
    __m512h 512, __m512i 512, [0; 64], __mmask32, "avx512fp16";
    "vcvttph2w", 0xf5, 0x7d, 0x49, 0x7c;
    _mm512_cvttph_epi16, _mm512_mask_cvttph_epi16, _mm512_maskz_cvttph_epi16;
    __m512h 512, __m512i 512, [0; 64], __mmask32, "avx512fp16";
    "vcvttph2w", 0xf5, 0x7d, 0x49, 0x7c;
    [exceptions SAE; 1, 3, 2]
    _mm512_cvtt_roundph_epi16, _mm512_mask_cvtt_roundph_epi16, _mm512_maskz_cvtt_roundph_epi16;
    __m256h 256, __m512i 512, [0; 64], __mmask16, "avx512fp16";
    "vcvttph2dq", 0xf5, 0x7e, 0x49, 0x5b;
    _mm512_cvttph_epi32, _mm512_mask_cvttph_epi32, _mm512_maskz_cvttph_epi32;
    __m256h 256, __m512i 512, [0; 64], __mmask16, "avx512fp16";
    "vcvttph2dq", 0xf5, 0x7e, 0x49, 0x5b;
    [exceptions SAE; 1, 3, 2]
    _mm512_cvtt_roundph_epi32, _mm512_mask_cvtt_roundph_epi32, _mm512_maskz_cvtt_roundph_epi32;
    __m128h 128, __m512i 512, [0; 64], __mmask8, "avx512fp16";
    "vcvttph2qq", 0xf5, 0x7d, 0x49, 0x7a;
    _mm512_cvttph_epi64, _mm512_mask_cvttph_epi64, _mm512_maskz_cvttph_epi64;
    __m128h 128, __m512i 512, [0; 64], __mmask8, "avx512fp16";
    "vcvttph2qq", 0xf5, 0x7d, 0x49, 0x7a;
    [exceptions SAE; 1, 3, 2]
    _mm512_cvtt_roundph_epi64, _mm512_mask_cvtt_roundph_epi64, _mm512_maskz_cvtt_roundph_epi64;
    __m512h 512, __m512i 512, [0; 64], __mmask32, "avx512fp16";
    "vcvttph2uw", 0xf5, 0x7c, 0x49, 0x7c;
    _mm512_cvttph_epu16, _mm512_mask_cvttph_epu16, _mm512_maskz_cvttph_epu16;
    __m512h 512, __m512i 512, [0; 64], __mmask32, "avx512fp16";
    "vcvttph2uw", 0xf5, 0x7c, 0x49, 0x7c;
    [exceptions SAE; 1, 3, 2]
    _mm512_cvtt_roundph_epu16, _mm512_mask_cvtt_roundph_epu16, _mm512_maskz_cvtt_roundph_epu16;
    __m256h 256, __m512i 512, [0; 64], __mmask16, "avx512fp16";
    "vcvttph2udq", 0xf5, 0x7c, 0x49, 0x78;
    _mm512_cvttph_epu32, _mm512_mask_cvttph_epu32, _mm512_maskz_cvttph_epu32;
    __m256h 256, __m512i 512, [0; 64], __mmask16, "avx512fp16";
    "vcvttph2udq", 0xf5, 0x7c, 0x49, 0x78;
    [exceptions SAE; 1, 3, 2]
    _mm512_cvtt_roundph_epu32, _mm512_mask_cvtt_roundph_epu32, _mm512_maskz_cvtt_roundph_epu32;
    __m128h 128, __m512i 512, [0; 64], __mmask8, "avx512fp16";
    "vcvttph2uqq", 0xf5, 0x7d, 0x49, 0x78;
    _mm512_cvttph_epu64, _mm512_mask_cvttph_epu64, _mm512_maskz_cvttph_epu64;
    __m128h 128, __m512i 512, [0; 64], __mmask8, "avx512fp16";
    "vcvttph2uqq", 0xf5, 0x7d, 0x49, 0x78;
    [exceptions SAE; 1, 3, 2]
    _mm512_cvtt_roundph_epu64, _mm512_mask_cvtt_roundph_epu64, _mm512_maskz_cvtt_roundph_epu64;
    __m256h 256, __m512 512, [0.0; 16], __mmask16, "avx512fp16";
    "vcvtph2psx", 0xf6, 0x7d, 0x49, 0x13;
    _mm512_cvtxph_ps, _mm512_mask_cvtxph_ps, _mm512_maskz_cvtxph_ps;
    __m256h 256, __m512 512, [0.0; 16], __mmask16, "avx512fp16";
    "vcvtph2psx", 0xf6, 0x7d, 0x49, 0x13;
    [exceptions SAE; 1, 3, 2]
    _mm512_cvtx_roundph_ps, _mm512_mask_cvtx_roundph_ps, _mm512_maskz_cvtx_roundph_ps;
    __m512 512, __m256h 256, [0; 16], __mmask16, "avx512fp16";
    "vcvtps2phx", 0xf5, 0x7d, 0x49, 0x1d;
    _mm512_cvtxps_ph, _mm512_mask_cvtxps_ph, _mm512_maskz_cvtxps_ph;
    __m512 512, __m256h 256, [0; 16], __mmask16, "avx512fp16";
    "vcvtps2phx", 0xf5, 0x7d, 0x49, 0x1d;
    [embedded ROUNDING; 1, 3, 2]
    _mm512_cvtx_roundps_ph, _mm512_mask_cvtx_roundps_ph, _mm512_maskz_cvtx_roundps_ph;
}
