//! Predicate masks and tests on packed bit patterns.
use super::{
    __m128, __m128d, __m128i, __m256, __m256d, __m256i, __m512i, __mmask8, __mmask16, __mmask32,
    __mmask64,
};
use crate::mem::transmute;

macro_rules! sign_masks {
    ($($name:ident, $vec:ty, $lane:ty, $count:literal, $mask:ty, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(value: $vec) -> $mask {
            // SAFETY: interpreting all bytes as signed lanes preserves the sign bits.
            let lanes: [$lane; $count] = unsafe { transmute(value) };
            let mut mask: $mask = 0;
            for i in 0..$count {
                mask |= ((lanes[i] < 0) as $mask) << i;
            }
            mask
        }
    )+};
}

macro_rules! expanded_masks {
    ($($name:ident, $vec:ty, $lane:ty, $count:literal, $mask:ty, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(mask: $mask) -> $vec {
            let mut lanes: [$lane; $count] = [0; $count];
            for i in 0..$count {
                if (mask >> i) & 1 != 0 {
                    lanes[i] = -1;
                }
            }
            // SAFETY: the signed array initializes every output bit.
            unsafe { transmute(lanes) }
        }
    )+};
}

fn vector_test<const N: usize>(a: [u64; N], b: [u64; N], bit_mask: u64) -> (bool, bool) {
    let mut any_one = false;
    let mut any_zero = false;
    for i in 0..N {
        let active = b[i] & bit_mask;
        any_one |= a[i] & active != 0;
        any_zero |= !a[i] & active != 0;
    }
    (any_one, any_zero)
}

macro_rules! vector_test_result {
    (zero, $flags:expr) => { !($flags).0 };
    (contained, $flags:expr) => { !($flags).1 };
    (mixed, $flags:expr) => {{
        let (any_one, any_zero) = $flags;
        any_one && any_zero
    }};
}

macro_rules! vector_tests {
    ($($name:ident, $vec:ty, $words:literal, $bit_mask:expr, $predicate:ident, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec, b: $vec) -> i32 {
            // SAFETY: the arrays contain all bits of both vectors.
            let (a, b): ([u64; $words], [u64; $words]) = unsafe { (transmute(a), transmute(b)) };
            vector_test_result!($predicate, vector_test(a, b, $bit_mask)) as i32
        }
    )+};
}

#[target_feature(enable = "sse4.1")]
pub fn _mm_test_all_ones(value: __m128i) -> i32 {
    (value.0 == [u8::MAX; 16]) as i32
}

