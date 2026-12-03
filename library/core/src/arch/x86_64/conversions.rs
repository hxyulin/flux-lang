//! Element conversions with explicit result lanes and masks.
pub use {
    _mm_cvtsd_si64 as _mm_cvtsd_si64x, _mm_cvtsi32_ss as _mm_cvt_si2ss,
    _mm_cvtsi64_sd as _mm_cvtsi64x_sd, _mm_cvtss_si32 as _mm_cvt_ss2si,
    _mm_cvttsd_si64 as _mm_cvttsd_si64x, _mm_cvttss_si32 as _mm_cvtt_ss2si,
};
use super::{
    __m128, __m128d, __m128i, __m256, __m256d, __m256i, __m512, __m512d, __m512i, __mmask8,
    __mmask16, __mmask32,
};
use crate::arch::asm;
use crate::mem::transmute;

use super::casts::{_mm512_castps512_ps256, _mm512_castsi512_si256, _mm512_zextps256_ps512};

macro_rules! convert_low_half {
    ($($plain:ident, $merge:ident, $input:ty, $low:ident, $convert:ident, $convert_mask:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        pub fn $plain(value: $input) -> __m512d {
            $convert($low(value))
        }

        #[target_feature(enable = "avx512f")]
        pub fn $merge(source: __m512d, mask: __mmask8, value: $input) -> __m512d {
            $convert_mask(source, mask, $low(value))
        }
    )+};
}

convert_low_half! {
    _mm512_cvtpslo_pd, _mm512_mask_cvtpslo_pd, __m512,
    _mm512_castps512_ps256, _mm512_cvtps_pd, _mm512_mask_cvtps_pd;
    _mm512_cvtepi32lo_pd, _mm512_mask_cvtepi32lo_pd, __m512i,
    _mm512_castsi512_si256, _mm512_cvtepi32_pd, _mm512_mask_cvtepi32_pd;
    _mm512_cvtepu32lo_pd, _mm512_mask_cvtepu32lo_pd, __m512i,
    _mm512_castsi512_si256, _mm512_cvtepu32_pd, _mm512_mask_cvtepu32_pd;
}

#[target_feature(enable = "avx512f")]
pub fn _mm512_cvtpd_pslo(value: __m512d) -> __m512 {
    _mm512_zextps256_ps512(_mm512_cvtpd_ps(value))
}

#[target_feature(enable = "avx512f")]
pub fn _mm512_mask_cvtpd_pslo(source: __m512, mask: __mmask8, value: __m512d) -> __m512 {
    let low = _mm512_castps512_ps256(source);
    _mm512_zextps256_ps512(_mm512_mask_cvtpd_ps(low, mask, value))
}

macro_rules! convert_lane {
    (cast, $value:expr, $input:ty, $output:ty) => { $value as $output };
    (signed, $value:expr, $input:ty, $output:ty) => {
        ($value).clamp(<$output>::MIN as $input, <$output>::MAX as $input) as $output
    };
    (unsigned, $value:expr, $input:ty, $output:ty) => {
        ($value).min(<$output>::MAX as $input) as $output
    };
    ($instruction:ident $(::<$control:ident>)?, $value:expr, $input:ty, $output:ty) => {
        $instruction $(::<$control>)? ($value)
    };
}

macro_rules! converted_lanes {
    ($value:expr, $input:ty, $source_count:literal, $output:ty, $result_count:literal,
        $active:literal; $op:ident $(, $control:ident)?; $mask:expr, $fallback:expr) => {{
        // SAFETY: the source lane array has the exact input vector layout.
        let source: [$input; $source_count] = unsafe { transmute($value) };
        let fallback: [$output; $result_count] = $fallback;
        // Narrowing instructions clear any unused upper lanes in the result.
        let mut lanes = [0 as $output; $result_count];
        for i in 0..$active {
            lanes[i] = if ($mask >> i) & 1 != 0 {
                convert_lane!($op $(::<$control>)?, source[i], $input, $output)
            } else {
                fallback[i]
            };
        }
        // SAFETY: the lane array initializes the complete result vector.
        unsafe { transmute(lanes) }
    }};
}

macro_rules! conversions {
    ($($input_vec:ty, $input:ty, $source_count:literal;
        $output_vec:ty, $output:ty, $result_count:literal;
        $active:literal, $mask:ty, $op:ident;
        $plain:ident, $feature:literal; $merge:ident, $zero:ident, $masked_feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(a: $input_vec) -> $output_vec {
            converted_lanes!(a, $input, $source_count, $output, $result_count,
                $active; $op; u64::MAX, [0 as $output; $result_count])
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $merge(source: $output_vec, mask: $mask, a: $input_vec) -> $output_vec {
            // SAFETY: source has the same layout as the result lane array.
            let fallback = unsafe { transmute(source) };
            converted_lanes!(a, $input, $source_count, $output, $result_count,
                $active; $op; mask as u64, fallback)
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $zero(mask: $mask, a: $input_vec) -> $output_vec {
            converted_lanes!(a, $input, $source_count, $output, $result_count,
                $active; $op; mask as u64, [0 as $output; $result_count])
        }
    )+};
}

macro_rules! unmasked_conversions {
    ($($input_vec:ty, $input:ty, $source_count:literal;
        $output_vec:ty, $output:ty, $result_count:literal;
        $active:literal, $op:ident; $name:ident, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $input_vec) -> $output_vec {
            converted_lanes!(a, $input, $source_count, $output, $result_count,
                $active; $op; u64::MAX, [0 as $output; $result_count])
        }
    )+};
}

macro_rules! convert_to_integer {
    ($($name:ident, $input:ty, $output:ty, $feature:literal, $instruction:literal;)+) => {$(
        #[inline]
        #[target_feature(enable = $feature)]
        fn $name(value: $input) -> $output {
            let result: $output;
            // SAFETY: the target feature supplies the conversion, with register-only operands.
            unsafe { asm!($instruction, lateout(reg) result, in(xmm_reg) value, options(nomem, nostack)) };
            result
        }
    )+};
}

convert_to_integer! {
    f32_to_i32, f32, i32, "sse", "cvtss2si {0:e}, {1:x}";
    f32_to_i64, f32, i64, "sse", "cvtss2si {0:r}, {1:x}";
    f64_to_i32, f64, i32, "sse2", "cvtsd2si {0:e}, {1:x}";
    f64_to_i64, f64, i64, "sse2", "cvtsd2si {0:r}, {1:x}";
    f32_trunc_i32, f32, i32, "sse", "cvttss2si {0:e}, {1:x}";
    f32_trunc_i64, f32, i64, "sse", "cvttss2si {0:r}, {1:x}";
    f64_trunc_i32, f64, i32, "sse2", "cvttsd2si {0:e}, {1:x}";
    f64_trunc_i64, f64, i64, "sse2", "cvttsd2si {0:r}, {1:x}";
    f32_to_u32, f32, u32, "avx512f", "vcvtss2usi {0:e}, {1:x}";
    f32_to_u64, f32, u64, "avx512f", "vcvtss2usi {0:r}, {1:x}";
    f64_to_u32, f64, u32, "avx512f", "vcvtsd2usi {0:e}, {1:x}";
    f64_to_u64, f64, u64, "avx512f", "vcvtsd2usi {0:r}, {1:x}";
    f32_trunc_u32, f32, u32, "avx512f", "vcvttss2usi {0:e}, {1:x}";
    f32_trunc_u64, f32, u64, "avx512f", "vcvttss2usi {0:r}, {1:x}";
    f64_trunc_u32, f64, u32, "avx512f", "vcvttsd2usi {0:e}, {1:x}";
    f64_trunc_u64, f64, u64, "avx512f", "vcvttsd2usi {0:r}, {1:x}";
}

macro_rules! convert_to_float {
    ($($name:ident, $input:ty, $output:ty, $feature:literal, $instruction:literal;)+) => {$(
        #[inline]
        #[target_feature(enable = $feature)]
        fn $name(value: $input) -> $output {
            let mut result: $output = 0.0;
            // SAFETY: both operands are registers and the target feature supplies the conversion.
            unsafe { asm!($instruction, inout(xmm_reg) result, in(reg) value, options(nomem, nostack)) };
            result
        }
    )+};
}

convert_to_float! {
    i32_to_f32, i32, f32, "sse", "cvtsi2ss {0:x}, {1:e}";
    i64_to_f32, i64, f32, "sse", "cvtsi2ss {0:x}, {1:r}";
    i32_to_f64, i32, f64, "sse2", "cvtsi2sd {0:x}, {1:e}";
    i64_to_f64, i64, f64, "sse2", "cvtsi2sd {0:x}, {1:r}";
    u32_to_f32, u32, f32, "avx512f", "vcvtusi2ss {0:x}, {0:x}, {1:e}";
    u64_to_f32, u64, f32, "avx512f", "vcvtusi2ss {0:x}, {0:x}, {1:r}";
    u32_to_f64, u32, f64, "avx512f", "vcvtusi2sd {0:x}, {0:x}, {1:e}";
    u64_to_f64, u64, f64, "avx512f", "vcvtusi2sd {0:x}, {0:x}, {1:r}";
}

macro_rules! scalar_integer_results {
    ($($name:ident, $vec:ty, $result:ty, $op:ident, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec) -> $result {
            $op(a.0[0])
        }
    )+};
}

macro_rules! scalar_float_resize {
    ($($vec:ident, $input_vec:ty, $output:ty, $count:literal, $feature:literal;
        $name:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(mut a: $vec, b: $input_vec) -> $vec {
            a.0[0] = b.0[0] as $output;
            a
        }

        #[target_feature(enable = "avx512f")]
        pub fn $merge(source: $vec, mask: __mmask8, mut a: $vec, b: $input_vec) -> $vec {
            a.0[0] = if mask & 1 != 0 { b.0[0] as $output } else { source.0[0] };
            a
        }

        #[target_feature(enable = "avx512f")]
        pub fn $zero(mask: __mmask8, a: $vec, b: $input_vec) -> $vec {
            $merge($vec([0.0; $count]), mask, a, b)
        }
    )+};
}

scalar_float_resize! {
    __m128, __m128d, f32, 4, "sse2"; _mm_cvtsd_ss, _mm_mask_cvtsd_ss, _mm_maskz_cvtsd_ss;
    __m128d, __m128, f64, 2, "sse2"; _mm_cvtss_sd, _mm_mask_cvtss_sd, _mm_maskz_cvtss_sd;
}

macro_rules! convert_int_instruction {
    ($opcode:literal, $decorator:literal, $value:ident, $result:ident, $width:literal) => {
        // SAFETY: the instruction uses only registers and its target feature is enabled.
        unsafe {
            asm!(concat!($opcode, " {0:", $width, "}, {1:x}", $decorator),
                lateout(reg) $result, in(xmm_reg) $value, options(nomem, nostack));
        }
    };
}

