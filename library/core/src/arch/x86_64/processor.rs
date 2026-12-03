//! x86-64 instructions for processor state, clocks, and memory ordering.
use super::{_MM_EXCEPT_MASK, _MM_FLUSH_ZERO_MASK, _MM_MASK_MASK, _MM_ROUND_MASK};
use crate::arch::asm;
use crate::sync::atomic::Ordering;

/// Reads the flags register.
///
/// # Safety
/// Observe arithmetic flags in the same assembly block as their producer.
#[inline(always)]
#[deprecated(since = "1.29.0", note = "use inline assembly instead")]
pub unsafe fn __readeflags() -> u64 {
    let flags: u64;
    // SAFETY: PUSHFQ and POP use and restore the stack within this block.
    unsafe { asm!("pushfq", "pop {flags}", flags = out(reg) flags, options(nomem, preserves_flags)); }
    flags
}

/// Writes the flags register.
///
/// # Safety
/// The flags must be compatible with normal execution, including a clear direction flag.
#[inline(always)]
#[deprecated(since = "1.29.0", note = "use inline assembly instead")]
pub unsafe fn __writeeflags(flags: u64) {
    // SAFETY: the caller supplies a valid flag word and the stack is balanced.
    unsafe { asm!("push {flags}", "popfq", flags = in(reg) flags, options(nomem)); }
}

macro_rules! xmm_clobbers {
    ($($template:expr),+; $($inputs:tt)*) => {
        asm!($($template),+, $($inputs)*
            out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _,
            out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _,
            out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _,
            out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _,
            options(nostack, preserves_flags));
    };
}

#[target_feature(enable = "avx")]
pub fn _mm256_zeroall() {
    // SAFETY: VZEROALL updates the sixteen declared vector registers.
    unsafe { xmm_clobbers!(".byte 0xc5, 0xfc, 0x77";); }
}

#[target_feature(enable = "avx")]
pub fn _mm256_zeroupper() {
    // SAFETY: VZEROUPPER updates the upper bits of the declared vector registers.
    unsafe { xmm_clobbers!(".byte 0xc5, 0xf8, 0x77";); }
}

macro_rules! fx_state {
    ($($save:ident, $restore:ident, $save_inst:literal, $restore_inst:literal;)+) => {$(
        /// Saves the x87, MMX, XMM and MXCSR state into a 512-byte image.
        ///
        /// # Safety
        /// FXSR must be available and the image must be writable and 16-byte aligned.
        #[target_feature(enable = "fxsr")]
        pub unsafe fn $save(address: *mut u8) {
            // SAFETY: the caller supplies the aligned FXSAVE destination.
            unsafe { asm!($save_inst, in("rdi") address, options(nostack, preserves_flags)); }
        }

        /// Restores the x87, MMX, XMM and MXCSR state from an FXSAVE image.
        ///
        /// # Safety
        /// FXSR must be available and the address must hold a valid, aligned FXSAVE image.
        #[target_feature(enable = "fxsr")]
        pub unsafe fn $restore(address: *const u8) {
            // SAFETY: the caller supplies a valid image and the XMM clobbers are declared.
            unsafe { xmm_clobbers!($restore_inst; in("rdi") address,); }
        }
    )+};
}

fx_state! {
    _fxsave, _fxrstor, ".byte 0x0f, 0xae, 0x07", ".byte 0x0f, 0xae, 0x0f";
    _fxsave64, _fxrstor64, ".byte 0x48, 0x0f, 0xae, 0x07", ".byte 0x48, 0x0f, 0xae, 0x0f";
}

macro_rules! extended_save {
    ($($name:ident, $feature:literal, $instruction:literal;)+) => {$(
        /// Saves the selected extended processor state components.
        ///
        /// # Safety
        /// The instruction must be enabled at the current privilege level and the address
        /// must refer to an appropriately sized, writable and 64-byte-aligned state area.
        #[target_feature(enable = $feature)]
        pub unsafe fn $name(address: *mut u8, mask: u64) {
            // SAFETY: the caller satisfies the processor and memory requirements.
            unsafe {
                asm!($instruction, in("rdi") address,
                    in("eax") mask as u32, in("edx") (mask >> 32) as u32,
                    options(nostack, preserves_flags));
            }
        }
    )+};
}

