//! AVX-512 operations on pairs of binary16 real and imaginary lanes.
use super::{__m128h, __m256h, __m512h, __mmask8, __mmask16, packed128, packed256, packed512, scalar_three};

fn low_pair(value: __m128h) -> u32 {
    value.0[0] as u32 | (value.0[1] as u32) << 16
}

fn with_low_pair(mut value: __m128h, pair: u32) -> __m128h {
    value.0[0] = pair as u16;
    value.0[1] = (pair >> 16) as u16;
    value
}

macro_rules! scalar_complex_mul {
    ($($mnemonic:literal, $p1:literal;
        $([$control:ident; $i:literal, $j:literal, $k:literal])?
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512fp16")]
        $(#[rustc_legacy_const_generics($i)])?
        pub fn $plain $(<const $control: i32>)? (a: __m128h, b: __m128h) -> __m128h {
            $(check_rounding!(embedded, $control);)?
            let pair = half_instruction!([$(embedded $control)?]; scalar_three, 0xf6, $p1, 0xd7;
                [0x08, 0x18, 0x38, 0x58, 0x78]; 0, low_pair(a), low_pair(b));
            with_low_pair(a, pair)
        }

        #[target_feature(enable = "avx512fp16")]
        $(#[rustc_legacy_const_generics($j)])?
        pub fn $merge $(<const $control: i32>)? (source: __m128h, mask: __mmask8, a: __m128h, b: __m128h) -> __m128h {
            $(check_rounding!(embedded, $control);)?
            let pair = if mask & 1 != 0 {
                half_instruction!([$(embedded $control)?]; scalar_three, 0xf6, $p1, 0xd7;
                    [0x08, 0x18, 0x38, 0x58, 0x78]; 0, low_pair(a), low_pair(b))
            } else {
                low_pair(source)
            };
            with_low_pair(a, pair)
        }

        #[target_feature(enable = "avx512fp16")]
        $(#[rustc_legacy_const_generics($k)])?
        pub fn $zero $(<const $control: i32>)? (mask: __mmask8, a: __m128h, b: __m128h) -> __m128h {
            $(check_rounding!(embedded, $control);)?
            let pair = if mask & 1 != 0 {
                half_instruction!([$(embedded $control)?]; scalar_three, 0xf6, $p1, 0xd7;
                    [0x08, 0x18, 0x38, 0x58, 0x78]; 0, low_pair(a), low_pair(b))
            } else {
                0
            };
            with_low_pair(a, pair)
        }
    )+};
}

macro_rules! packed_complex_fused {
    ($($vec:ident, $pairs:literal, $mask:ty, $feature:literal, $kernel:ident, $default:literal, $default_zero:literal;
        $mnemonic:literal, $p1:literal;
        $([$control:ident; $unmasked:literal, $masked:literal])?
        $plain:ident, $merge:ident, $third:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($unmasked)])?
        pub fn $plain $(<const $control: i32>)? (a: $vec, b: $vec, c: $vec) -> $vec {
            $(check_rounding!(embedded, $control);)?
            half_instruction!([$(embedded $control)?]; $kernel, 0xf6, $p1, 0x56;
                [$default, 0x19, 0x39, 0x59, 0x79]; c, u32::MAX, a, b)
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($masked)])?
        pub fn $merge $(<const $control: i32>)? (a: $vec, mask: $mask, b: $vec, c: $vec) -> $vec {
            $(check_rounding!(embedded, $control);)?
            let mut result = half_instruction!([$(embedded $control)?]; $kernel, 0xf6, $p1, 0x56;
                [$default, 0x19, 0x39, 0x59, 0x79]; c, mask as u32, a, b);
            for i in 0..$pairs {
                if (mask >> i) & 1 == 0 {
                    result.0[2 * i] = a.0[2 * i];
                    result.0[2 * i + 1] = a.0[2 * i + 1];
                }
            }
            result
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($masked)])?
        pub fn $third $(<const $control: i32>)? (a: $vec, b: $vec, c: $vec, mask: $mask) -> $vec {
            $(check_rounding!(embedded, $control);)?
            half_instruction!([$(embedded $control)?]; $kernel, 0xf6, $p1, 0x56;
                [$default, 0x19, 0x39, 0x59, 0x79]; c, mask as u32, a, b)
        }

        #[target_feature(enable = $feature)]
        $(#[rustc_legacy_const_generics($masked)])?
        pub fn $zero $(<const $control: i32>)? (mask: $mask, a: $vec, b: $vec, c: $vec) -> $vec {
            $(check_rounding!(embedded, $control);)?
            half_instruction!([$(embedded $control)?]; $kernel, 0xf6, $p1, 0x56;
                [$default_zero, 0x99, 0xB9, 0xD9, 0xF9]; c, mask as u32, a, b)
        }
    )+};
}