macro_rules! rounded_integer_instructions {
    ($($name:ident, $input:ty, $output:ty, $mode:ident, $opcode:literal, $width:literal;)+) => {$(
        #[inline]
        #[target_feature(enable = "avx512f")]
        fn $name<const CONTROL: i32>(value: $input) -> $output {
            let result: $output;
            rounding_instruction!($mode, CONTROL, convert_int_instruction, $opcode, value, result, $width);
            result
        }
    )+};
}

rounded_integer_instructions! {
    round_f32_i32, f32, i32, embedded, "vcvtss2si", "e";
    round_f32_i64, f32, i64, embedded, "vcvtss2si", "r";
    round_f64_i32, f64, i32, embedded, "vcvtsd2si", "e";
    round_f64_i64, f64, i64, embedded, "vcvtsd2si", "r";
    sae_f32_i32, f32, i32, exceptions, "vcvttss2si", "e";
    sae_f32_i64, f32, i64, exceptions, "vcvttss2si", "r";
    sae_f64_i32, f64, i32, exceptions, "vcvttsd2si", "e";
    sae_f64_i64, f64, i64, exceptions, "vcvttsd2si", "r";
    round_f32_u32, f32, u32, embedded, "vcvtss2usi", "e";
    round_f32_u64, f32, u64, embedded, "vcvtss2usi", "r";
    round_f64_u32, f64, u32, embedded, "vcvtsd2usi", "e";
    round_f64_u64, f64, u64, embedded, "vcvtsd2usi", "r";
    sae_f32_u32, f32, u32, exceptions, "vcvttss2usi", "e";
    sae_f32_u64, f32, u64, exceptions, "vcvttss2usi", "r";
    sae_f64_u32, f64, u32, exceptions, "vcvttsd2usi", "e";
    sae_f64_u64, f64, u64, exceptions, "vcvttsd2usi", "r";
}

macro_rules! convert_float_instruction {
    ($opcode:literal, $decorator:literal, $value:ident, $result:ident, $input_reg:ident, $width:literal) => {
        // SAFETY: the instruction uses only the declared registers and the enabled feature.
        unsafe {
            asm!(concat!($opcode, " {0:x}, {0:x}, {1:", $width, "}", $decorator),
                inout(xmm_reg) $result, in($input_reg) $value, options(nomem, nostack));
        }
    };
}

macro_rules! rounded_float_instructions {
    ($($name:ident, $input:ty, $output:ty, $mode:ident, $opcode:literal, $reg:ident, $width:literal;)+) => {$(
        #[inline]
        #[target_feature(enable = "avx512f")]
        fn $name<const CONTROL: i32>(value: $input) -> $output {
            let mut result: $output = 0.0;
            rounding_instruction!($mode, CONTROL, convert_float_instruction, $opcode, value, result, $reg, $width);
            result
        }
    )+};
}

rounded_float_instructions! {
    round_i32_f32, i32, f32, embedded, "vcvtsi2ss", reg, "e";
    round_i64_f32, i64, f32, embedded, "vcvtsi2ss", reg, "r";
    round_i64_f64, i64, f64, embedded, "vcvtsi2sd", reg, "r";
    round_u32_f32, u32, f32, embedded, "vcvtusi2ss", reg, "e";
    round_u64_f32, u64, f32, embedded, "vcvtusi2ss", reg, "r";
    round_u64_f64, u64, f64, embedded, "vcvtusi2sd", reg, "r";
    round_f64_f32, f64, f32, embedded, "vcvtsd2ss", xmm_reg, "x";
    sae_f32_f64, f32, f64, exceptions, "vcvtss2sd", xmm_reg, "x";
}

macro_rules! rounded_conversions {
    ($($input_vec:ty, $input:ty, $source_count:literal;
        $output_vec:ty, $output:ty, $result_count:literal;
        $active:literal, $mask:ty, $op:ident, $mode:ident, $feature:literal;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(1)]
        pub fn $plain<const CONTROL: i32>(a: $input_vec) -> $output_vec {
            check_rounding!($mode, CONTROL);
            converted_lanes!(a, $input, $source_count, $output, $result_count,
                $active; $op, CONTROL; u64::MAX, [0 as $output; $result_count])
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3)]
        pub fn $merge<const CONTROL: i32>(source: $output_vec, mask: $mask, a: $input_vec) -> $output_vec {
            check_rounding!($mode, CONTROL);
            // SAFETY: the fallback array has the exact layout of the source vector.
            let fallback = unsafe { transmute(source) };
            converted_lanes!(a, $input, $source_count, $output, $result_count,
                $active; $op, CONTROL; mask as u64, fallback)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $zero<const CONTROL: i32>(mask: $mask, a: $input_vec) -> $output_vec {
            check_rounding!($mode, CONTROL);
            converted_lanes!(a, $input, $source_count, $output, $result_count,
                $active; $op, CONTROL; mask as u64, [0 as $output; $result_count])
        }
    )+};
}

macro_rules! rounded_scalar_int_results {
    ($($name:ident, $vec:ty, $output:ty, $op:ident, $mode:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(1)]
        pub fn $name<const CONTROL: i32>(value: $vec) -> $output {
            check_rounding!($mode, CONTROL);
            $op::<CONTROL>(value.0[0])
        }
    )+};
}

macro_rules! scalar_int_to_float {
    ($($name:ident, $vec:ty, $word:ty, $op:ident, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(mut a: $vec, value: $word) -> $vec {
            a.0[0] = $op(value);
            a
        }
    )+};
}

macro_rules! rounded_scalar_float_results {
    ($($name:ident, $vec:ty, $input:ty, $op:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(2)]
        pub fn $name<const CONTROL: i32>(mut a: $vec, value: $input) -> $vec {
            check_rounding!(embedded, CONTROL);
            a.0[0] = $op::<CONTROL>(value);
            a
        }
    )+};
}

macro_rules! rounded_scalar_resizes {
    ($($vec:ty, $input:ty, $op:ident, $mode:ident; $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(2)]
        pub fn $plain<const CONTROL: i32>(mut a: $vec, b: $input) -> $vec {
            check_rounding!($mode, CONTROL);
            a.0[0] = $op::<CONTROL>(b.0[0]);
            a
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4)]
        pub fn $merge<const CONTROL: i32>(source: $vec, mask: __mmask8, mut a: $vec, b: $input) -> $vec {
            check_rounding!($mode, CONTROL);
            a.0[0] = if mask & 1 != 0 { $op::<CONTROL>(b.0[0]) } else { source.0[0] };
            a
        }

        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(3)]
        pub fn $zero<const CONTROL: i32>(mask: __mmask8, mut a: $vec, b: $input) -> $vec {
            check_rounding!($mode, CONTROL);
            a.0[0] = if mask & 1 != 0 { $op::<CONTROL>(b.0[0]) } else { 0.0 };
            a
        }
    )+};
}

macro_rules! narrowing_stores {
    ($($name:ident, $input_vec:ty, $input:ty, $count:literal, $output:ty, $pointee:ty,
        $mask:ty, $op:ident, $feature:literal;)+) => {$(
        /// Converts selected lanes and stores them without an alignment requirement.
        ///
        /// # Safety
        /// The target features must be available and each selected lane must be writable.
        #[target_feature(enable = $feature)]
        pub unsafe fn $name(address: *mut $pointee, mask: $mask, a: $input_vec) {
            // SAFETY: the array interprets all bytes in the input vector.
            let source: [$input; $count] = unsafe { transmute(a) };
            for i in 0..$count {
                if (mask >> i) & 1 != 0 {
                    let value = convert_lane!($op, source[i], $input, $output);
                    // SAFETY: the caller provides writable bytes for this selected lane.
                    unsafe { address.wrapping_add(i).write_unaligned(value as $pointee) };
                }
            }
        }
    )+};
}