extended_save! {
    _xsave, "xsave", ".byte 0x0f, 0xae, 0x27";
    _xsave64, "xsave", ".byte 0x48, 0x0f, 0xae, 0x27";
    _xsaveopt, "xsave,xsaveopt", ".byte 0x0f, 0xae, 0x37";
    _xsaveopt64, "xsave,xsaveopt", ".byte 0x48, 0x0f, 0xae, 0x37";
    _xsavec, "xsave,xsavec", ".byte 0x0f, 0xc7, 0x27";
    _xsavec64, "xsave,xsavec", ".byte 0x48, 0x0f, 0xc7, 0x27";
    _xsaves, "xsave,xsaves", ".byte 0x0f, 0xc7, 0x2f";
    _xsaves64, "xsave,xsaves", ".byte 0x48, 0x0f, 0xc7, 0x2f";
}

macro_rules! extended_restore {
    ($($name:ident, $feature:literal, $instruction:literal;)+) => {$(
        /// Restores the selected extended processor state components.
        ///
        /// # Safety
        /// The instruction must be enabled at the current privilege level and the address
        /// must refer to a valid, 64-byte-aligned state image compatible with the mask.
        #[target_feature(enable = $feature)]
        pub unsafe fn $name(address: *const u8, mask: u64) {
            // SAFETY: the caller supplies a valid image and the vector clobbers are declared.
            unsafe {
                xmm_clobbers!($instruction; in("rdi") address,
                    in("eax") mask as u32, in("edx") (mask >> 32) as u32,);
            }
        }
    )+};
}

extended_restore! {
    _xrstor, "xsave", ".byte 0x0f, 0xae, 0x2f";
    _xrstor64, "xsave", ".byte 0x48, 0x0f, 0xae, 0x2f";
    _xrstors, "xsave,xsaves", ".byte 0x0f, 0xc7, 0x1f";
    _xrstors64, "xsave,xsaves", ".byte 0x48, 0x0f, 0xc7, 0x1f";
}

/// Writes an extended control register.
///
/// # Safety
/// XSETBV must be enabled at the current privilege level and the index and value must be valid.
#[target_feature(enable = "xsave")]
pub unsafe fn _xsetbv(index: u32, value: u64) {
    // SAFETY: the caller supplies the privilege, index and contents.
    unsafe {
        asm!(".byte 0x0f, 0x01, 0xd1", in("ecx") index, in("eax") value as u32,
            in("edx") (value >> 32) as u32, options(nostack, preserves_flags));
    }
}

/// Atomically replaces a 128-bit value if it matches `old`, returning the value read.
///
/// # Safety
/// CMPXCHG16B must be available, and `address` must satisfy the alignment and access
/// requirements of an atomic 128-bit compare-and-exchange.
#[target_feature(enable = "cmpxchg16b")]
pub unsafe fn cmpxchg16b(address: *mut u128, old: u128, new: u128, _success: Ordering, failure: Ordering) -> u128 {
    crate::debug_assert!(address.addr() % 16 == 0);
    match failure {
        Ordering::Release => crate::panic!("there is no such thing as a release failure ordering"),
        Ordering::AcqRel => crate::panic!("there is no such thing as an acquire-release failure ordering"),
        _ => {}
    }
    let mut lo = old as u64;
    let mut hi = (old >> 64) as u64;
    // SAFETY: the caller supplies aligned atomic storage. The locked instruction satisfies all
    // accepted orderings, and the exchanges preserve RBX and RSI across the assembly block.
    unsafe {
        asm!(".byte 0x48, 0x87, 0xf3", ".byte 0xf0, 0x48, 0x0f, 0xc7, 0x0f", ".byte 0x48, 0x87, 0xf3",
            in("rdi") address, in("rsi") new as u64, in("rcx") (new >> 64) as u64,
            inout("rax") lo, inout("rdx") hi, options(nostack));
    }
    (hi as u128) << 64 | lo as u128
}

/// Reads the current thread's SIMD control and status register.
///
/// # Safety
/// SSE must be available. Use one assembly block when observing exceptions
/// from a specific floating-point operation.
#[target_feature(enable = "sse")]
#[deprecated(since = "1.75.0", note = "use inline assembly instead")]
pub unsafe fn _mm_getcsr() -> u32 {
    let mut state = 0u32;
    // SAFETY: SSE is available and state is a live 32-bit destination.
    unsafe {
        asm!("stmxcsr dword ptr [{0}]", in(reg) &raw mut state, options(nostack, preserves_flags));
    }
    state
}