macro_rules! scalar_complex_fused {
    ($($mnemonic:literal, $p1:literal;
        $([$control:ident; $unmasked:literal, $masked:literal])?
        $plain:ident, $merge:ident, $third:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = "avx512fp16")]
        $(#[rustc_legacy_const_generics($unmasked)])?
        pub fn $plain $(<const $control: i32>)? (a: __m128h, b: __m128h, c: __m128h) -> __m128h {
            $(check_rounding!(embedded, $control);)?
            let pair = half_instruction!([$(embedded $control)?]; scalar_three, 0xf6, $p1, 0x57;
                [0x08, 0x18, 0x38, 0x58, 0x78]; low_pair(c), low_pair(a), low_pair(b));
            with_low_pair(a, pair)
        }

        #[target_feature(enable = "avx512fp16")]
        $(#[rustc_legacy_const_generics($masked)])?
        pub fn $merge $(<const $control: i32>)? (a: __m128h, mask: __mmask8, b: __m128h, c: __m128h) -> __m128h {
            $(check_rounding!(embedded, $control);)?
            if mask & 1 == 0 {
                return a;
            }
            let pair = half_instruction!([$(embedded $control)?]; scalar_three, 0xf6, $p1, 0x57;
                [0x08, 0x18, 0x38, 0x58, 0x78]; low_pair(c), low_pair(a), low_pair(b));
            with_low_pair(a, pair)
        }

        #[target_feature(enable = "avx512fp16")]
        $(#[rustc_legacy_const_generics($masked)])?
        pub fn $third $(<const $control: i32>)? (a: __m128h, b: __m128h, c: __m128h, mask: __mmask8) -> __m128h {
            $(check_rounding!(embedded, $control);)?
            if mask & 1 == 0 {
                return c;
            }
            let pair = half_instruction!([$(embedded $control)?]; scalar_three, 0xf6, $p1, 0x57;
                [0x08, 0x18, 0x38, 0x58, 0x78]; low_pair(c), low_pair(a), low_pair(b));
            with_low_pair(c, pair)
        }

        #[target_feature(enable = "avx512fp16")]
        $(#[rustc_legacy_const_generics($masked)])?
        pub fn $zero $(<const $control: i32>)? (mask: __mmask8, a: __m128h, b: __m128h, c: __m128h) -> __m128h {
            $(check_rounding!(embedded, $control);)?
            let pair = if mask & 1 != 0 {
                half_instruction!([$(embedded $control)?]; scalar_three, 0xf6, $p1, 0x57;
                    [0x08, 0x18, 0x38, 0x58, 0x78]; low_pair(c), low_pair(a), low_pair(b))
            } else {
                0
            };
            with_low_pair(a, pair)
        }
    )+};
}

macro_rules! half_conjugates {
    ($($vec:ident, $pairs:literal, $lanes:literal, $mask:ty, $feature:literal;
        $plain:ident, $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(value: $vec) -> $vec {
            $merge(value, !0, value)
        }

        #[target_feature(enable = $feature)]
        pub fn $merge(mut source: $vec, mask: $mask, value: $vec) -> $vec {
            for i in 0..$pairs {
                if (mask >> i) & 1 != 0 {
                    source.0[2 * i] = value.0[2 * i];
                    source.0[2 * i + 1] = value.0[2 * i + 1] ^ 0x8000;
                }
            }
            source
        }

        #[target_feature(enable = $feature)]
        pub fn $zero(mask: $mask, value: $vec) -> $vec {
            $merge($vec([0; $lanes]), mask, value)
        }
    )+};
}

half_conjugates! {
    __m128h, 4, 8, __mmask8, "avx512fp16,avx512vl";
    _mm_conj_pch, _mm_mask_conj_pch, _mm_maskz_conj_pch;
    __m256h, 8, 16, __mmask8, "avx512fp16,avx512vl";
    _mm256_conj_pch, _mm256_mask_conj_pch, _mm256_maskz_conj_pch;
    __m512h, 16, 32, __mmask16, "avx512fp16";
    _mm512_conj_pch, _mm512_mask_conj_pch, _mm512_maskz_conj_pch;
}

packed_complex_fused! {
    __m128h, 4, __mmask8, "avx512fp16,avx512vl", packed128, 0x09, 0x89;
    "vfcmaddcph", 0x77;
    _mm_fcmadd_pch, _mm_mask_fcmadd_pch, _mm_mask3_fcmadd_pch, _mm_maskz_fcmadd_pch;
    __m128h, 4, __mmask8, "avx512fp16,avx512vl", packed128, 0x09, 0x89;
    "vfmaddcph", 0x76;
    _mm_fmadd_pch, _mm_mask_fmadd_pch, _mm_mask3_fmadd_pch, _mm_maskz_fmadd_pch;
    __m256h, 8, __mmask8, "avx512fp16,avx512vl", packed256, 0x29, 0xa9;
    "vfcmaddcph", 0x77;
    _mm256_fcmadd_pch, _mm256_mask_fcmadd_pch, _mm256_mask3_fcmadd_pch, _mm256_maskz_fcmadd_pch;
    __m256h, 8, __mmask8, "avx512fp16,avx512vl", packed256, 0x29, 0xa9;
    "vfmaddcph", 0x76;
    _mm256_fmadd_pch, _mm256_mask_fmadd_pch, _mm256_mask3_fmadd_pch, _mm256_maskz_fmadd_pch;
    __m512h, 16, __mmask16, "avx512fp16", packed512, 0x49, 0xc9;
    "vfcmaddcph", 0x77;
    _mm512_fcmadd_pch, _mm512_mask_fcmadd_pch, _mm512_mask3_fcmadd_pch, _mm512_maskz_fcmadd_pch;
    __m512h, 16, __mmask16, "avx512fp16", packed512, 0x49, 0xc9;
    "vfcmaddcph", 0x77;
    [ROUNDING; 3, 4]
    _mm512_fcmadd_round_pch, _mm512_mask_fcmadd_round_pch, _mm512_mask3_fcmadd_round_pch, _mm512_maskz_fcmadd_round_pch;
    __m512h, 16, __mmask16, "avx512fp16", packed512, 0x49, 0xc9;
    "vfmaddcph", 0x76;
    _mm512_fmadd_pch, _mm512_mask_fmadd_pch, _mm512_mask3_fmadd_pch, _mm512_maskz_fmadd_pch;
    __m512h, 16, __mmask16, "avx512fp16", packed512, 0x49, 0xc9;
    "vfmaddcph", 0x76;
    [ROUNDING; 3, 4]
    _mm512_fmadd_round_pch, _mm512_mask_fmadd_round_pch, _mm512_mask3_fmadd_round_pch, _mm512_maskz_fmadd_round_pch;
}

packed_half_intrinsics! {
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vfcmulcph", 0xf6, 0x77, 0xd6, (a, b);
    _mm_cmul_pch, _mm_mask_cmul_pch, _mm_maskz_cmul_pch;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vfcmulcph", 0xf6, 0x77, 0xd6, (a, b);
    _mm_fcmul_pch, _mm_mask_fcmul_pch, _mm_maskz_fcmul_pch;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vfmulcph", 0xf6, 0x76, 0xd6, (a, b);
    _mm_fmul_pch, _mm_mask_fmul_pch, _mm_maskz_fmul_pch;
    __m128h, 8, __mmask8, "avx512fp16,avx512vl", packed128, 0x09;
    "vfmulcph", 0xf6, 0x76, 0xd6, (a, b);
    _mm_mul_pch, _mm_mask_mul_pch, _mm_maskz_mul_pch;
    __m256h, 16, __mmask8, "avx512fp16,avx512vl", packed256, 0x29;
    "vfcmulcph", 0xf6, 0x77, 0xd6, (a, b);
    _mm256_cmul_pch, _mm256_mask_cmul_pch, _mm256_maskz_cmul_pch;
    __m256h, 16, __mmask8, "avx512fp16,avx512vl", packed256, 0x29;
    "vfcmulcph", 0xf6, 0x77, 0xd6, (a, b);
    _mm256_fcmul_pch, _mm256_mask_fcmul_pch, _mm256_maskz_fcmul_pch;
    __m256h, 16, __mmask8, "avx512fp16,avx512vl", packed256, 0x29;
    "vfmulcph", 0xf6, 0x76, 0xd6, (a, b);
    _mm256_fmul_pch, _mm256_mask_fmul_pch, _mm256_maskz_fmul_pch;
    __m256h, 16, __mmask8, "avx512fp16,avx512vl", packed256, 0x29;
    "vfmulcph", 0xf6, 0x76, 0xd6, (a, b);
    _mm256_mul_pch, _mm256_mask_mul_pch, _mm256_maskz_mul_pch;
    __m512h, 32, __mmask16, "avx512fp16", packed512, 0x49;
    "vfcmulcph", 0xf6, 0x77, 0xd6, (a, b);
    _mm512_cmul_pch, _mm512_mask_cmul_pch, _mm512_maskz_cmul_pch;
    __m512h, 32, __mmask16, "avx512fp16", packed512, 0x49;
    "vfcmulcph", 0xf6, 0x77, 0xd6, (a, b);
    [embedded ROUNDING; 2, 4, 3]
    _mm512_cmul_round_pch, _mm512_mask_cmul_round_pch, _mm512_maskz_cmul_round_pch;
    __m512h, 32, __mmask16, "avx512fp16", packed512, 0x49;
    "vfcmulcph", 0xf6, 0x77, 0xd6, (a, b);
    _mm512_fcmul_pch, _mm512_mask_fcmul_pch, _mm512_maskz_fcmul_pch;
    __m512h, 32, __mmask16, "avx512fp16", packed512, 0x49;
    "vfcmulcph", 0xf6, 0x77, 0xd6, (a, b);
    [embedded ROUNDING; 2, 4, 3]
    _mm512_fcmul_round_pch, _mm512_mask_fcmul_round_pch, _mm512_maskz_fcmul_round_pch;
    __m512h, 32, __mmask16, "avx512fp16", packed512, 0x49;
    "vfmulcph", 0xf6, 0x76, 0xd6, (a, b);
    _mm512_fmul_pch, _mm512_mask_fmul_pch, _mm512_maskz_fmul_pch;
    __m512h, 32, __mmask16, "avx512fp16", packed512, 0x49;
    "vfmulcph", 0xf6, 0x76, 0xd6, (a, b);
    [embedded ROUNDING; 2, 4, 3]
    _mm512_fmul_round_pch, _mm512_mask_fmul_round_pch, _mm512_maskz_fmul_round_pch;
    __m512h, 32, __mmask16, "avx512fp16", packed512, 0x49;
    "vfmulcph", 0xf6, 0x76, 0xd6, (a, b);
    _mm512_mul_pch, _mm512_mask_mul_pch, _mm512_maskz_mul_pch;
    __m512h, 32, __mmask16, "avx512fp16", packed512, 0x49;
    "vfmulcph", 0xf6, 0x76, 0xd6, (a, b);
    [embedded ROUNDING; 2, 4, 3]
    _mm512_mul_round_pch, _mm512_mask_mul_round_pch, _mm512_maskz_mul_round_pch;
}

scalar_complex_fused! {
    "vfcmaddcsh", 0x77;
    _mm_fcmadd_sch, _mm_mask_fcmadd_sch, _mm_mask3_fcmadd_sch, _mm_maskz_fcmadd_sch;
    "vfcmaddcsh", 0x77;
    [ROUNDING; 3, 4]
    _mm_fcmadd_round_sch, _mm_mask_fcmadd_round_sch, _mm_mask3_fcmadd_round_sch, _mm_maskz_fcmadd_round_sch;
    "vfmaddcsh", 0x76;
    _mm_fmadd_sch, _mm_mask_fmadd_sch, _mm_mask3_fmadd_sch, _mm_maskz_fmadd_sch;
    "vfmaddcsh", 0x76;
    [ROUNDING; 3, 4]
    _mm_fmadd_round_sch, _mm_mask_fmadd_round_sch, _mm_mask3_fmadd_round_sch, _mm_maskz_fmadd_round_sch;
}

scalar_complex_mul! {
    "vfcmulcsh", 0x77;
    _mm_cmul_sch, _mm_mask_cmul_sch, _mm_maskz_cmul_sch;
    "vfcmulcsh", 0x77;
    [ROUNDING; 2, 4, 3]
    _mm_cmul_round_sch, _mm_mask_cmul_round_sch, _mm_maskz_cmul_round_sch;
    "vfcmulcsh", 0x77;
    _mm_fcmul_sch, _mm_mask_fcmul_sch, _mm_maskz_fcmul_sch;
    "vfcmulcsh", 0x77;
    [ROUNDING; 2, 4, 3]
    _mm_fcmul_round_sch, _mm_mask_fcmul_round_sch, _mm_maskz_fcmul_round_sch;
    "vfmulcsh", 0x76;
    _mm_fmul_sch, _mm_mask_fmul_sch, _mm_maskz_fmul_sch;
    "vfmulcsh", 0x76;
    [ROUNDING; 2, 4, 3]
    _mm_fmul_round_sch, _mm_mask_fmul_round_sch, _mm_maskz_fmul_round_sch;
    "vfmulcsh", 0x76;
    _mm_mul_sch, _mm_mask_mul_sch, _mm_maskz_mul_sch;
    "vfmulcsh", 0x76;
    [ROUNDING; 2, 4, 3]
    _mm_mul_round_sch, _mm_mask_mul_round_sch, _mm_maskz_mul_round_sch;
}