conversions! {
    __m128i, i8, 16; __m128i, i16, 8; 8, __mmask8, cast;
    _mm_cvtepi8_epi16, "sse4.1"; _mm_mask_cvtepi8_epi16, _mm_maskz_cvtepi8_epi16, "avx512bw,avx512vl";
    __m128i, u8, 16; __m128i, i16, 8; 8, __mmask8, cast;
    _mm_cvtepu8_epi16, "sse4.1"; _mm_mask_cvtepu8_epi16, _mm_maskz_cvtepu8_epi16, "avx512bw,avx512vl";
    __m128i, i8, 16; __m128i, i32, 4; 4, __mmask8, cast;
    _mm_cvtepi8_epi32, "sse4.1"; _mm_mask_cvtepi8_epi32, _mm_maskz_cvtepi8_epi32, "avx512f,avx512vl";
    __m128i, u8, 16; __m128i, i32, 4; 4, __mmask8, cast;
    _mm_cvtepu8_epi32, "sse4.1"; _mm_mask_cvtepu8_epi32, _mm_maskz_cvtepu8_epi32, "avx512f,avx512vl";
    __m128i, i8, 16; __m128i, i64, 2; 2, __mmask8, cast;
    _mm_cvtepi8_epi64, "sse4.1"; _mm_mask_cvtepi8_epi64, _mm_maskz_cvtepi8_epi64, "avx512f,avx512vl";
    __m128i, u8, 16; __m128i, i64, 2; 2, __mmask8, cast;
    _mm_cvtepu8_epi64, "sse4.1"; _mm_mask_cvtepu8_epi64, _mm_maskz_cvtepu8_epi64, "avx512f,avx512vl";
    __m128i, i16, 8; __m128i, i8, 16; 8, __mmask8, cast;
    _mm_cvtepi16_epi8, "avx512bw,avx512vl"; _mm_mask_cvtepi16_epi8, _mm_maskz_cvtepi16_epi8, "avx512bw,avx512vl";
    __m128i, i16, 8; __m128i, i8, 16; 8, __mmask8, signed;
    _mm_cvtsepi16_epi8, "avx512bw,avx512vl"; _mm_mask_cvtsepi16_epi8, _mm_maskz_cvtsepi16_epi8, "avx512bw,avx512vl";
    __m128i, u16, 8; __m128i, u8, 16; 8, __mmask8, unsigned;
    _mm_cvtusepi16_epi8, "avx512bw,avx512vl"; _mm_mask_cvtusepi16_epi8, _mm_maskz_cvtusepi16_epi8, "avx512bw,avx512vl";
    __m128i, i16, 8; __m128i, i32, 4; 4, __mmask8, cast;
    _mm_cvtepi16_epi32, "sse4.1"; _mm_mask_cvtepi16_epi32, _mm_maskz_cvtepi16_epi32, "avx512f,avx512vl";
    __m128i, u16, 8; __m128i, i32, 4; 4, __mmask8, cast;
    _mm_cvtepu16_epi32, "sse4.1"; _mm_mask_cvtepu16_epi32, _mm_maskz_cvtepu16_epi32, "avx512f,avx512vl";
    __m128i, i16, 8; __m128i, i64, 2; 2, __mmask8, cast;
    _mm_cvtepi16_epi64, "sse4.1"; _mm_mask_cvtepi16_epi64, _mm_maskz_cvtepi16_epi64, "avx512f,avx512vl";
    __m128i, u16, 8; __m128i, i64, 2; 2, __mmask8, cast;
    _mm_cvtepu16_epi64, "sse4.1"; _mm_mask_cvtepu16_epi64, _mm_maskz_cvtepu16_epi64, "avx512f,avx512vl";
    __m128i, i32, 4; __m128i, i8, 16; 4, __mmask8, cast;
    _mm_cvtepi32_epi8, "avx512f,avx512vl"; _mm_mask_cvtepi32_epi8, _mm_maskz_cvtepi32_epi8, "avx512f,avx512vl";
    __m128i, i32, 4; __m128i, i8, 16; 4, __mmask8, signed;
    _mm_cvtsepi32_epi8, "avx512f,avx512vl"; _mm_mask_cvtsepi32_epi8, _mm_maskz_cvtsepi32_epi8, "avx512f,avx512vl";
    __m128i, u32, 4; __m128i, u8, 16; 4, __mmask8, unsigned;
    _mm_cvtusepi32_epi8, "avx512f,avx512vl"; _mm_mask_cvtusepi32_epi8, _mm_maskz_cvtusepi32_epi8, "avx512f,avx512vl";
    __m128i, i32, 4; __m128i, i16, 8; 4, __mmask8, cast;
    _mm_cvtepi32_epi16, "avx512f,avx512vl"; _mm_mask_cvtepi32_epi16, _mm_maskz_cvtepi32_epi16, "avx512f,avx512vl";
    __m128i, i32, 4; __m128i, i16, 8; 4, __mmask8, signed;
    _mm_cvtsepi32_epi16, "avx512f,avx512vl"; _mm_mask_cvtsepi32_epi16, _mm_maskz_cvtsepi32_epi16, "avx512f,avx512vl";
    __m128i, u32, 4; __m128i, u16, 8; 4, __mmask8, unsigned;
    _mm_cvtusepi32_epi16, "avx512f,avx512vl"; _mm_mask_cvtusepi32_epi16, _mm_maskz_cvtusepi32_epi16, "avx512f,avx512vl";
    __m128i, i32, 4; __m128i, i64, 2; 2, __mmask8, cast;
    _mm_cvtepi32_epi64, "sse4.1"; _mm_mask_cvtepi32_epi64, _mm_maskz_cvtepi32_epi64, "avx512f,avx512vl";
    __m128i, u32, 4; __m128i, i64, 2; 2, __mmask8, cast;
    _mm_cvtepu32_epi64, "sse4.1"; _mm_mask_cvtepu32_epi64, _mm_maskz_cvtepu32_epi64, "avx512f,avx512vl";
    __m128i, i64, 2; __m128i, i8, 16; 2, __mmask8, cast;
    _mm_cvtepi64_epi8, "avx512f,avx512vl"; _mm_mask_cvtepi64_epi8, _mm_maskz_cvtepi64_epi8, "avx512f,avx512vl";
    __m128i, i64, 2; __m128i, i8, 16; 2, __mmask8, signed;
    _mm_cvtsepi64_epi8, "avx512f,avx512vl"; _mm_mask_cvtsepi64_epi8, _mm_maskz_cvtsepi64_epi8, "avx512f,avx512vl";
    __m128i, u64, 2; __m128i, u8, 16; 2, __mmask8, unsigned;
    _mm_cvtusepi64_epi8, "avx512f,avx512vl"; _mm_mask_cvtusepi64_epi8, _mm_maskz_cvtusepi64_epi8, "avx512f,avx512vl";
    __m128i, i64, 2; __m128i, i16, 8; 2, __mmask8, cast;
    _mm_cvtepi64_epi16, "avx512f,avx512vl"; _mm_mask_cvtepi64_epi16, _mm_maskz_cvtepi64_epi16, "avx512f,avx512vl";
    __m128i, i64, 2; __m128i, i16, 8; 2, __mmask8, signed;
    _mm_cvtsepi64_epi16, "avx512f,avx512vl"; _mm_mask_cvtsepi64_epi16, _mm_maskz_cvtsepi64_epi16, "avx512f,avx512vl";
    __m128i, u64, 2; __m128i, u16, 8; 2, __mmask8, unsigned;
    _mm_cvtusepi64_epi16, "avx512f,avx512vl"; _mm_mask_cvtusepi64_epi16, _mm_maskz_cvtusepi64_epi16, "avx512f,avx512vl";
    __m128i, i64, 2; __m128i, i32, 4; 2, __mmask8, cast;
    _mm_cvtepi64_epi32, "avx512f,avx512vl"; _mm_mask_cvtepi64_epi32, _mm_maskz_cvtepi64_epi32, "avx512f,avx512vl";
    __m128i, i64, 2; __m128i, i32, 4; 2, __mmask8, signed;
    _mm_cvtsepi64_epi32, "avx512f,avx512vl"; _mm_mask_cvtsepi64_epi32, _mm_maskz_cvtsepi64_epi32, "avx512f,avx512vl";
    __m128i, u64, 2; __m128i, u32, 4; 2, __mmask8, unsigned;
    _mm_cvtusepi64_epi32, "avx512f,avx512vl"; _mm_mask_cvtusepi64_epi32, _mm_maskz_cvtusepi64_epi32, "avx512f,avx512vl";
    __m128i, i8, 16; __m256i, i16, 16; 16, __mmask16, cast;
    _mm256_cvtepi8_epi16, "avx2"; _mm256_mask_cvtepi8_epi16, _mm256_maskz_cvtepi8_epi16, "avx512bw,avx512vl";
    __m128i, u8, 16; __m256i, i16, 16; 16, __mmask16, cast;
    _mm256_cvtepu8_epi16, "avx2"; _mm256_mask_cvtepu8_epi16, _mm256_maskz_cvtepu8_epi16, "avx512bw,avx512vl";
    __m128i, i8, 16; __m256i, i32, 8; 8, __mmask8, cast;
    _mm256_cvtepi8_epi32, "avx2"; _mm256_mask_cvtepi8_epi32, _mm256_maskz_cvtepi8_epi32, "avx512f,avx512vl";
    __m128i, u8, 16; __m256i, i32, 8; 8, __mmask8, cast;
    _mm256_cvtepu8_epi32, "avx2"; _mm256_mask_cvtepu8_epi32, _mm256_maskz_cvtepu8_epi32, "avx512f,avx512vl";
    __m128i, i8, 16; __m256i, i64, 4; 4, __mmask8, cast;
    _mm256_cvtepi8_epi64, "avx2"; _mm256_mask_cvtepi8_epi64, _mm256_maskz_cvtepi8_epi64, "avx512f,avx512vl";
    __m128i, u8, 16; __m256i, i64, 4; 4, __mmask8, cast;
    _mm256_cvtepu8_epi64, "avx2"; _mm256_mask_cvtepu8_epi64, _mm256_maskz_cvtepu8_epi64, "avx512f,avx512vl";
    __m256i, i16, 16; __m128i, i8, 16; 16, __mmask16, cast;
    _mm256_cvtepi16_epi8, "avx512bw,avx512vl"; _mm256_mask_cvtepi16_epi8, _mm256_maskz_cvtepi16_epi8, "avx512bw,avx512vl";
    __m256i, i16, 16; __m128i, i8, 16; 16, __mmask16, signed;
    _mm256_cvtsepi16_epi8, "avx512bw,avx512vl"; _mm256_mask_cvtsepi16_epi8, _mm256_maskz_cvtsepi16_epi8, "avx512bw,avx512vl";
    __m256i, u16, 16; __m128i, u8, 16; 16, __mmask16, unsigned;
    _mm256_cvtusepi16_epi8, "avx512bw,avx512vl"; _mm256_mask_cvtusepi16_epi8, _mm256_maskz_cvtusepi16_epi8, "avx512bw,avx512vl";
    __m128i, i16, 8; __m256i, i32, 8; 8, __mmask8, cast;
    _mm256_cvtepi16_epi32, "avx2"; _mm256_mask_cvtepi16_epi32, _mm256_maskz_cvtepi16_epi32, "avx512f,avx512vl";
    __m128i, u16, 8; __m256i, i32, 8; 8, __mmask8, cast;
    _mm256_cvtepu16_epi32, "avx2"; _mm256_mask_cvtepu16_epi32, _mm256_maskz_cvtepu16_epi32, "avx512f,avx512vl";
    __m128i, i16, 8; __m256i, i64, 4; 4, __mmask8, cast;
    _mm256_cvtepi16_epi64, "avx2"; _mm256_mask_cvtepi16_epi64, _mm256_maskz_cvtepi16_epi64, "avx512f,avx512vl";
    __m128i, u16, 8; __m256i, i64, 4; 4, __mmask8, cast;
    _mm256_cvtepu16_epi64, "avx2"; _mm256_mask_cvtepu16_epi64, _mm256_maskz_cvtepu16_epi64, "avx512f,avx512vl";
    __m256i, i32, 8; __m128i, i8, 16; 8, __mmask8, cast;
    _mm256_cvtepi32_epi8, "avx512f,avx512vl"; _mm256_mask_cvtepi32_epi8, _mm256_maskz_cvtepi32_epi8, "avx512f,avx512vl";
    __m256i, i32, 8; __m128i, i8, 16; 8, __mmask8, signed;
    _mm256_cvtsepi32_epi8, "avx512f,avx512vl"; _mm256_mask_cvtsepi32_epi8, _mm256_maskz_cvtsepi32_epi8, "avx512f,avx512vl";
    __m256i, u32, 8; __m128i, u8, 16; 8, __mmask8, unsigned;
    _mm256_cvtusepi32_epi8, "avx512f,avx512vl"; _mm256_mask_cvtusepi32_epi8, _mm256_maskz_cvtusepi32_epi8, "avx512f,avx512vl";
    __m256i, i32, 8; __m128i, i16, 8; 8, __mmask8, cast;
    _mm256_cvtepi32_epi16, "avx512f,avx512vl"; _mm256_mask_cvtepi32_epi16, _mm256_maskz_cvtepi32_epi16, "avx512f,avx512vl";
    __m256i, i32, 8; __m128i, i16, 8; 8, __mmask8, signed;
    _mm256_cvtsepi32_epi16, "avx512f,avx512vl"; _mm256_mask_cvtsepi32_epi16, _mm256_maskz_cvtsepi32_epi16, "avx512f,avx512vl";
    __m256i, u32, 8; __m128i, u16, 8; 8, __mmask8, unsigned;
    _mm256_cvtusepi32_epi16, "avx512f,avx512vl"; _mm256_mask_cvtusepi32_epi16, _mm256_maskz_cvtusepi32_epi16, "avx512f,avx512vl";
    __m128i, i32, 4; __m256i, i64, 4; 4, __mmask8, cast;
    _mm256_cvtepi32_epi64, "avx2"; _mm256_mask_cvtepi32_epi64, _mm256_maskz_cvtepi32_epi64, "avx512f,avx512vl";
    __m128i, u32, 4; __m256i, i64, 4; 4, __mmask8, cast;
    _mm256_cvtepu32_epi64, "avx2"; _mm256_mask_cvtepu32_epi64, _mm256_maskz_cvtepu32_epi64, "avx512f,avx512vl";
    __m256i, i64, 4; __m128i, i8, 16; 4, __mmask8, cast;
    _mm256_cvtepi64_epi8, "avx512f,avx512vl"; _mm256_mask_cvtepi64_epi8, _mm256_maskz_cvtepi64_epi8, "avx512f,avx512vl";
    __m256i, i64, 4; __m128i, i8, 16; 4, __mmask8, signed;
    _mm256_cvtsepi64_epi8, "avx512f,avx512vl"; _mm256_mask_cvtsepi64_epi8, _mm256_maskz_cvtsepi64_epi8, "avx512f,avx512vl";
    __m256i, u64, 4; __m128i, u8, 16; 4, __mmask8, unsigned;
    _mm256_cvtusepi64_epi8, "avx512f,avx512vl"; _mm256_mask_cvtusepi64_epi8, _mm256_maskz_cvtusepi64_epi8, "avx512f,avx512vl";
    __m256i, i64, 4; __m128i, i16, 8; 4, __mmask8, cast;
    _mm256_cvtepi64_epi16, "avx512f,avx512vl"; _mm256_mask_cvtepi64_epi16, _mm256_maskz_cvtepi64_epi16, "avx512f,avx512vl";
    __m256i, i64, 4; __m128i, i16, 8; 4, __mmask8, signed;
    _mm256_cvtsepi64_epi16, "avx512f,avx512vl"; _mm256_mask_cvtsepi64_epi16, _mm256_maskz_cvtsepi64_epi16, "avx512f,avx512vl";
    __m256i, u64, 4; __m128i, u16, 8; 4, __mmask8, unsigned;
    _mm256_cvtusepi64_epi16, "avx512f,avx512vl"; _mm256_mask_cvtusepi64_epi16, _mm256_maskz_cvtusepi64_epi16, "avx512f,avx512vl";
    __m256i, i64, 4; __m128i, i32, 4; 4, __mmask8, cast;
    _mm256_cvtepi64_epi32, "avx512f,avx512vl"; _mm256_mask_cvtepi64_epi32, _mm256_maskz_cvtepi64_epi32, "avx512f,avx512vl";
    __m256i, i64, 4; __m128i, i32, 4; 4, __mmask8, signed;
    _mm256_cvtsepi64_epi32, "avx512f,avx512vl"; _mm256_mask_cvtsepi64_epi32, _mm256_maskz_cvtsepi64_epi32, "avx512f,avx512vl";
    __m256i, u64, 4; __m128i, u32, 4; 4, __mmask8, unsigned;
    _mm256_cvtusepi64_epi32, "avx512f,avx512vl"; _mm256_mask_cvtusepi64_epi32, _mm256_maskz_cvtusepi64_epi32, "avx512f,avx512vl";
    __m256i, i8, 32; __m512i, i16, 32; 32, __mmask32, cast;
    _mm512_cvtepi8_epi16, "avx512bw"; _mm512_mask_cvtepi8_epi16, _mm512_maskz_cvtepi8_epi16, "avx512bw";
    __m256i, u8, 32; __m512i, i16, 32; 32, __mmask32, cast;
    _mm512_cvtepu8_epi16, "avx512bw"; _mm512_mask_cvtepu8_epi16, _mm512_maskz_cvtepu8_epi16, "avx512bw";
    __m128i, i8, 16; __m512i, i32, 16; 16, __mmask16, cast;
    _mm512_cvtepi8_epi32, "avx512f"; _mm512_mask_cvtepi8_epi32, _mm512_maskz_cvtepi8_epi32, "avx512f";
    __m128i, u8, 16; __m512i, i32, 16; 16, __mmask16, cast;
    _mm512_cvtepu8_epi32, "avx512f"; _mm512_mask_cvtepu8_epi32, _mm512_maskz_cvtepu8_epi32, "avx512f";
    __m128i, i8, 16; __m512i, i64, 8; 8, __mmask8, cast;
    _mm512_cvtepi8_epi64, "avx512f"; _mm512_mask_cvtepi8_epi64, _mm512_maskz_cvtepi8_epi64, "avx512f";
    __m128i, u8, 16; __m512i, i64, 8; 8, __mmask8, cast;
    _mm512_cvtepu8_epi64, "avx512f"; _mm512_mask_cvtepu8_epi64, _mm512_maskz_cvtepu8_epi64, "avx512f";
    __m512i, i16, 32; __m256i, i8, 32; 32, __mmask32, cast;
    _mm512_cvtepi16_epi8, "avx512bw"; _mm512_mask_cvtepi16_epi8, _mm512_maskz_cvtepi16_epi8, "avx512bw";
    __m512i, i16, 32; __m256i, i8, 32; 32, __mmask32, signed;
    _mm512_cvtsepi16_epi8, "avx512bw"; _mm512_mask_cvtsepi16_epi8, _mm512_maskz_cvtsepi16_epi8, "avx512bw";
    __m512i, u16, 32; __m256i, u8, 32; 32, __mmask32, unsigned;
    _mm512_cvtusepi16_epi8, "avx512bw"; _mm512_mask_cvtusepi16_epi8, _mm512_maskz_cvtusepi16_epi8, "avx512bw";
    __m256i, i16, 16; __m512i, i32, 16; 16, __mmask16, cast;
    _mm512_cvtepi16_epi32, "avx512f"; _mm512_mask_cvtepi16_epi32, _mm512_maskz_cvtepi16_epi32, "avx512f";
    __m256i, u16, 16; __m512i, i32, 16; 16, __mmask16, cast;
    _mm512_cvtepu16_epi32, "avx512f"; _mm512_mask_cvtepu16_epi32, _mm512_maskz_cvtepu16_epi32, "avx512f";
    __m128i, i16, 8; __m512i, i64, 8; 8, __mmask8, cast;
    _mm512_cvtepi16_epi64, "avx512f"; _mm512_mask_cvtepi16_epi64, _mm512_maskz_cvtepi16_epi64, "avx512f";
    __m128i, u16, 8; __m512i, i64, 8; 8, __mmask8, cast;
    _mm512_cvtepu16_epi64, "avx512f"; _mm512_mask_cvtepu16_epi64, _mm512_maskz_cvtepu16_epi64, "avx512f";
    __m512i, i32, 16; __m128i, i8, 16; 16, __mmask16, cast;
    _mm512_cvtepi32_epi8, "avx512f"; _mm512_mask_cvtepi32_epi8, _mm512_maskz_cvtepi32_epi8, "avx512f";
    __m512i, i32, 16; __m128i, i8, 16; 16, __mmask16, signed;
    _mm512_cvtsepi32_epi8, "avx512f"; _mm512_mask_cvtsepi32_epi8, _mm512_maskz_cvtsepi32_epi8, "avx512f";
    __m512i, u32, 16; __m128i, u8, 16; 16, __mmask16, unsigned;
    _mm512_cvtusepi32_epi8, "avx512f"; _mm512_mask_cvtusepi32_epi8, _mm512_maskz_cvtusepi32_epi8, "avx512f";
    __m512i, i32, 16; __m256i, i16, 16; 16, __mmask16, cast;
    _mm512_cvtepi32_epi16, "avx512f"; _mm512_mask_cvtepi32_epi16, _mm512_maskz_cvtepi32_epi16, "avx512f";
    __m512i, i32, 16; __m256i, i16, 16; 16, __mmask16, signed;
    _mm512_cvtsepi32_epi16, "avx512f"; _mm512_mask_cvtsepi32_epi16, _mm512_maskz_cvtsepi32_epi16, "avx512f";
    __m512i, u32, 16; __m256i, u16, 16; 16, __mmask16, unsigned;
    _mm512_cvtusepi32_epi16, "avx512f"; _mm512_mask_cvtusepi32_epi16, _mm512_maskz_cvtusepi32_epi16, "avx512f";
    __m256i, i32, 8; __m512i, i64, 8; 8, __mmask8, cast;
    _mm512_cvtepi32_epi64, "avx512f"; _mm512_mask_cvtepi32_epi64, _mm512_maskz_cvtepi32_epi64, "avx512f";
    __m256i, u32, 8; __m512i, i64, 8; 8, __mmask8, cast;
    _mm512_cvtepu32_epi64, "avx512f"; _mm512_mask_cvtepu32_epi64, _mm512_maskz_cvtepu32_epi64, "avx512f";
    __m512i, i64, 8; __m128i, i8, 16; 8, __mmask8, cast;
    _mm512_cvtepi64_epi8, "avx512f"; _mm512_mask_cvtepi64_epi8, _mm512_maskz_cvtepi64_epi8, "avx512f";
    __m512i, i64, 8; __m128i, i8, 16; 8, __mmask8, signed;
    _mm512_cvtsepi64_epi8, "avx512f"; _mm512_mask_cvtsepi64_epi8, _mm512_maskz_cvtsepi64_epi8, "avx512f";
    __m512i, u64, 8; __m128i, u8, 16; 8, __mmask8, unsigned;
    _mm512_cvtusepi64_epi8, "avx512f"; _mm512_mask_cvtusepi64_epi8, _mm512_maskz_cvtusepi64_epi8, "avx512f";
    __m512i, i64, 8; __m128i, i16, 8; 8, __mmask8, cast;
    _mm512_cvtepi64_epi16, "avx512f"; _mm512_mask_cvtepi64_epi16, _mm512_maskz_cvtepi64_epi16, "avx512f";
    __m512i, i64, 8; __m128i, i16, 8; 8, __mmask8, signed;
    _mm512_cvtsepi64_epi16, "avx512f"; _mm512_mask_cvtsepi64_epi16, _mm512_maskz_cvtsepi64_epi16, "avx512f";
    __m512i, u64, 8; __m128i, u16, 8; 8, __mmask8, unsigned;
    _mm512_cvtusepi64_epi16, "avx512f"; _mm512_mask_cvtusepi64_epi16, _mm512_maskz_cvtusepi64_epi16, "avx512f";
    __m512i, i64, 8; __m256i, i32, 8; 8, __mmask8, cast;
    _mm512_cvtepi64_epi32, "avx512f"; _mm512_mask_cvtepi64_epi32, _mm512_maskz_cvtepi64_epi32, "avx512f";
    __m512i, i64, 8; __m256i, i32, 8; 8, __mmask8, signed;
    _mm512_cvtsepi64_epi32, "avx512f"; _mm512_mask_cvtsepi64_epi32, _mm512_maskz_cvtsepi64_epi32, "avx512f";
    __m512i, u64, 8; __m256i, u32, 8; 8, __mmask8, unsigned;
    _mm512_cvtusepi64_epi32, "avx512f"; _mm512_mask_cvtusepi64_epi32, _mm512_maskz_cvtusepi64_epi32, "avx512f";
}

