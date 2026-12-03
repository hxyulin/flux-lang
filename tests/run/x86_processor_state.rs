#![allow(deprecated)]

// Rustc's unoptimized 128-bit compare-and-exchange can call libatomic on GNU/Linux.
#[cfg(all(target_arch = "x86_64", target_os = "linux", target_env = "gnu"))]
#[link(name = "atomic")]
unsafe extern "C" {}

#[cfg(target_arch = "x86_64")]
fn main() {
    use core::arch::x86_64::*;

    let a = CpuidResult { eax: 1, ebx: 2, ecx: 3, edx: 4 };
    let b = CpuidResult { eax: 1, ebx: 2, ecx: 4, edx: 0 };
    assert!(a < b);
    assert_eq!(Ord::min(a, b), a);
    assert_eq!(__cpuid(0), __cpuid_count(0, 0));

    // SAFETY: preserve the current flags, including the clear direction flag.
    unsafe {
        let flags = __readeflags();
        assert_eq!(flags & 2, 2);
        __writeeflags(flags);
    }

    // SAFETY: SSE2 is available. Only sticky exception flags change, and the
    // original register value is restored before any assertions.
    unsafe {
        let original = _mm_getcsr();
        let modified = (original ^ _MM_EXCEPT_INEXACT) & _MM_EXCEPT_MASK;
        _MM_SET_EXCEPTION_STATE(modified | !_MM_EXCEPT_MASK);
        let exception_state = _MM_GET_EXCEPTION_STATE();
        let exception_mask = _MM_GET_EXCEPTION_MASK();
        let flush_mode = _MM_GET_FLUSH_ZERO_MODE();
        let rounding = _MM_GET_ROUNDING_MODE();
        let updated = _mm_getcsr();
        _mm_setcsr(original);
        assert_eq!(exception_state, modified);
        assert_eq!(exception_mask, original & _MM_MASK_MASK);
        assert_eq!(flush_mode, original & _MM_FLUSH_ZERO_MASK);
        assert_eq!(rounding, original & _MM_ROUND_MASK);
        assert_eq!(updated & !_MM_EXCEPT_MASK, original & !_MM_EXCEPT_MASK);
    }

    let input = 23u8;
    if __cpuid(1).edx & (1 << 19) != 0 {
        // SAFETY: CLFLUSH is available and input is readable.
        unsafe { _mm_clflush(&input) };
    }
    // SAFETY: SSE2 guarantees the fences and the process permits RDTSC.
    unsafe {
        _mm_sfence();
        _mm_lfence();
        _mm_mfence();
        assert_ne!(_rdtsc(), 0);
    }
    if __cpuid(0x8000_0000).eax >= 0x8000_0001 && __cpuid(0x8000_0001).edx & (1 << 27) != 0 {
        let mut id = 0;
        // SAFETY: RDTSCP is available and id is valid for an aligned u32 write.
        assert_ne!(unsafe { __rdtscp(&raw mut id) }, 0);
    }
    if std::is_x86_feature_detected!("fxsr") {
        // SAFETY: FXSAVE and FXRSTOR are available.
        unsafe { fx_state() };
    }
    if std::is_x86_feature_detected!("xsave") {
        // SAFETY: the CPU and OS permit extended state instructions.
        unsafe { extended_state() };
    }
    if std::is_x86_feature_detected!("cmpxchg16b") {
        // SAFETY: the CPU supports 16-byte compare-and-exchange.
        unsafe { atomic_word() };
    }
    println!("processor controls match");
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "fxsr")]
fn fx_state() {
    use core::arch::x86_64::*;

    #[repr(align(16))]
    struct Image([u8; 512]);
    let mut image = Image([0; 512]);
    // SAFETY: save and immediately restore the current state in an aligned image.
    let csr = unsafe {
        let before = _mm_getcsr();
        _fxsave64(image.0.as_mut_ptr());
        _fxrstor64(image.0.as_ptr());
        before
    };
    assert_eq!(u32::from_le_bytes([image.0[24], image.0[25], image.0[26], image.0[27]]), csr);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "xsave")]
fn extended_state() {
    use core::arch::x86_64::*;

    #[repr(align(64))]
    struct Image([u8; 576]);
    let mut image = Image([0; 576]);
    // SAFETY: the image holds the legacy component area and header. Only x87 and SSE are selected.
    unsafe {
        _xsave64(image.0.as_mut_ptr(), 3);
        _xrstor64(image.0.as_ptr(), 3);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "cmpxchg16b")]
fn atomic_word() {
    use core::{arch::x86_64::cmpxchg16b, sync::atomic::Ordering};

    #[repr(align(16))]
    struct Aligned(u128);
    let before = 0x1020_3040_5060_7080_90a0_b0c0_d0e0_f000;
    let after = 0xfedc_ba98_7654_3210_0123_4567_89ab_cdef;
    let mut word = Aligned(before);
    // SAFETY: word is 16-byte aligned and this thread has exclusive access.
    unsafe {
        assert_eq!(cmpxchg16b(&raw mut word.0, before, after, Ordering::AcqRel, Ordering::Acquire), before);
        assert_eq!(cmpxchg16b(&raw mut word.0, before, 0, Ordering::SeqCst, Ordering::Relaxed), after);
    }
    assert_eq!(word.0, after);
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