macro_rules! mask_ops {
    (
        $mask:ty, $feature:literal, $add_feature:literal, $test_feature:literal;
        $add:ident, $and:ident, $and_not:ident, $not:ident, $or:ident, $xor:ident, $xnor:ident;
        $or_test:ident, $or_carry:ident, $or_zero:ident;
        $and_test:ident, $and_carry:ident, $and_zero:ident;
        $left:ident, $right:ident, $load:ident, $store:ident
    ) => {
        #[target_feature(enable = $add_feature)]
        pub fn $add(a: $mask, b: $mask) -> $mask {
            a.wrapping_add(b)
        }

        #[target_feature(enable = $feature)]
        pub fn $and(a: $mask, b: $mask) -> $mask { a & b }
        #[target_feature(enable = $feature)]
        pub fn $and_not(a: $mask, b: $mask) -> $mask { !a & b }
        #[target_feature(enable = $feature)]
        pub fn $not(a: $mask) -> $mask { !a }
        #[target_feature(enable = $feature)]
        pub fn $or(a: $mask, b: $mask) -> $mask { a | b }
        #[target_feature(enable = $feature)]
        pub fn $xor(a: $mask, b: $mask) -> $mask { a ^ b }
        #[target_feature(enable = $feature)]
        pub fn $xnor(a: $mask, b: $mask) -> $mask { !(a ^ b) }

        #[target_feature(enable = $feature)]
        pub unsafe fn $or_test(a: $mask, b: $mask, all_ones: *mut u8) -> u8 {
            let combined = a | b;
            // SAFETY: the caller provides a writable flag byte.
            unsafe { *all_ones = (combined == <$mask>::MAX) as u8 };
            (combined == 0) as u8
        }
        #[target_feature(enable = $feature)]
        pub fn $or_carry(a: $mask, b: $mask) -> u8 {
            ((a | b) == <$mask>::MAX) as u8
        }
        #[target_feature(enable = $feature)]
        pub fn $or_zero(a: $mask, b: $mask) -> u8 { ((a | b) == 0) as u8 }

        #[target_feature(enable = $test_feature)]
        pub unsafe fn $and_test(a: $mask, b: $mask, contained: *mut u8) -> u8 {
            // SAFETY: the caller provides a writable flag byte.
            unsafe { *contained = ((!a & b) == 0) as u8 };
            ((a & b) == 0) as u8
        }
        #[target_feature(enable = $test_feature)]
        pub fn $and_carry(a: $mask, b: $mask) -> u8 { ((!a & b) == 0) as u8 }
        #[target_feature(enable = $test_feature)]
        pub fn $and_zero(a: $mask, b: $mask) -> u8 { ((a & b) == 0) as u8 }

        #[rustc_legacy_const_generics(1)]
        #[target_feature(enable = $feature)]
        pub fn $left<const COUNT: u32>(a: $mask) -> $mask {
            a.unbounded_shl(COUNT)
        }
        #[rustc_legacy_const_generics(1)]
        #[target_feature(enable = $feature)]
        pub fn $right<const COUNT: u32>(a: $mask) -> $mask {
            a.unbounded_shr(COUNT)
        }

        #[target_feature(enable = $feature)]
        pub unsafe fn $load(address: *const $mask) -> $mask {
            // SAFETY: the caller provides an aligned, readable mask.
            unsafe { *address }
        }
        #[target_feature(enable = $feature)]
        pub unsafe fn $store(address: *mut $mask, value: $mask) {
            // SAFETY: the caller provides an aligned, writable mask.
            unsafe { *address = value };
        }
    };
}

mask_ops! {
    __mmask8, "avx512dq", "avx512dq", "avx512dq";
    _kadd_mask8, _kand_mask8, _kandn_mask8, _knot_mask8, _kor_mask8, _kxor_mask8, _kxnor_mask8;
    _kortest_mask8_u8, _kortestc_mask8_u8, _kortestz_mask8_u8;
    _ktest_mask8_u8, _ktestc_mask8_u8, _ktestz_mask8_u8;
    _kshiftli_mask8, _kshiftri_mask8, _load_mask8, _store_mask8
}
mask_ops! {
    __mmask16, "avx512f", "avx512dq", "avx512dq";
    _kadd_mask16, _kand_mask16, _kandn_mask16, _knot_mask16, _kor_mask16, _kxor_mask16, _kxnor_mask16;
    _kortest_mask16_u8, _kortestc_mask16_u8, _kortestz_mask16_u8;
    _ktest_mask16_u8, _ktestc_mask16_u8, _ktestz_mask16_u8;
    _kshiftli_mask16, _kshiftri_mask16, _load_mask16, _store_mask16
}
mask_ops! {
    __mmask32, "avx512bw", "avx512bw", "avx512bw";
    _kadd_mask32, _kand_mask32, _kandn_mask32, _knot_mask32, _kor_mask32, _kxor_mask32, _kxnor_mask32;
    _kortest_mask32_u8, _kortestc_mask32_u8, _kortestz_mask32_u8;
    _ktest_mask32_u8, _ktestc_mask32_u8, _ktestz_mask32_u8;
    _kshiftli_mask32, _kshiftri_mask32, _load_mask32, _store_mask32
}
mask_ops! {
    __mmask64, "avx512bw", "avx512bw", "avx512bw";
    _kadd_mask64, _kand_mask64, _kandn_mask64, _knot_mask64, _kor_mask64, _kxor_mask64, _kxnor_mask64;
    _kortest_mask64_u8, _kortestc_mask64_u8, _kortestz_mask64_u8;
    _ktest_mask64_u8, _ktestc_mask64_u8, _ktestz_mask64_u8;
    _kshiftli_mask64, _kshiftri_mask64, _load_mask64, _store_mask64
}