narrowing_stores! {
    _mm_mask_cvtepi16_storeu_epi8, __m128i, i16, 8, i8, i8, __mmask8, cast, "avx512bw,avx512vl";
    _mm_mask_cvtsepi16_storeu_epi8, __m128i, i16, 8, i8, i8, __mmask8, signed, "avx512bw,avx512vl";
    _mm_mask_cvtusepi16_storeu_epi8, __m128i, u16, 8, u8, i8, __mmask8, unsigned, "avx512bw,avx512vl";
    _mm_mask_cvtepi32_storeu_epi8, __m128i, i32, 4, i8, i8, __mmask8, cast, "avx512f,avx512vl";
    _mm_mask_cvtsepi32_storeu_epi8, __m128i, i32, 4, i8, i8, __mmask8, signed, "avx512f,avx512vl";
    _mm_mask_cvtusepi32_storeu_epi8, __m128i, u32, 4, u8, i8, __mmask8, unsigned, "avx512f,avx512vl";
    _mm_mask_cvtepi32_storeu_epi16, __m128i, i32, 4, i16, i16, __mmask8, cast, "avx512f,avx512vl";
    _mm_mask_cvtsepi32_storeu_epi16, __m128i, i32, 4, i16, i16, __mmask8, signed, "avx512f,avx512vl";
    _mm_mask_cvtusepi32_storeu_epi16, __m128i, u32, 4, u16, i16, __mmask8, unsigned, "avx512f,avx512vl";
    _mm_mask_cvtepi64_storeu_epi8, __m128i, i64, 2, i8, i8, __mmask8, cast, "avx512f,avx512vl";
    _mm_mask_cvtsepi64_storeu_epi8, __m128i, i64, 2, i8, i8, __mmask8, signed, "avx512f,avx512vl";
    _mm_mask_cvtusepi64_storeu_epi8, __m128i, u64, 2, u8, i8, __mmask8, unsigned, "avx512f,avx512vl";
    _mm_mask_cvtepi64_storeu_epi16, __m128i, i64, 2, i16, i16, __mmask8, cast, "avx512f,avx512vl";
    _mm_mask_cvtsepi64_storeu_epi16, __m128i, i64, 2, i16, i16, __mmask8, signed, "avx512f,avx512vl";
    _mm_mask_cvtusepi64_storeu_epi16, __m128i, u64, 2, u16, i16, __mmask8, unsigned, "avx512f,avx512vl";
    _mm_mask_cvtepi64_storeu_epi32, __m128i, i64, 2, i32, i32, __mmask8, cast, "avx512f,avx512vl";
    _mm_mask_cvtsepi64_storeu_epi32, __m128i, i64, 2, i32, i32, __mmask8, signed, "avx512f,avx512vl";
    _mm_mask_cvtusepi64_storeu_epi32, __m128i, u64, 2, u32, i32, __mmask8, unsigned, "avx512f,avx512vl";
    _mm256_mask_cvtepi16_storeu_epi8, __m256i, i16, 16, i8, i8, __mmask16, cast, "avx512bw,avx512vl";
    _mm256_mask_cvtsepi16_storeu_epi8, __m256i, i16, 16, i8, i8, __mmask16, signed, "avx512bw,avx512vl";
    _mm256_mask_cvtusepi16_storeu_epi8, __m256i, u16, 16, u8, i8, __mmask16, unsigned, "avx512bw,avx512vl";
    _mm256_mask_cvtepi32_storeu_epi8, __m256i, i32, 8, i8, i8, __mmask8, cast, "avx512f,avx512vl";
    _mm256_mask_cvtsepi32_storeu_epi8, __m256i, i32, 8, i8, i8, __mmask8, signed, "avx512f,avx512vl";
    _mm256_mask_cvtusepi32_storeu_epi8, __m256i, u32, 8, u8, i8, __mmask8, unsigned, "avx512f,avx512vl";
    _mm256_mask_cvtepi32_storeu_epi16, __m256i, i32, 8, i16, i16, __mmask8, cast, "avx512f,avx512vl";
    _mm256_mask_cvtsepi32_storeu_epi16, __m256i, i32, 8, i16, i16, __mmask8, signed, "avx512f,avx512vl";
    _mm256_mask_cvtusepi32_storeu_epi16, __m256i, u32, 8, u16, i16, __mmask8, unsigned, "avx512f,avx512vl";
    _mm256_mask_cvtepi64_storeu_epi8, __m256i, i64, 4, i8, i8, __mmask8, cast, "avx512f,avx512vl";
    _mm256_mask_cvtsepi64_storeu_epi8, __m256i, i64, 4, i8, i8, __mmask8, signed, "avx512f,avx512vl";
    _mm256_mask_cvtusepi64_storeu_epi8, __m256i, u64, 4, u8, i8, __mmask8, unsigned, "avx512f,avx512vl";
    _mm256_mask_cvtepi64_storeu_epi16, __m256i, i64, 4, i16, i16, __mmask8, cast, "avx512f,avx512vl";
    _mm256_mask_cvtsepi64_storeu_epi16, __m256i, i64, 4, i16, i16, __mmask8, signed, "avx512f,avx512vl";
    _mm256_mask_cvtusepi64_storeu_epi16, __m256i, u64, 4, u16, i16, __mmask8, unsigned, "avx512f,avx512vl";
    _mm256_mask_cvtepi64_storeu_epi32, __m256i, i64, 4, i32, i32, __mmask8, cast, "avx512f,avx512vl";
    _mm256_mask_cvtsepi64_storeu_epi32, __m256i, i64, 4, i32, i32, __mmask8, signed, "avx512f,avx512vl";
    _mm256_mask_cvtusepi64_storeu_epi32, __m256i, u64, 4, u32, i32, __mmask8, unsigned, "avx512f,avx512vl";
    _mm512_mask_cvtepi16_storeu_epi8, __m512i, i16, 32, i8, i8, __mmask32, cast, "avx512bw";
    _mm512_mask_cvtsepi16_storeu_epi8, __m512i, i16, 32, i8, i8, __mmask32, signed, "avx512bw";
    _mm512_mask_cvtusepi16_storeu_epi8, __m512i, u16, 32, u8, i8, __mmask32, unsigned, "avx512bw";
    _mm512_mask_cvtepi32_storeu_epi8, __m512i, i32, 16, i8, i8, __mmask16, cast, "avx512f";
    _mm512_mask_cvtsepi32_storeu_epi8, __m512i, i32, 16, i8, i8, __mmask16, signed, "avx512f";
    _mm512_mask_cvtusepi32_storeu_epi8, __m512i, u32, 16, u8, i8, __mmask16, unsigned, "avx512f";
    _mm512_mask_cvtepi32_storeu_epi16, __m512i, i32, 16, i16, i16, __mmask16, cast, "avx512f";
    _mm512_mask_cvtsepi32_storeu_epi16, __m512i, i32, 16, i16, i16, __mmask16, signed, "avx512f";
    _mm512_mask_cvtusepi32_storeu_epi16, __m512i, u32, 16, u16, i16, __mmask16, unsigned, "avx512f";
    _mm512_mask_cvtepi64_storeu_epi8, __m512i, i64, 8, i8, i8, __mmask8, cast, "avx512f";
    _mm512_mask_cvtsepi64_storeu_epi8, __m512i, i64, 8, i8, i8, __mmask8, signed, "avx512f";
    _mm512_mask_cvtusepi64_storeu_epi8, __m512i, u64, 8, u8, i8, __mmask8, unsigned, "avx512f";
    _mm512_mask_cvtepi64_storeu_epi16, __m512i, i64, 8, i16, i16, __mmask8, cast, "avx512f";
    _mm512_mask_cvtsepi64_storeu_epi16, __m512i, i64, 8, i16, i16, __mmask8, signed, "avx512f";
    _mm512_mask_cvtusepi64_storeu_epi16, __m512i, u64, 8, u16, i16, __mmask8, unsigned, "avx512f";
    _mm512_mask_cvtepi64_storeu_epi32, __m512i, i64, 8, i32, i32, __mmask8, cast, "avx512f";
    _mm512_mask_cvtsepi64_storeu_epi32, __m512i, i64, 8, i32, i32, __mmask8, signed, "avx512f";
    _mm512_mask_cvtusepi64_storeu_epi32, __m512i, u64, 8, u32, i32, __mmask8, unsigned, "avx512f";
}

