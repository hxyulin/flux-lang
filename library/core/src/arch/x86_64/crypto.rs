//! Native AES, SHA and SM instructions.
use super::{__m128i, __m256i, __m512i};
use crate::arch::asm;

macro_rules! legacy_crypto {
    ($($name:ident, $feature:literal, $instruction:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(mut a: __m128i, b: __m128i) -> __m128i {
            // SAFETY: the instruction reads XMM2 and updates the declared XMM0 operand.
            unsafe {
                asm!($instruction, inout("xmm0") a, in("xmm2") b,
                    options(nomem, nostack, preserves_flags));
            }
            a
        }
    )+};
}

legacy_crypto! {
    _mm_aesenc_si128, "aes", ".byte 0x66, 0x0f, 0x38, 0xdc, 0xc2";
    _mm_aesenclast_si128, "aes", ".byte 0x66, 0x0f, 0x38, 0xdd, 0xc2";
    _mm_aesdec_si128, "aes", ".byte 0x66, 0x0f, 0x38, 0xde, 0xc2";
    _mm_aesdeclast_si128, "aes", ".byte 0x66, 0x0f, 0x38, 0xdf, 0xc2";
    _mm_sha1msg1_epu32, "sha", ".byte 0x0f, 0x38, 0xc9, 0xc2";
    _mm_sha1msg2_epu32, "sha", ".byte 0x0f, 0x38, 0xca, 0xc2";
    _mm_sha1nexte_epu32, "sha", ".byte 0x0f, 0x38, 0xc8, 0xc2";
    _mm_sm4key4_epi32, "sm4,avx", ".byte 0xc4, 0xe2, 0x7a, 0xda, 0xc2";
    _mm_sm4rnds4_epi32, "sm4,avx", ".byte 0xc4, 0xe2, 0x7b, 0xda, 0xc2";
}

#[target_feature(enable = "aes")]
pub fn _mm_aesimc_si128(mut a: __m128i) -> __m128i {
    // SAFETY: AESIMC reads and updates the declared XMM0 operand.
    unsafe {
        asm!(".byte 0x66, 0x0f, 0x38, 0xdb, 0xc0", inout("xmm0") a,
            options(nomem, nostack, preserves_flags));
    }
    a
}

#[target_feature(enable = "aes")]
#[rustc_legacy_const_generics(1)]
pub fn _mm_aeskeygenassist_si128<const IMM8: i32>(mut a: __m128i) -> __m128i {
    const { assert!(IMM8 >= 0 && IMM8 < 256); }
    // SAFETY: AESKEYGENASSIST reads and updates XMM0 with the given round constant.
    unsafe {
        asm!(".byte 0x66, 0x0f, 0x3a, 0xdf, 0xc0, {imm}", imm = const IMM8, inout("xmm0") a,
            options(nomem, nostack, preserves_flags));
    }
    a
}

#[target_feature(enable = "sha")]
#[rustc_legacy_const_generics(2)]
pub fn _mm_sha1rnds4_epu32<const FUNC: i32>(mut a: __m128i, b: __m128i) -> __m128i {
    const { assert!(FUNC >= 0 && FUNC < 4); }
    // SAFETY: SHA1RNDS4 reads XMM2 and updates XMM0 with the given round function.
    unsafe {
        asm!(".byte 0x0f, 0x3a, 0xcc, 0xc2, {func}", func = const FUNC,
            inout("xmm0") a, in("xmm2") b, options(nomem, nostack, preserves_flags));
    }
    a
}

macro_rules! wide_crypto {
    ($($name:ident, $feature:literal, $left:ty, $right:ty, $width:tt, $rhs_width:tt, $instruction:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(mut a: $left, b: $right) -> $left {
            // SAFETY: the instruction reads vector registers 0 and 2 and updates register 0.
            // The load and store widths match their respective local objects.
            unsafe {
                asm!(load_v0_from_rdi!($width), load_v2_from_rsi!($rhs_width), $instruction,
                    store_v0_to_rdi!($width), in("rdi") &raw mut a, in("rsi") &raw const b,
                    out("xmm0") _, out("xmm2") _, options(nostack, preserves_flags));
            }
            a
        }
    )+};
}