macro_rules! conversions {
    ($($to:ident, $from:ident, $mask:ty, $feature:literal);+ $(;)?) => {$(
        #[target_feature(enable = $feature)]
        pub fn $to(value: $mask) -> u32 { value as u32 }
        #[target_feature(enable = $feature)]
        pub fn $from(value: u32) -> $mask { value as $mask }
    )+};
}

conversions! {
    _cvtmask8_u32, _cvtu32_mask8, __mmask8, "avx512dq";
    _cvtmask16_u32, _cvtu32_mask16, __mmask16, "avx512f";
    _cvtmask32_u32, _cvtu32_mask32, __mmask32, "avx512bw";
}

#[target_feature(enable = "avx512bw")]
pub fn _cvtmask64_u64(value: __mmask64) -> u64 {
    value
}

#[target_feature(enable = "avx512bw")]
pub fn _cvtu64_mask64(value: u64) -> __mmask64 {
    value
}

#[target_feature(enable = "avx512f")]
pub fn _mm512_int2mask(value: i32) -> __mmask16 {
    value as __mmask16
}

#[target_feature(enable = "avx512f")]
pub fn _mm512_mask2int(value: __mmask16) -> i32 {
    i32::from(value)
}

macro_rules! legacy_binary {
    ($($name:ident, $op:ident);+ $(;)?) => {$(
        #[target_feature(enable = "avx512f")]
        pub fn $name(a: __mmask16, b: __mmask16) -> __mmask16 { $op(a, b) }
    )+};
}

legacy_binary! {
    _mm512_kand, _kand_mask16;
    _mm512_kandn, _kandn_mask16;
    _mm512_kor, _kor_mask16;
    _mm512_kxor, _kxor_mask16;
    _mm512_kxnor, _kxnor_mask16;
}

#[target_feature(enable = "avx512f")]
pub fn _mm512_knot(a: __mmask16) -> __mmask16 { !a }
#[target_feature(enable = "avx512f")]
pub fn _mm512_kmov(a: __mmask16) -> __mmask16 { a }
#[target_feature(enable = "avx512f")]
pub fn _mm512_kortestc(a: __mmask16, b: __mmask16) -> i32 { _kortestc_mask16_u8(a, b) as i32 }
#[target_feature(enable = "avx512f")]
pub fn _mm512_kortestz(a: __mmask16, b: __mmask16) -> i32 { _kortestz_mask16_u8(a, b) as i32 }

#[target_feature(enable = "avx512f")]
pub fn _mm512_kunpackb(a: __mmask16, b: __mmask16) -> __mmask16 { (a << 8) | (b & 0xff) }
#[target_feature(enable = "avx512bw")]
pub fn _mm512_kunpackw(a: __mmask32, b: __mmask32) -> __mmask32 { (a << 16) | (b & 0xffff) }
#[target_feature(enable = "avx512bw")]
pub fn _mm512_kunpackd(a: __mmask64, b: __mmask64) -> __mmask64 {
    (a << 32) | (b & 0xffff_ffff)
}

sign_masks! {
    _mm256_movemask_pd, __m256d, i64, 4, i32, "avx";
    _mm256_movemask_ps, __m256, i32, 8, i32, "avx";
    _mm256_movepi16_mask, __m256i, i16, 16, __mmask16, "avx512bw,avx512vl";
    _mm256_movepi32_mask, __m256i, i32, 8, __mmask8, "avx512dq,avx512vl";
    _mm256_movepi64_mask, __m256i, i64, 4, __mmask8, "avx512dq,avx512vl";
    _mm256_movepi8_mask, __m256i, i8, 32, __mmask32, "avx512bw,avx512vl";
    _mm512_movepi16_mask, __m512i, i16, 32, __mmask32, "avx512bw";
    _mm512_movepi32_mask, __m512i, i32, 16, __mmask16, "avx512dq";
    _mm512_movepi64_mask, __m512i, i64, 8, __mmask8, "avx512dq";
    _mm512_movepi8_mask, __m512i, i8, 64, __mmask64, "avx512bw";
    _mm_movemask_pd, __m128d, i64, 2, i32, "sse2";
    _mm_movemask_ps, __m128, i32, 4, i32, "sse";
    _mm_movepi16_mask, __m128i, i16, 8, __mmask8, "avx512bw,avx512vl";
    _mm_movepi32_mask, __m128i, i32, 4, __mmask8, "avx512dq,avx512vl";
    _mm_movepi64_mask, __m128i, i64, 2, __mmask8, "avx512dq,avx512vl";
    _mm_movepi8_mask, __m128i, i8, 16, __mmask16, "avx512bw,avx512vl";
}