scalar_integer_results! {
    _mm_cvtsd_i32, __m128d, i32, f64_to_i32, "avx512f";
    _mm_cvtsd_i64, __m128d, i64, f64_to_i64, "avx512f";
    _mm_cvtsd_si32, __m128d, i32, f64_to_i32, "sse2";
    _mm_cvtsd_si64, __m128d, i64, f64_to_i64, "sse2";
    _mm_cvtsd_u32, __m128d, u32, f64_to_u32, "avx512f";
    _mm_cvtsd_u64, __m128d, u64, f64_to_u64, "avx512f";
    _mm_cvtss_i32, __m128, i32, f32_to_i32, "avx512f";
    _mm_cvtss_i64, __m128, i64, f32_to_i64, "avx512f";
    _mm_cvtss_si32, __m128, i32, f32_to_i32, "sse";
    _mm_cvtss_si64, __m128, i64, f32_to_i64, "sse";
    _mm_cvtss_u32, __m128, u32, f32_to_u32, "avx512f";
    _mm_cvtss_u64, __m128, u64, f32_to_u64, "avx512f";
    _mm_cvttsd_i32, __m128d, i32, f64_trunc_i32, "avx512f";
    _mm_cvttsd_i64, __m128d, i64, f64_trunc_i64, "avx512f";
    _mm_cvttsd_si32, __m128d, i32, f64_trunc_i32, "sse2";
    _mm_cvttsd_si64, __m128d, i64, f64_trunc_i64, "sse2";
    _mm_cvttsd_u32, __m128d, u32, f64_trunc_u32, "avx512f";
    _mm_cvttsd_u64, __m128d, u64, f64_trunc_u64, "avx512f";
    _mm_cvttss_i32, __m128, i32, f32_trunc_i32, "avx512f";
    _mm_cvttss_i64, __m128, i64, f32_trunc_i64, "avx512f";
    _mm_cvttss_si32, __m128, i32, f32_trunc_i32, "sse";
    _mm_cvttss_si64, __m128, i64, f32_trunc_i64, "sse";
    _mm_cvttss_u32, __m128, u32, f32_trunc_u32, "avx512f";
    _mm_cvttss_u64, __m128, u64, f32_trunc_u64, "avx512f";
}

