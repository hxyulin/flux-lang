//! Instructions that operate on the processor's Key Locker state and key handles.
use super::__m128i;
use crate::arch::asm;

/// Loads the internal wrapping key.
///
/// # Safety
/// Key Locker must be enabled at the current privilege level. The control bits must be valid
/// and backed by the corresponding CPUID permissions.
#[target_feature(enable = "kl")]
pub unsafe fn _mm_loadiwkey(control: u32, integrity_key: __m128i, key_lo: __m128i, key_hi: __m128i) {
    // SAFETY: LOADIWKEY reads EAX and XMM0 through XMM2, and the caller supplies the valid control.
    unsafe {
        asm!(".byte 0xf3, 0x0f, 0x38, 0xdc, 0xca", in("eax") control,
            in("xmm0") integrity_key, in("xmm1") key_lo, in("xmm2") key_hi, options(nostack));
    }
}

/// Wraps a 128-bit key into a 48-byte handle and returns the wrapping-key control word.
///
/// # Safety
/// Key Locker must be enabled, the key parameters must be valid, and the handle must be writable.
#[target_feature(enable = "kl")]
pub unsafe fn _mm_encodekey128_u32(key_params: u32, key: __m128i, handle: *mut u8) -> u32 {
    let (key0, key1, key2): (__m128i, __m128i, __m128i);
    let control: u32;
    // SAFETY: ENCODEKEY128 reads ECX and XMM0 and writes the declared outputs.
    unsafe {
        asm!(".byte 0xf3, 0x0f, 0x38, 0xfa, 0xc1",
            in("ecx") key_params, lateout("eax") control,
            inlateout("xmm0") key => key0, out("xmm1") key1, out("xmm2") key2,
            out("xmm3") _, out("xmm4") _, out("xmm5") _, options(nostack));
        handle.cast::<[__m128i; 3]>().write_unaligned([key0, key1, key2]);
    }
    control
}

/// Wraps a 256-bit key into a 64-byte handle and returns the wrapping-key control word.
///
/// # Safety
/// Key Locker must be enabled, the key parameters must be valid, and the handle must be writable.
#[target_feature(enable = "kl")]
pub unsafe fn _mm_encodekey256_u32(key_params: u32, key_lo: __m128i, key_hi: __m128i, handle: *mut u8) -> u32 {
    let (key0, key1, key2, key3): (__m128i, __m128i, __m128i, __m128i);
    let control: u32;
    // SAFETY: ENCODEKEY256 reads ECX and XMM0 through XMM1 and writes the declared outputs.
    unsafe {
        asm!(".byte 0xf3, 0x0f, 0x38, 0xfb, 0xc1",
            in("ecx") key_params, lateout("eax") control,
            inlateout("xmm0") key_lo => key0, inlateout("xmm1") key_hi => key1,
            out("xmm2") key2, out("xmm3") key3, out("xmm4") _, out("xmm5") _,
            out("xmm6") _, options(nostack));
        handle.cast::<[__m128i; 4]>().write_unaligned([key0, key1, key2, key3]);
    }
    control
}

macro_rules! key_locker_block {
    ($($name:ident, $opcode:literal;)+) => {$(
        /// Transforms one block using a Key Locker handle and returns the handle-violation status.
        ///
        /// # Safety
        /// Key Locker must be enabled, the handle must be readable, and the output must be writable
        /// and aligned for one vector.
        #[target_feature(enable = "kl")]
        pub unsafe fn $name(output: *mut __m128i, input: __m128i, handle: *const u8) -> u8 {
            let result: __m128i;
            let status: u8;
            // SAFETY: the instruction reads the handle and reports failure in ZF.
            unsafe {
                asm!(".byte 0xf3, 0x0f, 0x38, {opcode}, 0x06", ".byte 0x0f, 0x94, 0xc0",
                    opcode = const $opcode, inlateout("xmm0") input => result,
                    in("rsi") handle, lateout("al") status, options(readonly, nostack));
                output.write(result);
            }
            status
        }
    )+};
}

key_locker_block! {
    _mm_aesenc128kl_u8, 0xdc;
    _mm_aesdec128kl_u8, 0xdd;
    _mm_aesenc256kl_u8, 0xde;
    _mm_aesdec256kl_u8, 0xdf;
}

macro_rules! key_locker_wide {
    ($($name:ident, $modrm:literal;)+) => {$(
        /// Transforms eight blocks using a Key Locker handle and returns the handle-violation status.
        ///
        /// # Safety
        /// Wide Key Locker must be enabled, the handle must be readable, and the input and output
        /// pointers must be aligned and valid for eight readable or writable vectors respectively.
        #[target_feature(enable = "widekl")]
        pub unsafe fn $name(output: *mut __m128i, input: *const __m128i, handle: *const u8) -> u8 {
            let status: u8;
            // SAFETY: the caller supplies all input, output and handle bytes. The eight input vectors
            // are loaded before any output write, and the instruction reports failure in ZF.
            unsafe {
                asm!(
                    // MOVUPS loads from RSI into XMM0 through XMM7.
                    ".byte 0x0f, 0x10, 0x06, 0x0f, 0x10, 0x4e, 0x10",
                    ".byte 0x0f, 0x10, 0x56, 0x20, 0x0f, 0x10, 0x5e, 0x30",
                    ".byte 0x0f, 0x10, 0x66, 0x40, 0x0f, 0x10, 0x6e, 0x50",
                    ".byte 0x0f, 0x10, 0x76, 0x60, 0x0f, 0x10, 0x7e, 0x70",
                    ".byte 0xf3, 0x0f, 0x38, 0xd8, {modrm}, 0x0f, 0x94, 0xc0",
                    // MOVUPS stores from the same registers into RDI.
                    ".byte 0x0f, 0x11, 0x07, 0x0f, 0x11, 0x4f, 0x10",
                    ".byte 0x0f, 0x11, 0x57, 0x20, 0x0f, 0x11, 0x5f, 0x30",
                    ".byte 0x0f, 0x11, 0x67, 0x40, 0x0f, 0x11, 0x6f, 0x50",
                    ".byte 0x0f, 0x11, 0x77, 0x60, 0x0f, 0x11, 0x7f, 0x70",
                    modrm = const $modrm, in("rdi") output, in("rsi") input, in("rdx") handle,
                    out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _,
                    out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _,
                    lateout("al") status, options(nostack));
            }
            status
        }
    )+};
}

key_locker_wide! {
    _mm_aesencwide128kl_u8, 0x02;
    _mm_aesdecwide128kl_u8, 0x0a;
    _mm_aesencwide256kl_u8, 0x12;
    _mm_aesdecwide256kl_u8, 0x1a;
}