/// Writes the current thread's SIMD control and status register.
///
/// # Safety
/// SSE must be available. The value must leave all reserved bits clear,
/// and surrounding floating-point code must retain its expected environment.
#[target_feature(enable = "sse")]
#[deprecated(since = "1.75.0", note = "use inline assembly instead")]
pub unsafe fn _mm_setcsr(state: u32) {
    // SAFETY: state is a live 32-bit input with the required register bits.
    unsafe {
        asm!("ldmxcsr dword ptr [{0}]", in(reg) &raw const state, options(nostack));
    }
}

macro_rules! csr_fields {
    ($($get:ident, $set:ident, $mask:ident;)+) => {$(
        /// Reads this field of the thread's SIMD control and status register.
        ///
        /// # Safety
        /// SSE must be available. See [`_mm_getcsr`].
        #[allow(non_snake_case, deprecated)]
        #[target_feature(enable = "sse")]
        #[deprecated(since = "1.75.0", note = "use inline assembly instead")]
        pub unsafe fn $get() -> u32 {
            // SAFETY: the caller establishes the register access requirements.
            (unsafe { _mm_getcsr() }) & $mask
        }

        /// Updates this field of the thread's SIMD control and status register.
        ///
        /// # Safety
        /// SSE must be available. See [`_mm_setcsr`].
        #[allow(non_snake_case, deprecated)]
        #[target_feature(enable = "sse")]
        #[deprecated(since = "1.75.0", note = "use inline assembly instead")]
        pub unsafe fn $set(value: u32) {
            // SAFETY: the caller allows this register change, and other bits are preserved.
            unsafe { _mm_setcsr((_mm_getcsr() & !$mask) | (value & $mask)) };
        }
    )+};
}

csr_fields! {
    _MM_GET_EXCEPTION_MASK, _MM_SET_EXCEPTION_MASK, _MM_MASK_MASK;
    _MM_GET_EXCEPTION_STATE, _MM_SET_EXCEPTION_STATE, _MM_EXCEPT_MASK;
    _MM_GET_FLUSH_ZERO_MODE, _MM_SET_FLUSH_ZERO_MODE, _MM_FLUSH_ZERO_MASK;
    _MM_GET_ROUNDING_MODE, _MM_SET_ROUNDING_MODE, _MM_ROUND_MASK;
}

macro_rules! fences {
    ($($name:ident, $feature:literal, $instruction:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name() {
            // SAFETY: the target feature enables the fence instruction.
            unsafe { asm!($instruction, options(nostack, preserves_flags)) };
        }
    )+};
}

fences! {
    _mm_lfence, "sse2", "lfence";
    _mm_mfence, "sse2", "mfence";
    _mm_sfence, "sse", "sfence";
}

/// Flushes the cache line containing `address`.
///
/// # Safety
/// The caller must supply a readable address on a CPU supporting CLFLUSH.
#[target_feature(enable = "sse2")]
pub unsafe fn _mm_clflush(address: *const u8) {
    // SAFETY: the address and processor meet the instruction requirements.
    unsafe { asm!("clflush byte ptr [{0}]", in(reg) address, options(nostack, preserves_flags)) };
}

/// Reads the processor's time-stamp counter.
///
/// # Safety
/// The environment must permit executing RDTSC.
pub unsafe fn _rdtsc() -> u64 {
    let low: u32;
    let high: u32;
    // SAFETY: the caller permits the instruction and both result registers are declared.
    unsafe { asm!("rdtsc", lateout("eax") low, lateout("edx") high, options(nomem, nostack, preserves_flags)) };
    (u64::from(high) << 32) | u64::from(low)
}

/// Reads the time-stamp counter and writes the processor identifier to `aux`.
///
/// # Safety
/// RDTSCP must be available and `aux` must be valid for one aligned `u32` write.
pub unsafe fn __rdtscp(aux: *mut u32) -> u64 {
    let low: u32;
    let high: u32;
    let id: u32;
    // SAFETY: the caller supports RDTSCP and provides valid storage for id.
    unsafe {
        asm!("rdtscp", lateout("eax") low, lateout("edx") high, lateout("ecx") id, options(nostack, preserves_flags));
        aux.write(id);
    }
    (u64::from(high) << 32) | u64::from(low)
}