conversions! {
    __m128, f32, 4; __m128i, i32, 4; 4, __mmask8, f32_to_i32;
    _mm_cvtps_epi32, "sse2"; _mm_mask_cvtps_epi32, _mm_maskz_cvtps_epi32, "avx512f,avx512vl";
    __m128, f32, 4; __m128i, i32, 4; 4, __mmask8, f32_trunc_i32;
    _mm_cvttps_epi32, "sse2"; _mm_mask_cvttps_epi32, _mm_maskz_cvttps_epi32, "avx512f,avx512vl";
    __m128, f32, 4; __m128i, i64, 2; 2, __mmask8, f32_to_i64;
    _mm_cvtps_epi64, "avx512dq,avx512vl"; _mm_mask_cvtps_epi64, _mm_maskz_cvtps_epi64, "avx512dq,avx512vl";
    __m128, f32, 4; __m128i, i64, 2; 2, __mmask8, f32_trunc_i64;
    _mm_cvttps_epi64, "avx512dq,avx512vl"; _mm_mask_cvttps_epi64, _mm_maskz_cvttps_epi64, "avx512dq,avx512vl";
    __m128, f32, 4; __m128i, u32, 4; 4, __mmask8, f32_to_u32;
    _mm_cvtps_epu32, "avx512f,avx512vl"; _mm_mask_cvtps_epu32, _mm_maskz_cvtps_epu32, "avx512f,avx512vl";
    __m128, f32, 4; __m128i, u32, 4; 4, __mmask8, f32_trunc_u32;
    _mm_cvttps_epu32, "avx512f,avx512vl"; _mm_mask_cvttps_epu32, _mm_maskz_cvttps_epu32, "avx512f,avx512vl";
    __m128, f32, 4; __m128i, u64, 2; 2, __mmask8, f32_to_u64;
    _mm_cvtps_epu64, "avx512dq,avx512vl"; _mm_mask_cvtps_epu64, _mm_maskz_cvtps_epu64, "avx512dq,avx512vl";
    __m128, f32, 4; __m128i, u64, 2; 2, __mmask8, f32_trunc_u64;
    _mm_cvttps_epu64, "avx512dq,avx512vl"; _mm_mask_cvttps_epu64, _mm_maskz_cvttps_epu64, "avx512dq,avx512vl";
    __m128d, f64, 2; __m128, f32, 4; 2, __mmask8, cast;
    _mm_cvtpd_ps, "sse2"; _mm_mask_cvtpd_ps, _mm_maskz_cvtpd_ps, "avx512f,avx512vl";
    __m128d, f64, 2; __m128i, i32, 4; 2, __mmask8, f64_to_i32;
    _mm_cvtpd_epi32, "sse2"; _mm_mask_cvtpd_epi32, _mm_maskz_cvtpd_epi32, "avx512f,avx512vl";
    __m128d, f64, 2; __m128i, i32, 4; 2, __mmask8, f64_trunc_i32;
    _mm_cvttpd_epi32, "sse2"; _mm_mask_cvttpd_epi32, _mm_maskz_cvttpd_epi32, "avx512f,avx512vl";
    __m128d, f64, 2; __m128i, i64, 2; 2, __mmask8, f64_to_i64;
    _mm_cvtpd_epi64, "avx512dq,avx512vl"; _mm_mask_cvtpd_epi64, _mm_maskz_cvtpd_epi64, "avx512dq,avx512vl";
    __m128d, f64, 2; __m128i, i64, 2; 2, __mmask8, f64_trunc_i64;
    _mm_cvttpd_epi64, "avx512dq,avx512vl"; _mm_mask_cvttpd_epi64, _mm_maskz_cvttpd_epi64, "avx512dq,avx512vl";
    __m128d, f64, 2; __m128i, u32, 4; 2, __mmask8, f64_to_u32;
    _mm_cvtpd_epu32, "avx512f,avx512vl"; _mm_mask_cvtpd_epu32, _mm_maskz_cvtpd_epu32, "avx512f,avx512vl";
    __m128d, f64, 2; __m128i, u32, 4; 2, __mmask8, f64_trunc_u32;
    _mm_cvttpd_epu32, "avx512f,avx512vl"; _mm_mask_cvttpd_epu32, _mm_maskz_cvttpd_epu32, "avx512f,avx512vl";
    __m128d, f64, 2; __m128i, u64, 2; 2, __mmask8, f64_to_u64;
    _mm_cvtpd_epu64, "avx512dq,avx512vl"; _mm_mask_cvtpd_epu64, _mm_maskz_cvtpd_epu64, "avx512dq,avx512vl";
    __m128d, f64, 2; __m128i, u64, 2; 2, __mmask8, f64_trunc_u64;
    _mm_cvttpd_epu64, "avx512dq,avx512vl"; _mm_mask_cvttpd_epu64, _mm_maskz_cvttpd_epu64, "avx512dq,avx512vl";
    __m128i, i32, 4; __m128, f32, 4; 4, __mmask8, i32_to_f32;
    _mm_cvtepi32_ps, "sse2"; _mm_mask_cvtepi32_ps, _mm_maskz_cvtepi32_ps, "avx512f,avx512vl";
    __m128i, i32, 4; __m128d, f64, 2; 2, __mmask8, i32_to_f64;
    _mm_cvtepi32_pd, "sse2"; _mm_mask_cvtepi32_pd, _mm_maskz_cvtepi32_pd, "avx512f,avx512vl";
    __m128i, i64, 2; __m128, f32, 4; 2, __mmask8, i64_to_f32;
    _mm_cvtepi64_ps, "avx512dq,avx512vl"; _mm_mask_cvtepi64_ps, _mm_maskz_cvtepi64_ps, "avx512dq,avx512vl";
    __m128i, i64, 2; __m128d, f64, 2; 2, __mmask8, i64_to_f64;
    _mm_cvtepi64_pd, "avx512dq,avx512vl"; _mm_mask_cvtepi64_pd, _mm_maskz_cvtepi64_pd, "avx512dq,avx512vl";
    __m128i, u32, 4; __m128d, f64, 2; 2, __mmask8, u32_to_f64;
    _mm_cvtepu32_pd, "avx512f,avx512vl"; _mm_mask_cvtepu32_pd, _mm_maskz_cvtepu32_pd, "avx512f,avx512vl";
    __m128i, u64, 2; __m128, f32, 4; 2, __mmask8, u64_to_f32;
    _mm_cvtepu64_ps, "avx512dq,avx512vl"; _mm_mask_cvtepu64_ps, _mm_maskz_cvtepu64_ps, "avx512dq,avx512vl";
    __m128i, u64, 2; __m128d, f64, 2; 2, __mmask8, u64_to_f64;
    _mm_cvtepu64_pd, "avx512dq,avx512vl"; _mm_mask_cvtepu64_pd, _mm_maskz_cvtepu64_pd, "avx512dq,avx512vl";
    __m128, f32, 4; __m256i, i64, 4; 4, __mmask8, f32_to_i64;
    _mm256_cvtps_epi64, "avx512dq,avx512vl"; _mm256_mask_cvtps_epi64, _mm256_maskz_cvtps_epi64, "avx512dq,avx512vl";
    __m128, f32, 4; __m256i, i64, 4; 4, __mmask8, f32_trunc_i64;
    _mm256_cvttps_epi64, "avx512dq,avx512vl"; _mm256_mask_cvttps_epi64, _mm256_maskz_cvttps_epi64, "avx512dq,avx512vl";
    __m128, f32, 4; __m256i, u64, 4; 4, __mmask8, f32_to_u64;
    _mm256_cvtps_epu64, "avx512dq,avx512vl"; _mm256_mask_cvtps_epu64, _mm256_maskz_cvtps_epu64, "avx512dq,avx512vl";
    __m128, f32, 4; __m256i, u64, 4; 4, __mmask8, f32_trunc_u64;
    _mm256_cvttps_epu64, "avx512dq,avx512vl"; _mm256_mask_cvttps_epu64, _mm256_maskz_cvttps_epu64, "avx512dq,avx512vl";
    __m128i, i32, 4; __m256d, f64, 4; 4, __mmask8, i32_to_f64;
    _mm256_cvtepi32_pd, "avx"; _mm256_mask_cvtepi32_pd, _mm256_maskz_cvtepi32_pd, "avx512f,avx512vl";
    __m128i, u32, 4; __m256d, f64, 4; 4, __mmask8, u32_to_f64;
    _mm256_cvtepu32_pd, "avx512f,avx512vl"; _mm256_mask_cvtepu32_pd, _mm256_maskz_cvtepu32_pd, "avx512f,avx512vl";
    __m256, f32, 8; __m256i, i32, 8; 8, __mmask8, f32_to_i32;
    _mm256_cvtps_epi32, "avx"; _mm256_mask_cvtps_epi32, _mm256_maskz_cvtps_epi32, "avx512f,avx512vl";
    __m256, f32, 8; __m256i, i32, 8; 8, __mmask8, f32_trunc_i32;
    _mm256_cvttps_epi32, "avx"; _mm256_mask_cvttps_epi32, _mm256_maskz_cvttps_epi32, "avx512f,avx512vl";
    __m256, f32, 8; __m256i, u32, 8; 8, __mmask8, f32_to_u32;
    _mm256_cvtps_epu32, "avx512f,avx512vl"; _mm256_mask_cvtps_epu32, _mm256_maskz_cvtps_epu32, "avx512f,avx512vl";
    __m256, f32, 8; __m256i, u32, 8; 8, __mmask8, f32_trunc_u32;
    _mm256_cvttps_epu32, "avx512f,avx512vl"; _mm256_mask_cvttps_epu32, _mm256_maskz_cvttps_epu32, "avx512f,avx512vl";
    __m256d, f64, 4; __m128, f32, 4; 4, __mmask8, cast;
    _mm256_cvtpd_ps, "avx"; _mm256_mask_cvtpd_ps, _mm256_maskz_cvtpd_ps, "avx512f,avx512vl";
    __m256d, f64, 4; __m128i, i32, 4; 4, __mmask8, f64_to_i32;
    _mm256_cvtpd_epi32, "avx"; _mm256_mask_cvtpd_epi32, _mm256_maskz_cvtpd_epi32, "avx512f,avx512vl";
    __m256d, f64, 4; __m128i, i32, 4; 4, __mmask8, f64_trunc_i32;
    _mm256_cvttpd_epi32, "avx"; _mm256_mask_cvttpd_epi32, _mm256_maskz_cvttpd_epi32, "avx512f,avx512vl";
    __m256d, f64, 4; __m128i, u32, 4; 4, __mmask8, f64_to_u32;
    _mm256_cvtpd_epu32, "avx512f,avx512vl"; _mm256_mask_cvtpd_epu32, _mm256_maskz_cvtpd_epu32, "avx512f,avx512vl";
    __m256d, f64, 4; __m128i, u32, 4; 4, __mmask8, f64_trunc_u32;
    _mm256_cvttpd_epu32, "avx512f,avx512vl"; _mm256_mask_cvttpd_epu32, _mm256_maskz_cvttpd_epu32, "avx512f,avx512vl";
    __m256d, f64, 4; __m256i, i64, 4; 4, __mmask8, f64_to_i64;
    _mm256_cvtpd_epi64, "avx512dq,avx512vl"; _mm256_mask_cvtpd_epi64, _mm256_maskz_cvtpd_epi64, "avx512dq,avx512vl";
    __m256d, f64, 4; __m256i, i64, 4; 4, __mmask8, f64_trunc_i64;
    _mm256_cvttpd_epi64, "avx512dq,avx512vl"; _mm256_mask_cvttpd_epi64, _mm256_maskz_cvttpd_epi64, "avx512dq,avx512vl";
    __m256d, f64, 4; __m256i, u64, 4; 4, __mmask8, f64_to_u64;
    _mm256_cvtpd_epu64, "avx512dq,avx512vl"; _mm256_mask_cvtpd_epu64, _mm256_maskz_cvtpd_epu64, "avx512dq,avx512vl";
    __m256d, f64, 4; __m256i, u64, 4; 4, __mmask8, f64_trunc_u64;
    _mm256_cvttpd_epu64, "avx512dq,avx512vl"; _mm256_mask_cvttpd_epu64, _mm256_maskz_cvttpd_epu64, "avx512dq,avx512vl";
    __m256i, i32, 8; __m256, f32, 8; 8, __mmask8, i32_to_f32;
    _mm256_cvtepi32_ps, "avx"; _mm256_mask_cvtepi32_ps, _mm256_maskz_cvtepi32_ps, "avx512f,avx512vl";
    __m256i, i64, 4; __m128, f32, 4; 4, __mmask8, i64_to_f32;
    _mm256_cvtepi64_ps, "avx512dq,avx512vl"; _mm256_mask_cvtepi64_ps, _mm256_maskz_cvtepi64_ps, "avx512dq,avx512vl";
    __m256i, i64, 4; __m256d, f64, 4; 4, __mmask8, i64_to_f64;
    _mm256_cvtepi64_pd, "avx512dq,avx512vl"; _mm256_mask_cvtepi64_pd, _mm256_maskz_cvtepi64_pd, "avx512dq,avx512vl";
    __m256i, u64, 4; __m128, f32, 4; 4, __mmask8, u64_to_f32;
    _mm256_cvtepu64_ps, "avx512dq,avx512vl"; _mm256_mask_cvtepu64_ps, _mm256_maskz_cvtepu64_ps, "avx512dq,avx512vl";
    __m256i, u64, 4; __m256d, f64, 4; 4, __mmask8, u64_to_f64;
    _mm256_cvtepu64_pd, "avx512dq,avx512vl"; _mm256_mask_cvtepu64_pd, _mm256_maskz_cvtepu64_pd, "avx512dq,avx512vl";
    __m256, f32, 8; __m512d, f64, 8; 8, __mmask8, cast;
    _mm512_cvtps_pd, "avx512f"; _mm512_mask_cvtps_pd, _mm512_maskz_cvtps_pd, "avx512f";
    __m256, f32, 8; __m512i, i64, 8; 8, __mmask8, f32_to_i64;
    _mm512_cvtps_epi64, "avx512dq"; _mm512_mask_cvtps_epi64, _mm512_maskz_cvtps_epi64, "avx512dq";
    __m256, f32, 8; __m512i, i64, 8; 8, __mmask8, f32_trunc_i64;
    _mm512_cvttps_epi64, "avx512dq"; _mm512_mask_cvttps_epi64, _mm512_maskz_cvttps_epi64, "avx512dq";
    __m256, f32, 8; __m512i, u64, 8; 8, __mmask8, f32_to_u64;
    _mm512_cvtps_epu64, "avx512dq"; _mm512_mask_cvtps_epu64, _mm512_maskz_cvtps_epu64, "avx512dq";
    __m256, f32, 8; __m512i, u64, 8; 8, __mmask8, f32_trunc_u64;
    _mm512_cvttps_epu64, "avx512dq"; _mm512_mask_cvttps_epu64, _mm512_maskz_cvttps_epu64, "avx512dq";
    __m256i, i32, 8; __m512d, f64, 8; 8, __mmask8, i32_to_f64;
    _mm512_cvtepi32_pd, "avx512f"; _mm512_mask_cvtepi32_pd, _mm512_maskz_cvtepi32_pd, "avx512f";
    __m256i, u32, 8; __m512d, f64, 8; 8, __mmask8, u32_to_f64;
    _mm512_cvtepu32_pd, "avx512f"; _mm512_mask_cvtepu32_pd, _mm512_maskz_cvtepu32_pd, "avx512f";
    __m512, f32, 16; __m512i, i32, 16; 16, __mmask16, f32_to_i32;
    _mm512_cvtps_epi32, "avx512f"; _mm512_mask_cvtps_epi32, _mm512_maskz_cvtps_epi32, "avx512f";
    __m512, f32, 16; __m512i, i32, 16; 16, __mmask16, f32_trunc_i32;
    _mm512_cvttps_epi32, "avx512f"; _mm512_mask_cvttps_epi32, _mm512_maskz_cvttps_epi32, "avx512f";
    __m512, f32, 16; __m512i, u32, 16; 16, __mmask16, f32_to_u32;
    _mm512_cvtps_epu32, "avx512f"; _mm512_mask_cvtps_epu32, _mm512_maskz_cvtps_epu32, "avx512f";
    __m512, f32, 16; __m512i, u32, 16; 16, __mmask16, f32_trunc_u32;
    _mm512_cvttps_epu32, "avx512f"; _mm512_mask_cvttps_epu32, _mm512_maskz_cvttps_epu32, "avx512f";
    __m512d, f64, 8; __m256, f32, 8; 8, __mmask8, cast;
    _mm512_cvtpd_ps, "avx512f"; _mm512_mask_cvtpd_ps, _mm512_maskz_cvtpd_ps, "avx512f";
    __m512d, f64, 8; __m256i, i32, 8; 8, __mmask8, f64_to_i32;
    _mm512_cvtpd_epi32, "avx512f"; _mm512_mask_cvtpd_epi32, _mm512_maskz_cvtpd_epi32, "avx512f";
    __m512d, f64, 8; __m256i, i32, 8; 8, __mmask8, f64_trunc_i32;
    _mm512_cvttpd_epi32, "avx512f"; _mm512_mask_cvttpd_epi32, _mm512_maskz_cvttpd_epi32, "avx512f";
    __m512d, f64, 8; __m256i, u32, 8; 8, __mmask8, f64_to_u32;
    _mm512_cvtpd_epu32, "avx512f"; _mm512_mask_cvtpd_epu32, _mm512_maskz_cvtpd_epu32, "avx512f";
    __m512d, f64, 8; __m256i, u32, 8; 8, __mmask8, f64_trunc_u32;
    _mm512_cvttpd_epu32, "avx512f"; _mm512_mask_cvttpd_epu32, _mm512_maskz_cvttpd_epu32, "avx512f";
    __m512d, f64, 8; __m512i, i64, 8; 8, __mmask8, f64_to_i64;
    _mm512_cvtpd_epi64, "avx512dq"; _mm512_mask_cvtpd_epi64, _mm512_maskz_cvtpd_epi64, "avx512dq";
    __m512d, f64, 8; __m512i, i64, 8; 8, __mmask8, f64_trunc_i64;
    _mm512_cvttpd_epi64, "avx512dq"; _mm512_mask_cvttpd_epi64, _mm512_maskz_cvttpd_epi64, "avx512dq";
    __m512d, f64, 8; __m512i, u64, 8; 8, __mmask8, f64_to_u64;
    _mm512_cvtpd_epu64, "avx512dq"; _mm512_mask_cvtpd_epu64, _mm512_maskz_cvtpd_epu64, "avx512dq";
    __m512d, f64, 8; __m512i, u64, 8; 8, __mmask8, f64_trunc_u64;
    _mm512_cvttpd_epu64, "avx512dq"; _mm512_mask_cvttpd_epu64, _mm512_maskz_cvttpd_epu64, "avx512dq";
    __m512i, i32, 16; __m512, f32, 16; 16, __mmask16, i32_to_f32;
    _mm512_cvtepi32_ps, "avx512f"; _mm512_mask_cvtepi32_ps, _mm512_maskz_cvtepi32_ps, "avx512f";
    __m512i, i64, 8; __m256, f32, 8; 8, __mmask8, i64_to_f32;
    _mm512_cvtepi64_ps, "avx512dq"; _mm512_mask_cvtepi64_ps, _mm512_maskz_cvtepi64_ps, "avx512dq";
    __m512i, i64, 8; __m512d, f64, 8; 8, __mmask8, i64_to_f64;
    _mm512_cvtepi64_pd, "avx512dq"; _mm512_mask_cvtepi64_pd, _mm512_maskz_cvtepi64_pd, "avx512dq";
    __m512i, u32, 16; __m512, f32, 16; 16, __mmask16, u32_to_f32;
    _mm512_cvtepu32_ps, "avx512f"; _mm512_mask_cvtepu32_ps, _mm512_maskz_cvtepu32_ps, "avx512f";
    __m512i, u64, 8; __m256, f32, 8; 8, __mmask8, u64_to_f32;
    _mm512_cvtepu64_ps, "avx512dq"; _mm512_mask_cvtepu64_ps, _mm512_maskz_cvtepu64_ps, "avx512dq";
    __m512i, u64, 8; __m512d, f64, 8; 8, __mmask8, u64_to_f64;
    _mm512_cvtepu64_pd, "avx512dq"; _mm512_mask_cvtepu64_pd, _mm512_maskz_cvtepu64_pd, "avx512dq";
}