wide_crypto! {
    _mm256_aesenc_epi128, "vaes", __m256i, __m256i, 256, 256, ".byte 0xc4, 0xe2, 0x7d, 0xdc, 0xc2";
    _mm256_aesenclast_epi128, "vaes", __m256i, __m256i, 256, 256, ".byte 0xc4, 0xe2, 0x7d, 0xdd, 0xc2";
    _mm256_aesdec_epi128, "vaes", __m256i, __m256i, 256, 256, ".byte 0xc4, 0xe2, 0x7d, 0xde, 0xc2";
    _mm256_aesdeclast_epi128, "vaes", __m256i, __m256i, 256, 256, ".byte 0xc4, 0xe2, 0x7d, 0xdf, 0xc2";
    _mm512_aesenc_epi128, "vaes,avx512f", __m512i, __m512i, 512, 512, ".byte 0x62, 0xf2, 0x7d, 0x48, 0xdc, 0xc2";
    _mm512_aesenclast_epi128, "vaes,avx512f", __m512i, __m512i, 512, 512, ".byte 0x62, 0xf2, 0x7d, 0x48, 0xdd, 0xc2";
    _mm512_aesdec_epi128, "vaes,avx512f", __m512i, __m512i, 512, 512, ".byte 0x62, 0xf2, 0x7d, 0x48, 0xde, 0xc2";
    _mm512_aesdeclast_epi128, "vaes,avx512f", __m512i, __m512i, 512, 512, ".byte 0x62, 0xf2, 0x7d, 0x48, 0xdf, 0xc2";
    _mm256_sha512msg1_epi64, "sha512,avx", __m256i, __m128i, 256, 128, ".byte 0xc4, 0xe2, 0x7f, 0xcc, 0xc2";
    _mm256_sha512msg2_epi64, "sha512,avx", __m256i, __m256i, 256, 256, ".byte 0xc4, 0xe2, 0x7f, 0xcd, 0xc2";
    _mm256_sm4key4_epi32, "sm4,avx", __m256i, __m256i, 256, 256, ".byte 0xc4, 0xe2, 0x7e, 0xda, 0xc2";
    _mm256_sm4rnds4_epi32, "sm4,avx", __m256i, __m256i, 256, 256, ".byte 0xc4, 0xe2, 0x7f, 0xda, 0xc2";
}

#[target_feature(enable = "sha512,avx")]
pub fn _mm256_sha512rnds2_epi64(mut a: __m256i, b: __m256i, k: __m128i) -> __m256i {
    // SAFETY: VSHA512RNDS2 reads the state in YMM0 and YMM2 and the constants in XMM1.
    // The assembly reads only the three live objects and updates the first one.
    unsafe {
        asm!(load_v0_from_rdi!(256), load_v2_from_rsi!(256),
            ".byte 0x0f, 0x10, 0x0a", // movups xmm1, [rdx]
            ".byte 0xc4, 0xe2, 0x6f, 0xcb, 0xc1", store_v0_to_rdi!(256),
            in("rdi") &raw mut a, in("rsi") &raw const b, in("rdx") &raw const k,
            out("xmm0") _, out("xmm1") _, out("xmm2") _, options(nostack, preserves_flags));
    }
    a
}

macro_rules! sm3_messages {
    ($($name:ident, $instruction:literal;)+) => {$(
        #[target_feature(enable = "sm3,avx")]
        pub fn $name(mut a: __m128i, b: __m128i, c: __m128i) -> __m128i {
            // SAFETY: the SM3 operation reads XMM0 through XMM2 and updates XMM0.
            unsafe {
                asm!($instruction, inout("xmm0") a, in("xmm1") b, in("xmm2") c,
                    options(nomem, nostack, preserves_flags));
            }
            a
        }
    )+};
}

sm3_messages! {
    _mm_sm3msg1_epi32, ".byte 0xc4, 0xe2, 0x70, 0xda, 0xc2";
    _mm_sm3msg2_epi32, ".byte 0xc4, 0xe2, 0x71, 0xda, 0xc2";
}

#[target_feature(enable = "sm3,avx")]
#[rustc_legacy_const_generics(3)]
pub fn _mm_sm3rnds2_epi32<const IMM8: i32>(mut a: __m128i, b: __m128i, c: __m128i) -> __m128i {
    const { assert!(IMM8 == IMM8 & 0x3e, "IMM8 must be an even number in the range 0..=62"); }
    // SAFETY: VSM3RNDS2 updates XMM0 and reads the two other declared inputs.
    unsafe {
        asm!(".byte 0xc4, 0xe3, 0x71, 0xde, 0xc2, {imm}", imm = const IMM8,
            inout("xmm0") a, in("xmm1") b, in("xmm2") c,
            options(nomem, nostack, preserves_flags));
    }
    a
}