expanded_masks! {
    _mm256_movm_epi16, __m256i, i16, 16, __mmask16, "avx512bw,avx512vl";
    _mm256_movm_epi32, __m256i, i32, 8, __mmask8, "avx512dq,avx512vl";
    _mm256_movm_epi64, __m256i, i64, 4, __mmask8, "avx512dq,avx512vl";
    _mm256_movm_epi8, __m256i, i8, 32, __mmask32, "avx512bw,avx512vl";
    _mm512_movm_epi16, __m512i, i16, 32, __mmask32, "avx512bw";
    _mm512_movm_epi32, __m512i, i32, 16, __mmask16, "avx512dq";
    _mm512_movm_epi64, __m512i, i64, 8, __mmask8, "avx512dq";
    _mm512_movm_epi8, __m512i, i8, 64, __mmask64, "avx512bw";
    _mm_movm_epi16, __m128i, i16, 8, __mmask8, "avx512bw,avx512vl";
    _mm_movm_epi32, __m128i, i32, 4, __mmask8, "avx512dq,avx512vl";
    _mm_movm_epi64, __m128i, i64, 2, __mmask8, "avx512dq,avx512vl";
    _mm_movm_epi8, __m128i, i8, 16, __mmask16, "avx512bw,avx512vl";
}

vector_tests! {
    _mm256_testc_pd, __m256d, 4, 0x8000_0000_0000_0000, contained, "avx";
    _mm256_testc_ps, __m256, 4, 0x8000_0000_8000_0000, contained, "avx";
    _mm256_testc_si256, __m256i, 4, u64::MAX, contained, "avx";
    _mm256_testnzc_pd, __m256d, 4, 0x8000_0000_0000_0000, mixed, "avx";
    _mm256_testnzc_ps, __m256, 4, 0x8000_0000_8000_0000, mixed, "avx";
    _mm256_testnzc_si256, __m256i, 4, u64::MAX, mixed, "avx";
    _mm256_testz_pd, __m256d, 4, 0x8000_0000_0000_0000, zero, "avx";
    _mm256_testz_ps, __m256, 4, 0x8000_0000_8000_0000, zero, "avx";
    _mm256_testz_si256, __m256i, 4, u64::MAX, zero, "avx";
    _mm_test_all_zeros, __m128i, 2, u64::MAX, zero, "sse4.1";
    _mm_test_mix_ones_zeros, __m128i, 2, u64::MAX, mixed, "sse4.1";
    _mm_testc_pd, __m128d, 2, 0x8000_0000_0000_0000, contained, "avx";
    _mm_testc_ps, __m128, 2, 0x8000_0000_8000_0000, contained, "avx";
    _mm_testc_si128, __m128i, 2, u64::MAX, contained, "sse4.1";
    _mm_testnzc_pd, __m128d, 2, 0x8000_0000_0000_0000, mixed, "avx";
    _mm_testnzc_ps, __m128, 2, 0x8000_0000_8000_0000, mixed, "avx";
    _mm_testnzc_si128, __m128i, 2, u64::MAX, mixed, "sse4.1";
    _mm_testz_pd, __m128d, 2, 0x8000_0000_0000_0000, zero, "avx";
    _mm_testz_ps, __m128, 2, 0x8000_0000_8000_0000, zero, "avx";
    _mm_testz_si128, __m128i, 2, u64::MAX, zero, "sse4.1";
}
