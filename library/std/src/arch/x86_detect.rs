//! Runtime CPUID queries for the stable x86 feature detection macro.
use core::arch::x86_64::{__cpuid_count, _xgetbv, CpuidResult};

struct Features {
    basic: CpuidResult,
    standard: CpuidResult,
    extended: CpuidResult,
    extended_subleaf: CpuidResult,
    amd: CpuidResult,
    xsave: CpuidResult,
    key_locker: CpuidResult,
    xcr0: u64,
}

const EMPTY: CpuidResult = CpuidResult { eax: 0, ebx: 0, ecx: 0, edx: 0 };

fn bit(value: u32, index: u32) -> bool {
    value & (1 << index) != 0
}

impl Features {
    fn read() -> Self {
        let basic = __cpuid_count(0, 0);
        let standard = if basic.eax >= 1 { __cpuid_count(1, 0) } else { EMPTY };
        let extended = if basic.eax >= 7 { __cpuid_count(7, 0) } else { EMPTY };
        let extended_subleaf = if extended.eax >= 1 { __cpuid_count(7, 1) } else { EMPTY };
        let amd = if __cpuid_count(0x8000_0000, 0).eax >= 0x8000_0001 {
            __cpuid_count(0x8000_0001, 0)
        } else {
            EMPTY
        };
        let xcr0 = if standard.ecx & (3 << 26) == 3 << 26 {
            // SAFETY: CPUID reports both XSAVE and OSXSAVE. Read XCR0 only.
            unsafe { _xgetbv(0) }
        } else {
            0
        };
        let xsave = if basic.eax >= 0xd && xcr0 & 6 == 6 {
            __cpuid_count(0xd, 1)
        } else {
            EMPTY
        };
        let key_locker = if basic.eax >= 0x19 && bit(extended.ecx, 23) {
            __cpuid_count(0x19, 0)
        } else {
            EMPTY
        };
        Self { basic, standard, extended, extended_subleaf, amd, xsave, key_locker, xcr0 }
    }

    fn has(&self, feature: &str) -> bool {
        let vendor = [
            self.basic.ebx.to_le_bytes(),
            self.basic.edx.to_le_bytes(),
            self.basic.ecx.to_le_bytes(),
        ];
        let intel = vendor == [*b"Genu", *b"ineI", *b"ntel"];
        let amd = vendor == [*b"Auth", *b"enti", *b"cAMD"]
            || vendor == [*b"Hygo", *b"nGen", *b"uine"];
        let cx = self.standard.ecx;
        let dx = self.standard.edx;
        let ebx = self.extended.ebx;
        let ecx = self.extended.ecx;
        let edx = self.extended.edx;
        let eax1 = self.extended_subleaf.eax;
        let edx1 = self.extended_subleaf.edx;
        let ymm = self.xcr0 & 6 == 6;
        let avx = ymm && bit(cx, 28);
        // Rust's AVX-512F target feature implies FMA and F16C as well
        // as AVX. The OS must manage opmask registers and upper ZMM state.
        let zmm = ymm && self.xcr0 & 0xe0 == 0xe0 && bit(cx, 12) && bit(cx, 29);
        match feature {
            "tsc" => bit(dx, 4),
            "mmx" => bit(dx, 23),
            "fxsr" => bit(dx, 24),
            "sse" => bit(dx, 25),
            "sse2" => bit(dx, 26),
            "sse3" => bit(cx, 0),
            "pclmulqdq" => bit(cx, 1),
            "ssse3" => bit(cx, 9),
            "fma" => ymm && bit(cx, 12),
            "cmpxchg16b" => bit(cx, 13),
            "sse4.1" => bit(cx, 19),
            "sse4.2" => bit(cx, 20),
            "movbe" => bit(cx, 22),
            "popcnt" => bit(cx, 23),
            "aes" => bit(cx, 25),
            "xsave" => ymm,
            "avx" => avx,
            "f16c" => bit(cx, 29),
            "rdrand" => bit(cx, 30),
            "lzcnt" => bit(self.amd.ecx, 5),
            "sse4a" => amd && bit(self.amd.ecx, 6),
            "tbm" => amd && bit(self.amd.ecx, 21),
            // Some Intel processors incorrectly advertise BMI without AVX.
            "bmi1" => (!intel || avx) && bit(ebx, 3),
            "avx2" => ymm && bit(ebx, 5),
            "bmi2" => (!intel || avx) && bit(ebx, 8),
            "ermsb" => bit(ebx, 9),
            "rtm" => bit(ebx, 11),
            "avx512f" => zmm && bit(ebx, 16),
            "avx512dq" => zmm && bit(ebx, 17),
            "rdseed" => bit(ebx, 18),
            "adx" => bit(ebx, 19),
            "avx512ifma" => zmm && bit(ebx, 21),
            "avx512pf" => zmm && bit(ebx, 26),
            "avx512er" => zmm && bit(ebx, 27),
            "avx512cd" => zmm && bit(ebx, 28),
            "sha" => bit(ebx, 29),
            "avx512bw" => zmm && bit(ebx, 30),
            "avx512vl" => zmm && bit(ebx, 31),
            "avx512vbmi" => zmm && bit(ecx, 1),
            "avx512vbmi2" => zmm && bit(ecx, 6),
            "gfni" => bit(ecx, 8),
            "vaes" => bit(ecx, 9),
            "vpclmulqdq" => bit(ecx, 10),
            "avx512vnni" => zmm && bit(ecx, 11),
            "avx512bitalg" => zmm && bit(ecx, 12),
            "avx512vpopcntdq" => zmm && bit(ecx, 14),
            "avx512vp2intersect" => zmm && bit(edx, 8),
            "avx512fp16" => zmm && bit(edx, 23),
            "sha512" => ymm && bit(eax1, 0),
            "sm3" => ymm && bit(eax1, 1),
            "sm4" => ymm && bit(eax1, 2),
            "avxvnni" => ymm && bit(eax1, 4),
            "avx512bf16" => zmm && bit(eax1, 5),
            "avxifma" => ymm && bit(eax1, 23),
            "avxvnniint8" => ymm && bit(edx1, 4),
            "avxneconvert" => ymm && bit(edx1, 5),
            "avxvnniint16" => ymm && bit(edx1, 10),
            "xsaveopt" => bit(self.xsave.eax, 0),
            "xsavec" => bit(self.xsave.eax, 1),
            "xsaves" => bit(self.xsave.eax, 3),
            "kl" => bit(self.key_locker.ebx, 0),
            "widekl" => bit(self.key_locker.ebx, 2),
            _ => false,
        }
    }
}

/// Runtime support for a feature accepted by the x86 detection macro.
pub fn __x86_detected(feature: &str) -> bool {
    static FEATURES: crate::sync::OnceLock<Features> = crate::sync::OnceLock::new();
    FEATURES.get_or_init(Features::read).has(feature)
}
