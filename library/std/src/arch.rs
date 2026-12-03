//! Architecture intrinsics and bounded runtime feature detection.

pub use crate::__is_aarch64_feature_detected as is_aarch64_feature_detected;
pub use crate::__is_loongarch_feature_detected as is_loongarch_feature_detected;
pub use crate::__is_riscv_feature_detected as is_riscv_feature_detected;
pub use crate::__is_s390x_feature_detected as is_s390x_feature_detected;
pub use crate::is_x86_feature_detected;
pub use core::arch::*;

/// Runtime support for a feature accepted by the AArch64 detection macro.
#[doc(hidden)]
#[cfg(target_arch = "aarch64")]
pub fn __aarch64_detected(feature: &str) -> bool {
    #[cfg(target_os = "macos")]
    { macos_feature(feature) }
    #[cfg(target_os = "linux")]
    { linux_feature(feature) }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    { false }
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
fn macos_feature(feature: &str) -> bool {
    let neon = || query(b"hw.optional.AdvSIMD\0") || query(b"hw.optional.arm.AdvSIMD\0");
    match feature {
        "aes" | "pmull" => query(b"hw.optional.arm.FEAT_AES\0") && query(b"hw.optional.arm.FEAT_PMULL\0"),
        "bf16" => query(b"hw.optional.arm.FEAT_BF16\0"),
        "bti" => query(b"hw.optional.arm.FEAT_BTI\0"),
        "crc" => query(b"hw.optional.armv8_crc32\0") || query(b"hw.optional.arm.FEAT_CRC32\0"),
        "dit" => query(b"hw.optional.arm.FEAT_DIT\0"),
        "dotprod" => query(b"hw.optional.arm.FEAT_DotProd\0"),
        "dpb" => query(b"hw.optional.arm.FEAT_DPB\0"),
        "dpb2" => query(b"hw.optional.arm.FEAT_DPB2\0"),
        "fcma" => query(b"hw.optional.arm.FEAT_FCMA\0"),
        "fhm" => query(b"hw.optional.arm.FEAT_FHM\0"),
        "flagm" => query(b"hw.optional.arm.FEAT_FlagM\0"),
        "fp" => query(b"hw.optional.floatingpoint\0"),
        "fp16" => query(b"hw.optional.arm.FEAT_FP16\0"),
        "frintts" => query(b"hw.optional.arm.FEAT_FRINTTS\0"),
        "i8mm" => query(b"hw.optional.arm.FEAT_I8MM\0"),
        "jsconv" => query(b"hw.optional.arm.FEAT_JSCVT\0"),
        "lse" => query(b"hw.optional.arm.FEAT_LSE\0"),
        "lse2" => query(b"hw.optional.arm.FEAT_LSE2\0"),
        "mte" => query(b"hw.optional.arm.FEAT_MTE\0") && query(b"hw.optional.arm.FEAT_MTE2\0"),
        "neon" => neon(),
        "paca" | "pacg" => query(b"hw.optional.arm.FEAT_PAuth\0"),
        "rcpc" => query(b"hw.optional.arm.FEAT_LRCPC\0"),
        "rcpc2" => query(b"hw.optional.arm.FEAT_LRCPC2\0"),
        "rdm" => query(b"hw.optional.arm.FEAT_RDM\0"),
        "sb" => query(b"hw.optional.arm.FEAT_SB\0"),
        "sha2" => query(b"hw.optional.arm.FEAT_SHA1\0") && query(b"hw.optional.arm.FEAT_SHA256\0") && neon(),
        "sha3" => query(b"hw.optional.arm.FEAT_SHA512\0") && query(b"hw.optional.arm.FEAT_SHA3\0") && neon(),
        "ssbs" => query(b"hw.optional.arm.FEAT_SSBS\0"),
        _ => false,
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
fn linux_feature(feature: &str) -> bool {
    unsafe extern "C" { fn getauxval(kind: usize) -> usize; }
    // SAFETY: AT_HWCAP and AT_HWCAP2 are scalar queries with no pointer arguments.
    let (hwcap, hwcap2) = unsafe { (getauxval(16), getauxval(26)) };
    let has = |mask| hwcap & mask == mask;
    let has2 = |mask| hwcap2 & mask == mask;
    let fp16 = has(1 << 9);
    let neon = has(3) && (!fp16 || has(1 << 10));
    let sve = neon && has(1 << 22);
    let sve2 = sve && has2(1 << 1);
    let sha2 = (1 << 5) | (1 << 6);
    let sha3 = sha2 | (1 << 17) | (1 << 21);
    let sm4 = (1 << 18) | (1 << 19);
    match feature {
        "aes" => neon && has(1 << 3),
        "bf16" => has2(1 << 14),
        "bti" => has2(1 << 17),
        "crc" => has(1 << 7),
        "dit" => has(1 << 24),
        "dotprod" => has(1 << 20),
        "dpb" => has(1 << 16),
        "dpb2" => has2(1),
        "f32mm" => sve && has2(1 << 10),
        "f64mm" => sve && has2(1 << 11),
        "fcma" => neon && has(1 << 14),
        "fhm" => fp16 && has(1 << 23),
        "flagm" => has(1 << 27),
        "fp" => has(1),
        "fp16" => has(1) && fp16,
        "frintts" => has2(1 << 8),
        "i8mm" => has2(1 << 13),
        "jsconv" => has((1 << 13) | 1),
        "lse" => has(1 << 8),
        "lse2" => has(1 << 25),
        "mte" => has2(1 << 18),
        "neon" => neon,
        "paca" => has(1 << 30),
        "pacg" => has(1 << 31),
        "pmull" => has(1 << 4),
        "rand" => has2(1 << 16),
        "rcpc" => has(1 << 15),
        "rcpc2" => has((1 << 15) | (1 << 26)),
        "rdm" => has(1 << 12),
        "sb" => has(1 << 29),
        "sha2" => neon && has(sha2),
        "sha3" => neon && has(sha3),
        "sm4" => neon && has(sm4),
        "ssbs" => has(1 << 28),
        "sve" => sve,
        "sve2" => sve2,
        "sve2-aes" => sve2 && has(1 << 3) && has2((1 << 2) | (1 << 3)),
        "sve2-bitperm" => has2((1 << 1) | (1 << 4)),
        "sve2-sha3" => sve2 && has(sha3) && has2(1 << 5),
        "sve2-sm4" => sve2 && has(sm4) && has2(1 << 6),
        _ => false,
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "macos"))]
fn query(name: &[u8]) -> bool {
    unsafe extern "C" {
        fn sysctlbyname(
            name: *const u8,
            old: *mut u8,
            old_len: *mut usize,
            new: *mut u8,
            new_len: usize,
        ) -> i32;
    }
    let mut value = 0i32;
    let mut length = core::mem::size_of::<i32>();
    // SAFETY: names are NUL-terminated literals, value has the advertised
    // writable size, and the null new pointer requests a read-only query.
    let result = unsafe {
        sysctlbyname(
            name.as_ptr(),
            &mut value as *mut i32 as *mut u8,
            &mut length,
            core::ptr::null_mut(),
            0,
        )
    };
    result == 0 && length == core::mem::size_of::<i32>() && value != 0
}

#[cfg(target_arch = "x86_64")]
mod x86_detect;

#[cfg(target_arch = "x86_64")]
#[doc(hidden)]
pub use x86_detect::__x86_detected;