unmasked_conversions! {
    __m128, f32, 4; __m128d, f64, 2; 2, cast;
    _mm_cvtps_pd, "sse2";
    __m128, f32, 4; __m256d, f64, 4; 4, cast;
    _mm256_cvtps_pd, "avx";
}

rounded_conversions! {
    __m256, f32, 8; __m512d, f64, 8; 8, __mmask8, sae_f32_f64, exceptions, "avx512f";
    _mm512_cvt_roundps_pd, _mm512_mask_cvt_roundps_pd, _mm512_maskz_cvt_roundps_pd;
    __m256, f32, 8; __m512i, i64, 8; 8, __mmask8, round_f32_i64, embedded, "avx512dq";
    _mm512_cvt_roundps_epi64, _mm512_mask_cvt_roundps_epi64, _mm512_maskz_cvt_roundps_epi64;
    __m256, f32, 8; __m512i, i64, 8; 8, __mmask8, sae_f32_i64, exceptions, "avx512dq";
    _mm512_cvtt_roundps_epi64, _mm512_mask_cvtt_roundps_epi64, _mm512_maskz_cvtt_roundps_epi64;
    __m256, f32, 8; __m512i, u64, 8; 8, __mmask8, round_f32_u64, embedded, "avx512dq";
    _mm512_cvt_roundps_epu64, _mm512_mask_cvt_roundps_epu64, _mm512_maskz_cvt_roundps_epu64;
    __m256, f32, 8; __m512i, u64, 8; 8, __mmask8, sae_f32_u64, exceptions, "avx512dq";
    _mm512_cvtt_roundps_epu64, _mm512_mask_cvtt_roundps_epu64, _mm512_maskz_cvtt_roundps_epu64;
    __m512, f32, 16; __m512i, i32, 16; 16, __mmask16, round_f32_i32, embedded, "avx512f";
    _mm512_cvt_roundps_epi32, _mm512_mask_cvt_roundps_epi32, _mm512_maskz_cvt_roundps_epi32;
    __m512, f32, 16; __m512i, i32, 16; 16, __mmask16, sae_f32_i32, exceptions, "avx512f";
    _mm512_cvtt_roundps_epi32, _mm512_mask_cvtt_roundps_epi32, _mm512_maskz_cvtt_roundps_epi32;
    __m512, f32, 16; __m512i, u32, 16; 16, __mmask16, round_f32_u32, embedded, "avx512f";
    _mm512_cvt_roundps_epu32, _mm512_mask_cvt_roundps_epu32, _mm512_maskz_cvt_roundps_epu32;
    __m512, f32, 16; __m512i, u32, 16; 16, __mmask16, sae_f32_u32, exceptions, "avx512f";
    _mm512_cvtt_roundps_epu32, _mm512_mask_cvtt_roundps_epu32, _mm512_maskz_cvtt_roundps_epu32;
    __m512d, f64, 8; __m256, f32, 8; 8, __mmask8, round_f64_f32, embedded, "avx512f";
    _mm512_cvt_roundpd_ps, _mm512_mask_cvt_roundpd_ps, _mm512_maskz_cvt_roundpd_ps;
    __m512d, f64, 8; __m256i, i32, 8; 8, __mmask8, round_f64_i32, embedded, "avx512f";
    _mm512_cvt_roundpd_epi32, _mm512_mask_cvt_roundpd_epi32, _mm512_maskz_cvt_roundpd_epi32;
    __m512d, f64, 8; __m256i, i32, 8; 8, __mmask8, sae_f64_i32, exceptions, "avx512f";
    _mm512_cvtt_roundpd_epi32, _mm512_mask_cvtt_roundpd_epi32, _mm512_maskz_cvtt_roundpd_epi32;
    __m512d, f64, 8; __m256i, u32, 8; 8, __mmask8, round_f64_u32, embedded, "avx512f";
    _mm512_cvt_roundpd_epu32, _mm512_mask_cvt_roundpd_epu32, _mm512_maskz_cvt_roundpd_epu32;
    __m512d, f64, 8; __m256i, u32, 8; 8, __mmask8, sae_f64_u32, exceptions, "avx512f";
    _mm512_cvtt_roundpd_epu32, _mm512_mask_cvtt_roundpd_epu32, _mm512_maskz_cvtt_roundpd_epu32;
    __m512d, f64, 8; __m512i, i64, 8; 8, __mmask8, round_f64_i64, embedded, "avx512dq";
    _mm512_cvt_roundpd_epi64, _mm512_mask_cvt_roundpd_epi64, _mm512_maskz_cvt_roundpd_epi64;
    __m512d, f64, 8; __m512i, i64, 8; 8, __mmask8, sae_f64_i64, exceptions, "avx512dq";
    _mm512_cvtt_roundpd_epi64, _mm512_mask_cvtt_roundpd_epi64, _mm512_maskz_cvtt_roundpd_epi64;
    __m512d, f64, 8; __m512i, u64, 8; 8, __mmask8, round_f64_u64, embedded, "avx512dq";
    _mm512_cvt_roundpd_epu64, _mm512_mask_cvt_roundpd_epu64, _mm512_maskz_cvt_roundpd_epu64;
    __m512d, f64, 8; __m512i, u64, 8; 8, __mmask8, sae_f64_u64, exceptions, "avx512dq";
    _mm512_cvtt_roundpd_epu64, _mm512_mask_cvtt_roundpd_epu64, _mm512_maskz_cvtt_roundpd_epu64;
    __m512i, i32, 16; __m512, f32, 16; 16, __mmask16, round_i32_f32, embedded, "avx512f";
    _mm512_cvt_roundepi32_ps, _mm512_mask_cvt_roundepi32_ps, _mm512_maskz_cvt_roundepi32_ps;
    __m512i, i64, 8; __m256, f32, 8; 8, __mmask8, round_i64_f32, embedded, "avx512dq";
    _mm512_cvt_roundepi64_ps, _mm512_mask_cvt_roundepi64_ps, _mm512_maskz_cvt_roundepi64_ps;
    __m512i, i64, 8; __m512d, f64, 8; 8, __mmask8, round_i64_f64, embedded, "avx512dq";
    _mm512_cvt_roundepi64_pd, _mm512_mask_cvt_roundepi64_pd, _mm512_maskz_cvt_roundepi64_pd;
    __m512i, u32, 16; __m512, f32, 16; 16, __mmask16, round_u32_f32, embedded, "avx512f";
    _mm512_cvt_roundepu32_ps, _mm512_mask_cvt_roundepu32_ps, _mm512_maskz_cvt_roundepu32_ps;
    __m512i, u64, 8; __m256, f32, 8; 8, __mmask8, round_u64_f32, embedded, "avx512dq";
    _mm512_cvt_roundepu64_ps, _mm512_mask_cvt_roundepu64_ps, _mm512_maskz_cvt_roundepu64_ps;
    __m512i, u64, 8; __m512d, f64, 8; 8, __mmask8, round_u64_f64, embedded, "avx512dq";
    _mm512_cvt_roundepu64_pd, _mm512_mask_cvt_roundepu64_pd, _mm512_maskz_cvt_roundepu64_pd;
}

