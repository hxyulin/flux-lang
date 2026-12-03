//! Explicit- and implicit-length SSE4.2 string comparisons.
use super::__m128i;
use crate::arch::asm;

macro_rules! string_mask {
    ($($name:ident, $position:literal, $opcode:literal $([$len_a:ident, $len_b:ident])?;)+) => {$(
        #[target_feature(enable = "sse4.2")]
        #[rustc_legacy_const_generics($position)]
        pub fn $name<const CONTROL: i32>(a: __m128i $(, $len_a: i32)?, b: __m128i $(, $len_b: i32)?) -> __m128i {
            const { assert!(CONTROL >= 0 && CONTROL < 256); }
            let result: __m128i;
            // SAFETY: the comparison reads the declared inputs and writes its mask to XMM0.
            unsafe {
                asm!(".byte 0x66, 0x0f, 0x3a, {opcode}, 0xca, {imm}",
                    opcode = const $opcode, imm = const CONTROL,
                    in("xmm1") a, in("xmm2") b, lateout("xmm0") result,
                    $(in("eax") $len_a, in("edx") $len_b,)?
                    options(nomem, nostack));
            }
            result
        }
    )+};
}

string_mask! {
    _mm_cmpestrm, 4, 0x60 [len_a, len_b];
    _mm_cmpistrm, 2, 0x62;
}

macro_rules! string_index {
    ($($name:ident, $position:literal, $opcode:literal $([$len_a:ident, $len_b:ident])?;)+) => {$(
        #[target_feature(enable = "sse4.2")]
        #[rustc_legacy_const_generics($position)]
        pub fn $name<const CONTROL: i32>(a: __m128i $(, $len_a: i32)?, b: __m128i $(, $len_b: i32)?) -> i32 {
            const { assert!(CONTROL >= 0 && CONTROL < 256); }
            let result: i32;
            // SAFETY: the comparison reads the declared inputs and writes its index to ECX.
            unsafe {
                asm!(".byte 0x66, 0x0f, 0x3a, {opcode}, 0xca, {imm}",
                    opcode = const $opcode, imm = const CONTROL,
                    in("xmm1") a, in("xmm2") b, lateout("ecx") result,
                    $(in("eax") $len_a, in("edx") $len_b,)?
                    options(nomem, nostack));
            }
            result
        }
    )+};
}

string_index! {
    _mm_cmpestri, 4, 0x61 [len_a, len_b];
    _mm_cmpistri, 2, 0x63;
}

macro_rules! string_flag {
    ($($name:ident, $position:literal, $opcode:literal, $flag:literal $([$len_a:ident, $len_b:ident])?;)+) => {$(
        #[target_feature(enable = "sse4.2")]
        #[rustc_legacy_const_generics($position)]
        pub fn $name<const CONTROL: i32>(a: __m128i $(, $len_a: i32)?, b: __m128i $(, $len_b: i32)?) -> i32 {
            const { assert!(CONTROL >= 0 && CONTROL < 256); }
            let result: u8;
            // SAFETY: the index in ECX is discarded and SETcc reads the requested flags.
            unsafe {
                asm!(".byte 0x66, 0x0f, 0x3a, {opcode}, 0xca, {imm}", $flag,
                    opcode = const $opcode, imm = const CONTROL, flag = lateout(reg_byte) result,
                    in("xmm1") a, in("xmm2") b, out("ecx") _,
                    $(in("eax") $len_a, in("edx") $len_b,)?
                    options(nomem, nostack));
            }
            result as i32
        }
    )+};
}

string_flag! {
    _mm_cmpestra, 4, 0x61, "seta {flag}" [len_a, len_b];
    _mm_cmpestrc, 4, 0x61, "setc {flag}" [len_a, len_b];
    _mm_cmpestro, 4, 0x61, "seto {flag}" [len_a, len_b];
    _mm_cmpestrs, 4, 0x61, "sets {flag}" [len_a, len_b];
    _mm_cmpestrz, 4, 0x61, "setz {flag}" [len_a, len_b];
    _mm_cmpistra, 2, 0x63, "seta {flag}";
    _mm_cmpistrc, 2, 0x63, "setc {flag}";
    _mm_cmpistro, 2, 0x63, "seto {flag}";
    _mm_cmpistrs, 2, 0x63, "sets {flag}";
    _mm_cmpistrz, 2, 0x63, "setz {flag}";
}