rounded_scalar_resizes! {
    __m128, __m128d, round_f64_f32, embedded; _mm_cvt_roundsd_ss, _mm_mask_cvt_roundsd_ss, _mm_maskz_cvt_roundsd_ss;
    __m128d, __m128, sae_f32_f64, exceptions; _mm_cvt_roundss_sd, _mm_mask_cvt_roundss_sd, _mm_maskz_cvt_roundss_sd;
}

rounded_scalar_int_results! {
    _mm_cvt_roundsd_i32, __m128d, i32, round_f64_i32, embedded;
    _mm_cvt_roundsd_i64, __m128d, i64, round_f64_i64, embedded;
    _mm_cvt_roundsd_si32, __m128d, i32, round_f64_i32, embedded;
    _mm_cvt_roundsd_si64, __m128d, i64, round_f64_i64, embedded;
    _mm_cvt_roundsd_u32, __m128d, u32, round_f64_u32, embedded;
    _mm_cvt_roundsd_u64, __m128d, u64, round_f64_u64, embedded;
    _mm_cvt_roundss_i32, __m128, i32, round_f32_i32, embedded;
    _mm_cvt_roundss_i64, __m128, i64, round_f32_i64, embedded;
    _mm_cvt_roundss_si32, __m128, i32, round_f32_i32, embedded;
    _mm_cvt_roundss_si64, __m128, i64, round_f32_i64, embedded;
    _mm_cvt_roundss_u32, __m128, u32, round_f32_u32, embedded;
    _mm_cvt_roundss_u64, __m128, u64, round_f32_u64, embedded;
    _mm_cvtt_roundsd_i32, __m128d, i32, sae_f64_i32, exceptions;
    _mm_cvtt_roundsd_i64, __m128d, i64, sae_f64_i64, exceptions;
    _mm_cvtt_roundsd_si32, __m128d, i32, sae_f64_i32, exceptions;
    _mm_cvtt_roundsd_si64, __m128d, i64, sae_f64_i64, exceptions;
    _mm_cvtt_roundsd_u32, __m128d, u32, sae_f64_u32, exceptions;
    _mm_cvtt_roundsd_u64, __m128d, u64, sae_f64_u64, exceptions;
    _mm_cvtt_roundss_i32, __m128, i32, sae_f32_i32, exceptions;
    _mm_cvtt_roundss_i64, __m128, i64, sae_f32_i64, exceptions;
    _mm_cvtt_roundss_si32, __m128, i32, sae_f32_i32, exceptions;
    _mm_cvtt_roundss_si64, __m128, i64, sae_f32_i64, exceptions;
    _mm_cvtt_roundss_u32, __m128, u32, sae_f32_u32, exceptions;
    _mm_cvtt_roundss_u64, __m128, u64, sae_f32_u64, exceptions;
}

rounded_scalar_float_results! {
    _mm_cvt_roundi32_ss, __m128, i32, round_i32_f32;
    _mm_cvt_roundi64_sd, __m128d, i64, round_i64_f64;
    _mm_cvt_roundi64_ss, __m128, i64, round_i64_f32;
    _mm_cvt_roundsi32_ss, __m128, i32, round_i32_f32;
    _mm_cvt_roundsi64_sd, __m128d, i64, round_i64_f64;
    _mm_cvt_roundsi64_ss, __m128, i64, round_i64_f32;
    _mm_cvt_roundu32_ss, __m128, u32, round_u32_f32;
    _mm_cvt_roundu64_sd, __m128d, u64, round_u64_f64;
    _mm_cvt_roundu64_ss, __m128, u64, round_u64_f32;
}

scalar_int_to_float! {
    _mm_cvti32_sd, __m128d, i32, i32_to_f64, "avx512f";
    _mm_cvti32_ss, __m128, i32, i32_to_f32, "avx512f";
    _mm_cvti64_sd, __m128d, i64, i64_to_f64, "avx512f";
    _mm_cvti64_ss, __m128, i64, i64_to_f32, "avx512f";
    _mm_cvtsi32_sd, __m128d, i32, i32_to_f64, "sse2";
    _mm_cvtsi32_ss, __m128, i32, i32_to_f32, "sse";
    _mm_cvtsi64_sd, __m128d, i64, i64_to_f64, "sse2";
    _mm_cvtsi64_ss, __m128, i64, i64_to_f32, "sse";
    _mm_cvtu32_sd, __m128d, u32, u32_to_f64, "avx512f";
    _mm_cvtu32_ss, __m128, u32, u32_to_f32, "avx512f";
    _mm_cvtu64_sd, __m128d, u64, u64_to_f64, "avx512f";
    _mm_cvtu64_ss, __m128, u64, u64_to_f32, "avx512f";
}
