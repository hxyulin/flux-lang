//! Bounded AArch64 NEON and x86 integer SIMD operations and target assembly.

/// Inline target assembly, checked and lowered by the compiler.
#[rustc_builtin_macro]
#[macro_export]
macro_rules! asm {
    ($($t:tt)*) => {};
}
pub use crate::asm;

/// Assembly placed alongside the crate's native definitions.
#[rustc_builtin_macro]
#[macro_export]
macro_rules! global_asm {
    ($($t:tt)*) => {};
}
pub use crate::global_asm;

/// The entire body of a naked function, assembled without a prologue or epilogue.
#[rustc_builtin_macro]
#[macro_export]
macro_rules! naked_asm {
    ($($t:tt)*) => {};
}
pub use crate::naked_asm;

#[cfg(target_arch = "x86_64")]
pub mod x86_64;

#[cfg(target_arch = "aarch64")]
pub mod aarch64 {
    /// A NEON vector with four half-precision lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct float16x4_t(pub(crate) [u16; 4]);

    /// A NEON vector with eight half-precision lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct float16x8_t(pub(crate) [u16; 8]);

    /// A NEON vector with 2 f32 lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct float32x2_t(pub(crate) [f32; 2]);

    /// A NEON vector with 4 f32 lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct float32x4_t(pub(crate) [f32; 4]);

    /// A NEON vector with 1 f64 lane.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct float64x1_t(pub(crate) [f64; 1]);

    /// A NEON vector with 2 f64 lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct float64x2_t(pub(crate) [f64; 2]);

    /// A NEON vector with 4 i16 lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct int16x4_t(pub(crate) [i16; 4]);

    /// A NEON vector with 1 i64 lane.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct int64x1_t(pub(crate) [i64; 1]);

    /// A NEON vector with 2 i64 lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct int64x2_t(pub(crate) [i64; 2]);

    /// A NEON vector with 8 u8 lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct poly8x8_t(pub(crate) [u8; 8]);

    /// A NEON vector with 16 u8 lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct poly8x16_t(pub(crate) [u8; 16]);

    /// A NEON vector with 4 u16 lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct poly16x4_t(pub(crate) [u16; 4]);

    /// A NEON vector with 8 u16 lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct poly16x8_t(pub(crate) [u16; 8]);

    /// A NEON vector with 1 u64 lane.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct poly64x1_t(pub(crate) [u64; 1]);

    /// A NEON vector with 2 u64 lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct poly64x2_t(pub(crate) [u64; 2]);

    macro_rules! neon_tuple {
        ($name:ident, $($vector:ty),+) => {
            /// Consecutive NEON vectors in lane order.
            #[allow(non_camel_case_types)]
            #[repr(C)]
            #[derive(Clone, Copy, Debug)]
            pub struct $name($(pub $vector),+);
        };
    }

    neon_tuple!(float16x4x2_t, float16x4_t, float16x4_t);
    neon_tuple!(float16x4x3_t, float16x4_t, float16x4_t, float16x4_t);
    neon_tuple!(float16x4x4_t, float16x4_t, float16x4_t, float16x4_t, float16x4_t);
    neon_tuple!(float16x8x2_t, float16x8_t, float16x8_t);
    neon_tuple!(float16x8x3_t, float16x8_t, float16x8_t, float16x8_t);
    neon_tuple!(float16x8x4_t, float16x8_t, float16x8_t, float16x8_t, float16x8_t);
    neon_tuple!(float32x2x2_t, float32x2_t, float32x2_t);
    neon_tuple!(float32x2x3_t, float32x2_t, float32x2_t, float32x2_t);
    neon_tuple!(float32x2x4_t, float32x2_t, float32x2_t, float32x2_t, float32x2_t);
    neon_tuple!(float32x4x2_t, float32x4_t, float32x4_t);
    neon_tuple!(float32x4x3_t, float32x4_t, float32x4_t, float32x4_t);
    neon_tuple!(float32x4x4_t, float32x4_t, float32x4_t, float32x4_t, float32x4_t);
    neon_tuple!(float64x1x2_t, float64x1_t, float64x1_t);
    neon_tuple!(float64x1x3_t, float64x1_t, float64x1_t, float64x1_t);
    neon_tuple!(float64x1x4_t, float64x1_t, float64x1_t, float64x1_t, float64x1_t);
    neon_tuple!(float64x2x2_t, float64x2_t, float64x2_t);
    neon_tuple!(float64x2x3_t, float64x2_t, float64x2_t, float64x2_t);
    neon_tuple!(float64x2x4_t, float64x2_t, float64x2_t, float64x2_t, float64x2_t);
    neon_tuple!(int16x4x2_t, int16x4_t, int16x4_t);
    neon_tuple!(int16x4x3_t, int16x4_t, int16x4_t, int16x4_t);
    neon_tuple!(int16x4x4_t, int16x4_t, int16x4_t, int16x4_t, int16x4_t);
    neon_tuple!(int16x8x3_t, int16x8_t, int16x8_t, int16x8_t);
    neon_tuple!(int16x8x4_t, int16x8_t, int16x8_t, int16x8_t, int16x8_t);
    neon_tuple!(int32x2x2_t, int32x2_t, int32x2_t);
    neon_tuple!(int32x2x3_t, int32x2_t, int32x2_t, int32x2_t);
    neon_tuple!(int32x2x4_t, int32x2_t, int32x2_t, int32x2_t, int32x2_t);
    neon_tuple!(int32x4x3_t, int32x4_t, int32x4_t, int32x4_t);
    neon_tuple!(int32x4x4_t, int32x4_t, int32x4_t, int32x4_t, int32x4_t);
    neon_tuple!(int64x1x2_t, int64x1_t, int64x1_t);
    neon_tuple!(int64x1x3_t, int64x1_t, int64x1_t, int64x1_t);
    neon_tuple!(int64x1x4_t, int64x1_t, int64x1_t, int64x1_t, int64x1_t);
    neon_tuple!(int64x2x2_t, int64x2_t, int64x2_t);
    neon_tuple!(int64x2x3_t, int64x2_t, int64x2_t, int64x2_t);
    neon_tuple!(int64x2x4_t, int64x2_t, int64x2_t, int64x2_t, int64x2_t);
    neon_tuple!(poly16x4x2_t, poly16x4_t, poly16x4_t);
    neon_tuple!(poly16x4x3_t, poly16x4_t, poly16x4_t, poly16x4_t);
    neon_tuple!(poly16x4x4_t, poly16x4_t, poly16x4_t, poly16x4_t, poly16x4_t);
    neon_tuple!(poly16x8x2_t, poly16x8_t, poly16x8_t);
    neon_tuple!(poly16x8x3_t, poly16x8_t, poly16x8_t, poly16x8_t);
    neon_tuple!(poly16x8x4_t, poly16x8_t, poly16x8_t, poly16x8_t, poly16x8_t);
    neon_tuple!(poly64x1x2_t, poly64x1_t, poly64x1_t);
    neon_tuple!(poly64x1x3_t, poly64x1_t, poly64x1_t, poly64x1_t);
    neon_tuple!(poly64x1x4_t, poly64x1_t, poly64x1_t, poly64x1_t, poly64x1_t);
    neon_tuple!(poly64x2x2_t, poly64x2_t, poly64x2_t);
    neon_tuple!(poly64x2x3_t, poly64x2_t, poly64x2_t, poly64x2_t);
    neon_tuple!(poly64x2x4_t, poly64x2_t, poly64x2_t, poly64x2_t, poly64x2_t);
    neon_tuple!(uint16x8x3_t, uint16x8_t, uint16x8_t, uint16x8_t);
    neon_tuple!(uint16x8x4_t, uint16x8_t, uint16x8_t, uint16x8_t, uint16x8_t);
    neon_tuple!(uint32x2x2_t, uint32x2_t, uint32x2_t);
    neon_tuple!(uint32x2x3_t, uint32x2_t, uint32x2_t, uint32x2_t);
    neon_tuple!(uint32x2x4_t, uint32x2_t, uint32x2_t, uint32x2_t, uint32x2_t);
    neon_tuple!(uint32x4x3_t, uint32x4_t, uint32x4_t, uint32x4_t);
    neon_tuple!(uint32x4x4_t, uint32x4_t, uint32x4_t, uint32x4_t, uint32x4_t);
    neon_tuple!(uint64x1x2_t, uint64x1_t, uint64x1_t);
    neon_tuple!(uint64x1x3_t, uint64x1_t, uint64x1_t, uint64x1_t);
    neon_tuple!(uint64x1x4_t, uint64x1_t, uint64x1_t, uint64x1_t, uint64x1_t);
    neon_tuple!(uint64x2x2_t, uint64x2_t, uint64x2_t);
    neon_tuple!(uint64x2x3_t, uint64x2_t, uint64x2_t, uint64x2_t);
    neon_tuple!(uint64x2x4_t, uint64x2_t, uint64x2_t, uint64x2_t, uint64x2_t);

    /// 2 NEON int8x8 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct int8x8x2_t(pub int8x8_t, pub int8x8_t);

    /// 3 NEON int8x8 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct int8x8x3_t(pub int8x8_t, pub int8x8_t, pub int8x8_t);

    /// 4 NEON int8x8 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct int8x8x4_t(pub int8x8_t, pub int8x8_t, pub int8x8_t, pub int8x8_t);

    /// 2 NEON int8x16 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct int8x16x2_t(pub int8x16_t, pub int8x16_t);

    /// 3 NEON int8x16 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct int8x16x3_t(pub int8x16_t, pub int8x16_t, pub int8x16_t);

    /// 4 NEON int8x16 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct int8x16x4_t(pub int8x16_t, pub int8x16_t, pub int8x16_t, pub int8x16_t);

    /// 2 NEON uint8x8 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct uint8x8x2_t(pub uint8x8_t, pub uint8x8_t);

    /// 3 NEON uint8x8 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct uint8x8x3_t(pub uint8x8_t, pub uint8x8_t, pub uint8x8_t);

    /// 4 NEON uint8x8 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct uint8x8x4_t(pub uint8x8_t, pub uint8x8_t, pub uint8x8_t, pub uint8x8_t);

    /// 3 NEON uint8x16 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct uint8x16x3_t(pub uint8x16_t, pub uint8x16_t, pub uint8x16_t);

    /// 4 NEON uint8x16 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct uint8x16x4_t(pub uint8x16_t, pub uint8x16_t, pub uint8x16_t, pub uint8x16_t);

    /// 2 NEON poly8x8 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct poly8x8x2_t(pub poly8x8_t, pub poly8x8_t);

    /// 3 NEON poly8x8 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct poly8x8x3_t(pub poly8x8_t, pub poly8x8_t, pub poly8x8_t);

    /// 4 NEON poly8x8 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct poly8x8x4_t(pub poly8x8_t, pub poly8x8_t, pub poly8x8_t, pub poly8x8_t);

    /// 2 NEON poly8x16 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct poly8x16x2_t(pub poly8x16_t, pub poly8x16_t);

    /// 3 NEON poly8x16 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct poly8x16x3_t(pub poly8x16_t, pub poly8x16_t, pub poly8x16_t);

    /// 4 NEON poly8x16 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct poly8x16x4_t(pub poly8x16_t, pub poly8x16_t, pub poly8x16_t, pub poly8x16_t);

    /// 2 NEON uint16x4 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct uint16x4x2_t(pub uint16x4_t, pub uint16x4_t);

    /// 3 NEON uint16x4 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct uint16x4x3_t(pub uint16x4_t, pub uint16x4_t, pub uint16x4_t);

    /// 4 NEON uint16x4 vectors in lane order.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct uint16x4x4_t(pub uint16x4_t, pub uint16x4_t, pub uint16x4_t, pub uint16x4_t);

    /// 16 i8 lanes with the native NEON size and alignment.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct int8x16_t(pub(crate) [i8; 16]);

    /// 8 i16 lanes with the native NEON size and alignment.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct int16x8_t(pub(crate) [i16; 8]);

    /// 2 i32 lanes with the native NEON size and alignment.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct int32x2_t(pub(crate) [i32; 2]);

    /// 4 i32 lanes with the native NEON size and alignment.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct int32x4_t(pub(crate) [i32; 4]);

    /// 4 u16 lanes with the native NEON size and alignment.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct uint16x4_t(pub(crate) [u16; 4]);

    /// 2 u32 lanes with the native NEON size and alignment.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct uint32x2_t(pub(crate) [u32; 2]);

    /// Concatenates the low and high pairs of signed words.
    #[target_feature(enable = "neon")]
    pub fn vcombine_s32(low: int32x2_t, high: int32x2_t) -> int32x4_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("zip1 {0:v}.2d, {1:v}.2d, {2:v}.2d", lateout(vreg) result, in(vreg) low, in(vreg) high,
                             options(nomem, nostack));
        }
        result
    }

    /// Constructs one doubleword lane from its bits.
    #[target_feature(enable = "neon")]
    pub fn vcreate_u64(value: u64) -> uint64x1_t {
        uint64x1_t([value])
    }

    /// Duplicates a signed word into two lanes.
    #[target_feature(enable = "neon")]
    pub fn vdup_n_s32(value: i32) -> int32x2_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("dup {0:v}.2s, {1:w}", lateout(vreg) result, in(reg) value,
                             options(nomem, nostack));
        }
        result
    }

    /// Duplicates a signed byte into sixteen lanes.
    #[target_feature(enable = "neon")]
    pub fn vdupq_n_s8(value: i8) -> int8x16_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("dup {0:v}.16b, {1:w}", lateout(vreg) result, in(reg) value,
                             options(nomem, nostack));
        }
        result
    }

    /// Extracts the lower eight byte lanes.
    #[target_feature(enable = "neon")]
    pub fn vget_low_u8(a: uint8x16_t) -> uint8x8_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("fmov {0:d}, {1:d}", lateout(vreg) result, in(vreg) a,
                             options(nomem, nostack));
        }
        result
    }

    /// Reinterprets lane bits without changing them.
    #[target_feature(enable = "neon")]
    pub fn vreinterpret_s32_u32(a: uint32x2_t) -> int32x2_t {
        // SAFETY: source and destination have equal size and all bit patterns are valid.
        unsafe { crate::mem::transmute(a) }
    }

    /// Reinterprets lane bits without changing them.
    #[target_feature(enable = "neon")]
    pub fn vreinterpret_s32_u64(a: uint64x1_t) -> int32x2_t {
        // SAFETY: source and destination have equal size and all bit patterns are valid.
        unsafe { crate::mem::transmute(a) }
    }

    /// Reinterprets lane bits without changing them.
    #[target_feature(enable = "neon")]
    pub fn vreinterpret_u16_s32(a: int32x2_t) -> uint16x4_t {
        // SAFETY: source and destination have equal size and all bit patterns are valid.
        unsafe { crate::mem::transmute(a) }
    }

    /// Reinterprets lane bits without changing them.
    #[target_feature(enable = "neon")]
    pub fn vreinterpret_u32_s32(a: int32x2_t) -> uint32x2_t {
        // SAFETY: source and destination have equal size and all bit patterns are valid.
        unsafe { crate::mem::transmute(a) }
    }

    /// Reinterprets lane bits without changing them.
    #[target_feature(enable = "neon")]
    pub fn vreinterpretq_s16_s32(a: int32x4_t) -> int16x8_t {
        // SAFETY: source and destination have equal size and all bit patterns are valid.
        unsafe { crate::mem::transmute(a) }
    }

    /// Reinterprets lane bits without changing them.
    #[target_feature(enable = "neon")]
    pub fn vreinterpretq_s32_u32(a: uint32x4_t) -> int32x4_t {
        // SAFETY: source and destination have equal size and all bit patterns are valid.
        unsafe { crate::mem::transmute(a) }
    }

    /// Reinterprets lane bits without changing them.
    #[target_feature(enable = "neon")]
    pub fn vreinterpretq_s8_u8(a: uint8x16_t) -> int8x16_t {
        // SAFETY: source and destination have equal size and all bit patterns are valid.
        unsafe { crate::mem::transmute(a) }
    }

    /// Reinterprets lane bits without changing them.
    #[target_feature(enable = "neon")]
    pub fn vreinterpretq_u16_s8(a: int8x16_t) -> uint16x8_t {
        // SAFETY: source and destination have equal size and all bit patterns are valid.
        unsafe { crate::mem::transmute(a) }
    }

    /// Reinterprets lane bits without changing them.
    #[target_feature(enable = "neon")]
    pub fn vreinterpretq_u8_s16(a: int16x8_t) -> uint8x16_t {
        // SAFETY: source and destination have equal size and all bit patterns are valid.
        unsafe { crate::mem::transmute(a) }
    }

    /// Reinterprets lane bits without changing them.
    #[target_feature(enable = "neon")]
    pub fn vreinterpretq_u8_u64(a: uint64x2_t) -> uint8x16_t {
        // SAFETY: source and destination have equal size and all bit patterns are valid.
        unsafe { crate::mem::transmute(a) }
    }

    /// Replaces lane N; the immediate must be 0 or 1.
    #[rustc_legacy_const_generics(2)]
    #[target_feature(enable = "neon")]
    pub fn vsetq_lane_u64<const N: i32>(value: u64, mut a: uint64x2_t) -> uint64x2_t {
        // SAFETY: the instruction writes only the lane, whose index is checked.
        unsafe {
            crate::arch::asm!("ins {0:v}.d[{2}], {1:x}", inout(vreg) a, in(reg) value, const N,
                             options(nomem, nostack));
        }
        a
    }

    /// Replaces byte lane N.
    #[rustc_legacy_const_generics(2)]
    #[target_feature(enable = "neon")]
    pub fn vsetq_lane_u8<const N: i32>(value: u8, mut a: uint8x16_t) -> uint8x16_t {
        // SAFETY: the instruction writes only the lane, whose index is checked.
        unsafe {
            crate::arch::asm!("ins {0:v}.b[{2}], {1:w}", inout(vreg) a, in(reg) value, const N,
                             options(nomem, nostack));
        }
        a
    }

    /// Widens halfwords and shifts left; N must be in 0..=16.
    #[rustc_legacy_const_generics(1)]
    #[target_feature(enable = "neon")]
    pub fn vshll_n_u16<const N: i32>(a: uint16x4_t) -> uint32x4_t {
        let result;
        // SAFETY: widening first makes every permitted immediate fit the lanes.
        unsafe {
            crate::arch::asm!("ushll {0:v}.4s, {1:v}.4h, #0", "shl {0:v}.4s, {0:v}.4s, #{2}", out(vreg) result, in(vreg) a, const N,
                             options(nomem, nostack));
        }
        result
    }

    /// Shifts word lanes right; N must be in 1..=32.
    #[rustc_legacy_const_generics(1)]
    #[target_feature(enable = "neon")]
    pub fn vshr_n_u32<const N: i32>(a: uint32x2_t) -> uint32x2_t {
        let result;
        // SAFETY: monomorphization checks the immediate for this operation.
        unsafe {
            crate::arch::asm!("ushr {0:v}.2s, {1:v}.2s, #{2}", lateout(vreg) result, in(vreg) a, const N,
                             options(nomem, nostack));
        }
        result
    }

    /// Accumulates a halfword, starting with its least significant byte.
    #[target_feature(enable = "crc")]
    pub fn __crc32h(crc: u32, value: u16) -> u32 {
        let result;
        // SAFETY: the instruction uses only the given general registers.
        unsafe {
            crate::arch::asm!("crc32h {0:w}, {1:w}, {2:w}", lateout(reg) result, in(reg) crc, in(reg) value,
                             options(nomem, nostack));
        }
        result
    }

    /// Accumulates a word, starting with its least significant byte.
    #[target_feature(enable = "crc")]
    pub fn __crc32w(crc: u32, value: u32) -> u32 {
        let result;
        // SAFETY: the instruction uses only the given general registers.
        unsafe {
            crate::arch::asm!("crc32w {0:w}, {1:w}, {2:w}", lateout(reg) result, in(reg) crc, in(reg) value,
                             options(nomem, nostack));
        }
        result
    }

    /// Sixteen unsigned byte lanes, with Rust's NEON size and alignment.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct uint8x16_t(pub(crate) [u8; 16]);

    /// Eight unsigned halfword lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct uint16x8_t(pub(crate) [u16; 8]);

    /// Two unsigned doubleword lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct uint64x2_t(pub(crate) [u64; 2]);

    /// Four unsigned word lanes, with the Rust NEON size and alignment.
    #[allow(non_camel_case_types)]
    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    pub struct uint32x4_t(pub(crate) [u32; 4]);

    /// Reinterprets unsigned doubleword lanes as polynomial lanes.
    #[target_feature(enable = "neon")]
    pub fn vreinterpretq_p64_u64(value: uint64x2_t) -> poly64x2_t {
        poly64x2_t(value.0)
    }

    /// Reinterprets a polynomial product as two unsigned doubleword lanes.
    #[target_feature(enable = "neon,aes")]
    pub fn vreinterpretq_u64_p128(value: u128) -> uint64x2_t {
        uint64x2_t([value as u64, (value >> 64) as u64])
    }

    /// Carry-less multiplication of two 64-bit polynomials.
    #[target_feature(enable = "aes")]
    pub fn vmull_p64(a: u64, b: u64) -> u128 {
        let result: uint64x2_t;
        // SAFETY: the AES target feature enables 64-bit PMULL.
        unsafe {
            crate::arch::asm!("pmull {out}.1q, {left}.1d, {right}.1d",
                out = lateout(vreg) result, left = in(vreg) vcreate_u64(a),
                right = in(vreg) vcreate_u64(b), options(nomem, nostack, preserves_flags));
        }
        (result.0[0] as u128) | ((result.0[1] as u128) << 64)
    }

    /// Carry-less multiplication of the upper 64-bit polynomial lanes.
    #[target_feature(enable = "aes")]
    pub fn vmull_high_p64(a: poly64x2_t, b: poly64x2_t) -> u128 {
        let result: uint64x2_t;
        // SAFETY: the AES target feature enables 64-bit PMULL.
        unsafe {
            crate::arch::asm!("pmull2 {out}.1q, {left}.2d, {right}.2d",
                out = lateout(vreg) result, left = in(vreg) a,
                right = in(vreg) b, options(nomem, nostack, preserves_flags));
        }
        (result.0[0] as u128) | ((result.0[1] as u128) << 64)
    }

    /// Applies an AES encryption round without mixing columns.
    #[target_feature(enable = "aes")]
    pub fn vaeseq_u8(mut state: uint8x16_t, key: uint8x16_t) -> uint8x16_t {
        // SAFETY: the caller enables AES, and the instruction uses only its input registers.
        unsafe {
            crate::arch::asm!("aese {state}.16b, {key}.16b",
                state = inout(vreg) state, key = in(vreg) key,
                options(pure, nomem, nostack, preserves_flags));
        }
        state
    }

    /// Applies an AES decryption round without mixing columns.
    #[target_feature(enable = "aes")]
    pub fn vaesdq_u8(mut state: uint8x16_t, key: uint8x16_t) -> uint8x16_t {
        // SAFETY: the caller enables AES, and the instruction uses only its input registers.
        unsafe {
            crate::arch::asm!("aesd {state}.16b, {key}.16b",
                state = inout(vreg) state, key = in(vreg) key,
                options(pure, nomem, nostack, preserves_flags));
        }
        state
    }

    /// Mixes the columns of an AES state.
    #[target_feature(enable = "aes")]
    pub fn vaesmcq_u8(state: uint8x16_t) -> uint8x16_t {
        let result;
        // SAFETY: the caller enables AES, and the instruction uses only its input register.
        unsafe {
            crate::arch::asm!("aesmc {out}.16b, {state}.16b",
                out = lateout(vreg) result, state = in(vreg) state,
                options(pure, nomem, nostack, preserves_flags));
        }
        result
    }

    /// Applies the inverse AES column mixing transform.
    #[target_feature(enable = "aes")]
    pub fn vaesimcq_u8(state: uint8x16_t) -> uint8x16_t {
        let result;
        // SAFETY: the caller enables AES, and the instruction uses only its input register.
        unsafe {
            crate::arch::asm!("aesimc {out}.16b, {state}.16b",
                out = lateout(vreg) result, state = in(vreg) state,
                options(pure, nomem, nostack, preserves_flags));
        }
        result
    }

    /// Adds corresponding lanes modulo 2^32.
    #[target_feature(enable = "neon")]
    pub fn vaddq_u32(a: uint32x4_t, b: uint32x4_t) -> uint32x4_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("add {0:v}.4s, {1:v}.4s, {2:v}.4s", lateout(vreg) result, in(vreg) a, in(vreg) b,
                             options(nomem, nostack));
        }
        result
    }

    /// Adds corresponding lanes modulo 2^64.
    #[target_feature(enable = "neon")]
    pub fn vaddq_u64(a: uint64x2_t, b: uint64x2_t) -> uint64x2_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("add {0:v}.2d, {1:v}.2d, {2:v}.2d", lateout(vreg) result, in(vreg) a, in(vreg) b,
                             options(nomem, nostack));
        }
        result
    }

    /// Duplicates a scalar into both unsigned word lanes.
    #[target_feature(enable = "neon")]
    pub fn vmov_n_u32(value: u32) -> uint32x2_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("dup {0:v}.2s, {1:w}", lateout(vreg) result, in(reg) value,
                             options(nomem, nostack));
        }
        result
    }

    /// Keeps the low 32 bits of each unsigned doubleword lane.
    #[target_feature(enable = "neon")]
    pub fn vmovn_u64(value: uint64x2_t) -> uint32x2_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("xtn {0:v}.2s, {1:v}.2d", lateout(vreg) result, in(vreg) value,
                             options(nomem, nostack));
        }
        result
    }

    /// Multiplies two unsigned words per vector and adds their widened products.
    #[target_feature(enable = "neon")]
    pub fn vmlal_u32(mut acc: uint64x2_t, lhs: uint32x2_t, rhs: uint32x2_t) -> uint64x2_t {
        // SAFETY: the instruction updates only the accumulator's register.
        unsafe {
            crate::arch::asm!("umlal {0:v}.2d, {1:v}.2s, {2:v}.2s", inout(vreg) acc, in(vreg) lhs, in(vreg) rhs,
                             options(nomem, nostack));
        }
        acc
    }

    /// Multiplies the upper unsigned word lanes and adds their widened products.
    #[target_feature(enable = "neon")]
    pub fn vmlal_high_u32(mut acc: uint64x2_t, lhs: uint32x4_t, rhs: uint32x4_t) -> uint64x2_t {
        // SAFETY: the instruction updates only the accumulator's register.
        unsafe {
            crate::arch::asm!("umlal2 {0:v}.2d, {1:v}.4s, {2:v}.4s", inout(vreg) acc, in(vreg) lhs, in(vreg) rhs,
                             options(nomem, nostack));
        }
        acc
    }

    /// Subtracts corresponding signed lanes modulo 2^32.
    #[target_feature(enable = "neon")]
    pub fn vsubq_s32(a: int32x4_t, b: int32x4_t) -> int32x4_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("sub {0:v}.4s, {1:v}.4s, {2:v}.4s", lateout(vreg) result, in(vreg) a, in(vreg) b,
                             options(nomem, nostack));
        }
        result
    }

    /// Reads four signed words without requiring pointer alignment.
    ///
    /// # Safety
    /// The pointer must address sixteen readable initialized bytes and NEON must be available.
    #[target_feature(enable = "neon")]
    pub unsafe fn vld1q_s32(ptr: *const i32) -> int32x4_t {
        // SAFETY: the caller provides sixteen initialized bytes.
        unsafe { crate::ptr::read_unaligned(ptr.cast::<int32x4_t>()) }
    }

    /// Writes four signed words without requiring pointer alignment.
    ///
    /// # Safety
    /// The pointer must address sixteen writable bytes and NEON must be available.
    #[target_feature(enable = "neon")]
    pub unsafe fn vst1q_s32(ptr: *mut i32, value: int32x4_t) {
        // SAFETY: the caller provides sixteen writable bytes.
        unsafe { crate::ptr::write_unaligned(ptr.cast::<int32x4_t>(), value) }
    }

    /// Reads four words, without requiring pointer alignment.
    ///
    /// # Safety
    /// `ptr` must address sixteen readable initialized bytes.
    pub unsafe fn vld1q_u32(ptr: *const u32) -> uint32x4_t {
        // SAFETY: the caller provides sixteen initialized bytes.
        unsafe { crate::ptr::read_unaligned(ptr.cast::<uint32x4_t>()) }
    }

    /// Reads two doublewords, without requiring pointer alignment.
    ///
    /// # Safety
    /// `ptr` must address sixteen readable initialized bytes.
    pub unsafe fn vld1q_u64(ptr: *const u64) -> uint64x2_t {
        // SAFETY: the caller provides sixteen initialized bytes.
        unsafe { crate::ptr::read_unaligned(ptr.cast::<uint64x2_t>()) }
    }

    /// Reinterprets the same sixteen bytes as four words.
    #[target_feature(enable = "neon")]
    pub fn vreinterpretq_u32_u8(a: uint8x16_t) -> uint32x4_t {
        // SAFETY: size/alignment agree and every destination bit pattern is valid.
        unsafe { *(&a as *const uint8x16_t as *const uint32x4_t) }
    }

    /// How an instruction names the lanes of a vector, or of one lane of it.
    macro_rules! neon_lanes {
        (int8x8_t) => { "8b" }; (uint8x8_t) => { "8b" }; (poly8x8_t) => { "8b" };
        (int8x16_t) => { "16b" }; (uint8x16_t) => { "16b" }; (poly8x16_t) => { "16b" };
        (int16x4_t) => { "4h" }; (uint16x4_t) => { "4h" }; (poly16x4_t) => { "4h" };
        (float16x4_t) => { "4h" }; (float16x8_t) => { "8h" };
        (int16x8_t) => { "8h" }; (uint16x8_t) => { "8h" }; (poly16x8_t) => { "8h" };
        (int32x2_t) => { "2s" }; (uint32x2_t) => { "2s" }; (float32x2_t) => { "2s" };
        (int32x4_t) => { "4s" }; (uint32x4_t) => { "4s" }; (float32x4_t) => { "4s" };
        (int64x2_t) => { "2d" }; (uint64x2_t) => { "2d" }; (poly64x2_t) => { "2d" };
        (float64x2_t) => { "2d" };
    }
    macro_rules! neon_lane {
        (1) => { "b" }; (2) => { "h" }; (4) => { "s" }; (8) => { "d" };
    }

    /// Repeats a number in every lane.
    macro_rules! neon_broadcast {
        ($value:expr, $scalar:ident, $vector:ident, 1) => { $vector([$value]) };
        ($value:expr, f32, $vector:ident, $lanes:tt) => {
            neon_broadcast!(@ $value, vreg, "{1:v}.s[0]", $vector)
        };
        ($value:expr, f64, $vector:ident, $lanes:tt) => {
            neon_broadcast!(@ $value, vreg, "{1:v}.d[0]", $vector)
        };
        ($value:expr, i64, $vector:ident, $lanes:tt) => {
            neon_broadcast!(@ $value, reg, "{1:x}", $vector)
        };
        ($value:expr, u64, $vector:ident, $lanes:tt) => {
            neon_broadcast!(@ $value, reg, "{1:x}", $vector)
        };
        ($value:expr, $scalar:ident, $vector:ident, $lanes:tt) => {
            neon_broadcast!(@ $value, reg, "{1:w}", $vector)
        };
        (@ $value:expr, $class:ident, $from:literal, $vector:ident) => {{
            let value = $value;
            let result: $vector;
            // SAFETY: the instruction uses only the given registers.
            unsafe {
                crate::arch::asm!(concat!("dup {0:v}.", neon_lanes!($vector), ", ", $from),
                                  lateout(vreg) result, in($class) value, options(nomem, nostack));
            }
            result
        }};
    }

    /// Replaces the lane of a vector that a checked constant selects.
    macro_rules! neon_insert {
        ($vector:expr, $lane:ident, $value:expr, u8) => { neon_insert!(@ $vector, $lane, $value, reg, "b", "{1:w}") };
        ($vector:expr, $lane:ident, $value:expr, i8) => { neon_insert!(@ $vector, $lane, $value, reg, "b", "{1:w}") };
        ($vector:expr, $lane:ident, $value:expr, u16) => { neon_insert!(@ $vector, $lane, $value, reg, "h", "{1:w}") };
        ($vector:expr, $lane:ident, $value:expr, i16) => { neon_insert!(@ $vector, $lane, $value, reg, "h", "{1:w}") };
        ($vector:expr, $lane:ident, $value:expr, u32) => { neon_insert!(@ $vector, $lane, $value, reg, "s", "{1:w}") };
        ($vector:expr, $lane:ident, $value:expr, i32) => { neon_insert!(@ $vector, $lane, $value, reg, "s", "{1:w}") };
        ($vector:expr, $lane:ident, $value:expr, u64) => { neon_insert!(@ $vector, $lane, $value, reg, "d", "{1:x}") };
        ($vector:expr, $lane:ident, $value:expr, i64) => { neon_insert!(@ $vector, $lane, $value, reg, "d", "{1:x}") };
        ($vector:expr, $lane:ident, $value:expr, f32) => { neon_insert!(@ $vector, $lane, $value, vreg, "s", "{1:v}.s[0]") };
        ($vector:expr, $lane:ident, $value:expr, f64) => { neon_insert!(@ $vector, $lane, $value, vreg, "d", "{1:v}.d[0]") };
        (@ $vector:expr, $lane:ident, $value:expr, $class:ident, $size:literal, $from:literal) => {{
            let value = $value;
            let mut vector = $vector;
            // SAFETY: the instruction writes only the lane, whose number the
            // compiler checks.
            unsafe {
                crate::arch::asm!(concat!("ins {0:v}.", $size, "[{2}], ", $from),
                                  inout(vreg) vector, in($class) value, const $lane,
                                  options(nomem, nostack));
            }
            vector
        }};
    }

    macro_rules! neon_reinterpret {
        ($name:ident, $from:ty, $to:ty) => {
            neon_reinterpret!($name, $from, $to, "neon");
        };
        ($name:ident, $from:ty, $to:ty, $features:literal) => {
            /// Reinterprets the value's bits as a different NEON type.
            #[target_feature(enable = $features)]
            pub fn $name(value: $from) -> $to {
                // SAFETY: both types have the same size and every destination
                // bit pattern is valid.
                unsafe { crate::mem::transmute(value) }
            }
        };
    }
    neon_reinterpret!(vreinterpretq_u32_u64, uint64x2_t, uint32x4_t);
    neon_reinterpret!(vreinterpretq_u64_u32, uint32x4_t, uint64x2_t);
    neon_reinterpret!(vreinterpretq_u8_u32, uint32x4_t, uint8x16_t);
    neon_reinterpret!(vreinterpretq_u32_u16, uint16x8_t, uint32x4_t);
    neon_reinterpret!(vreinterpretq_u8_u16, uint16x8_t, uint8x16_t);
    neon_reinterpret!(vreinterpretq_u16_u32, uint32x4_t, uint16x8_t);
    neon_reinterpret!(vreinterpretq_s32_s16, int16x8_t, int32x4_t);
    neon_reinterpret!(vreinterpretq_u64_s64, int64x2_t, uint64x2_t);

    /// Shifts both doubleword lanes right by an immediate in 1..=64.
    #[rustc_legacy_const_generics(1)]
    #[target_feature(enable = "neon")]
    pub fn vshrq_n_u64<const N: i32>(a: uint64x2_t) -> uint64x2_t {
        let result;
        // SAFETY: monomorphization checks the immediate for this operation.
        unsafe {
            crate::arch::asm!("ushr {0:v}.2d, {1:v}.2d, #{2}", lateout(vreg) result, in(vreg) a, const N,
                             options(nomem, nostack));
        }
        result
    }

    /// Extracts a word lane. The compiler checks the immediate index.
    #[rustc_legacy_const_generics(1)]
    #[target_feature(enable = "neon")]
    pub fn vgetq_lane_u32<const N:i32>(a:uint32x4_t)->u32{a.0[N as usize]}

    /// Extracts two lanes from the concatenation of `a` and `b`.
    #[rustc_legacy_const_generics(2)]
    #[target_feature(enable = "neon")]
    pub fn vextq_u64<const N: i32>(a: uint64x2_t, b: uint64x2_t) -> uint64x2_t {
        const { assert!(N >= 0 && N < 2); }
        let result;
        // SAFETY: the byte offset lies within the first vector.
        unsafe {
            crate::arch::asm!("ext {0:v}.16b, {1:v}.16b, {2:v}.16b, #{3}", lateout(vreg) result, in(vreg) a, in(vreg) b, const N * 8,
                             options(nomem, nostack));
        }
        result
    }

    /// Eight unsigned byte lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct uint8x8_t(pub(crate) [u8; 8]);

    /// Eight signed byte lanes.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct int8x8_t(pub(crate) [i8; 8]);

    /// One unsigned doubleword lane.
    #[allow(non_camel_case_types)]
    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub struct uint64x1_t(pub(crate) [u64; 1]);

    /// Combines the low and high unsigned doubleword lanes.
    #[target_feature(enable = "neon")]
    pub fn vcombine_u64(low: uint64x1_t, high: uint64x1_t) -> uint64x2_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("zip1 {0:v}.2d, {1:v}.2d, {2:v}.2d", lateout(vreg) result, in(vreg) low, in(vreg) high,
                             options(nomem, nostack));
        }
        result
    }

    /// Reads eight bytes without an alignment requirement.
    pub unsafe fn vld1_u8(ptr: *const u8) -> uint8x8_t {
        unsafe { __neon_vld1_u8(ptr) }
    }

    /// Writes eight bytes without an alignment requirement.
    pub unsafe fn vst1_u8(ptr: *mut u8, value: uint8x8_t) {
        unsafe { __neon_vst1_u8(ptr, value) }
    }

    #[target_feature(enable = "neon")]
    pub fn vdup_n_u8(value: u8) -> uint8x8_t {
        __neon_vdup_n_u8(value)
    }

    #[target_feature(enable = "neon")]
    pub fn vceq_u8(a: uint8x8_t, b: uint8x8_t) -> uint8x8_t {
        __neon_vceq_u8(a, b)
    }

    #[target_feature(enable = "neon")]
    pub fn vorr_u8(a: uint8x8_t, b: uint8x8_t) -> uint8x8_t {
        __neon_vorr_u8(a, b)
    }

    #[target_feature(enable = "neon")]
    pub fn vcltz_s8(a: int8x8_t) -> uint8x8_t {
        __neon_vcltz_s8(a)
    }

    #[target_feature(enable = "neon")]
    pub fn vcgez_s8(a: int8x8_t) -> uint8x8_t {
        __neon_vcgez_s8(a)
    }

    #[target_feature(enable = "neon")]
    pub fn vreinterpret_s8_u8(a: uint8x8_t) -> int8x8_t {
        unsafe { *(&a as *const uint8x8_t as *const int8x8_t) }
    }

    #[rustc_intrinsic]
    unsafe fn __neon_vld1_u8(ptr: *const u8) -> uint8x8_t {
        loop {}
    }
    #[rustc_intrinsic]
    unsafe fn __neon_vst1_u8(ptr: *mut u8, value: uint8x8_t) {
        loop {}
    }
    #[rustc_intrinsic]
    fn __neon_vdup_n_u8(value: u8) -> uint8x8_t {
        loop {}
    }
    #[rustc_intrinsic]
    fn __neon_vceq_u8(a: uint8x8_t, b: uint8x8_t) -> uint8x8_t {
        loop {}
    }
    #[rustc_intrinsic]
    fn __neon_vorr_u8(a: uint8x8_t, b: uint8x8_t) -> uint8x8_t {
        loop {}
    }
    #[rustc_intrinsic]
    fn __neon_vcltz_s8(a: int8x8_t) -> uint8x8_t {
        loop {}
    }
    #[rustc_intrinsic]
    fn __neon_vcgez_s8(a: int8x8_t) -> uint8x8_t {
        loop {}
    }

    /// Reads sixteen readable bytes, without an alignment requirement.
    pub unsafe fn vld1q_u8(ptr: *const u8) -> uint8x16_t {
        unsafe { __neon_vld1q_u8(ptr) }
    }

    /// Two consecutive sixteen-byte vectors.
    #[allow(non_camel_case_types)]
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct uint8x16x2_t(pub uint8x16_t, pub uint8x16_t);

    /// Reads thirty-two readable bytes without an alignment requirement.
    pub unsafe fn vld1q_u8_x2(ptr: *const u8) -> uint8x16x2_t {
        // SAFETY: the caller provides thirty-two readable bytes.
        unsafe { uint8x16x2_t(vld1q_u8(ptr), vld1q_u8(ptr.add(16))) }
    }

    /// Duplicates a byte into all sixteen lanes.
    #[target_feature(enable = "neon")]
    pub fn vdupq_n_u8(value: u8) -> uint8x16_t {
        __neon_vdupq_n_u8(value)
    }

    /// Compares lanes, producing 255 for equal lanes and zero otherwise.
    #[target_feature(enable = "neon")]
    pub fn vceqq_u8(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        __neon_vceqq_u8(a, b)
    }

    /// Bitwise intersection.
    #[target_feature(enable = "neon")]
    pub fn vandq_u8(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        __neon_vandq_u8(a, b)
    }

    /// Bitwise union.
    #[target_feature(enable = "neon")]
    pub fn vorrq_u8(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        __neon_vorrq_u8(a, b)
    }

    /// Reinterprets all bits as eight halfwords.
    #[target_feature(enable = "neon")]
    pub fn vreinterpretq_u16_u8(a: uint8x16_t) -> uint16x8_t {
        // SAFETY: equal sizes and alignments; all destination bits are valid.
        unsafe { *(&a as *const uint8x16_t as *const uint16x8_t) }
    }

    /// Reinterprets all bits as two doublewords.
    #[target_feature(enable = "neon")]
    pub fn vreinterpretq_u64_u8(a: uint8x16_t) -> uint64x2_t {
        // SAFETY: equal sizes and alignments; all destination bits are valid.
        unsafe { *(&a as *const uint8x16_t as *const uint64x2_t) }
    }

    /// Reinterprets all bits as one doubleword.
    #[target_feature(enable = "neon")]
    pub fn vreinterpret_u64_u8(a: uint8x8_t) -> uint64x1_t {
        // SAFETY: equal sizes and alignments; all destination bits are valid.
        unsafe { *(&a as *const uint8x8_t as *const uint64x1_t) }
    }

    /// Extracts lane 0 or 1. The compiler checks the constant lane.
    #[rustc_legacy_const_generics(1)]
    #[target_feature(enable = "neon")]
    pub fn vgetq_lane_u64<const LANE: i32>(a: uint64x2_t) -> u64 {
        __neon_vgetq_lane_u64::<LANE>(a)
    }

    /// Extracts lane 0. The compiler checks the constant lane.
    #[rustc_legacy_const_generics(1)]
    #[target_feature(enable = "neon")]
    pub fn vget_lane_u64<const LANE: i32>(a: uint64x1_t) -> u64 {
        __neon_vget_lane_u64::<LANE>(a)
    }

    /// Shifts each halfword right by N bits, keeping its low byte.
    /// N must be a compile-time constant in 1..=8.
    ///
    /// # Safety
    /// The caller must run on an AArch64 target with NEON.
    #[rustc_legacy_const_generics(1)]
    #[target_feature(enable = "neon")]
    pub fn vshrn_n_u16<const N: i32>(a: uint16x8_t) -> uint8x8_t {
        __neon_vshrn_n_u16::<N>(a)
    }

    #[rustc_intrinsic]
    fn __neon_vshrn_n_u16<const N: i32>(a: uint16x8_t) -> uint8x8_t {
        loop {}
    }

    /// Pairwise unsigned maxima of a, followed by those of b.
    ///
    /// # Safety
    /// The caller must run on an AArch64 target with NEON.
    #[target_feature(enable = "neon")]
    pub fn vpmaxq_u8(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        __neon_vpmaxq_u8(a, b)
    }

    #[rustc_intrinsic]
    fn __neon_vpmaxq_u8(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        loop {}
    }

    macro_rules! debug_lanes {
        ($vector:ident $(, $half:ident)?) => {
            impl crate::fmt::Debug for $vector {
                fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
                    let mut tuple = f.debug_tuple(stringify!($vector));
                    for value in &self.0 {
                        debug_lanes!(@field tuple, value $(, $half)?);
                    }
                    tuple.finish()
                }
            }
        };
        (@field $tuple:ident, $value:ident) => { $tuple.field($value) };
        (@field $tuple:ident, $value:ident, $half:ident) => { $tuple.field(&$half(*$value)) };
    }

    struct HalfLane(u16);

    impl crate::fmt::Debug for HalfLane {
        fn fmt(&self, f: &mut crate::fmt::Formatter<'_>) -> crate::fmt::Result {
            crate::float::debug_f16(self.0, f)
        }
    }

    debug_lanes!(float16x4_t, HalfLane);
    debug_lanes!(float16x8_t, HalfLane);
    debug_lanes!(float32x2_t);
    debug_lanes!(float32x4_t);
    debug_lanes!(float64x1_t);
    debug_lanes!(float64x2_t);
    debug_lanes!(int16x4_t);
    debug_lanes!(int64x1_t);
    debug_lanes!(int64x2_t);
    debug_lanes!(poly8x8_t);
    debug_lanes!(poly8x16_t);
    debug_lanes!(poly16x4_t);
    debug_lanes!(poly16x8_t);
    debug_lanes!(poly64x1_t);
    debug_lanes!(poly64x2_t);
    debug_lanes!(int8x16_t);
    debug_lanes!(int16x8_t);
    debug_lanes!(int32x2_t);
    debug_lanes!(int32x4_t);
    debug_lanes!(uint16x4_t);
    debug_lanes!(uint32x2_t);
    debug_lanes!(uint8x16_t);
    debug_lanes!(uint16x8_t);
    debug_lanes!(uint64x2_t);
    debug_lanes!(uint32x4_t);
    debug_lanes!(uint8x8_t);
    debug_lanes!(int8x8_t);
    debug_lanes!(uint64x1_t);

    // Public wrappers remain callable when reified as unsafe function pointers.
    #[rustc_intrinsic]
    unsafe fn __neon_vld1q_u8(ptr: *const u8) -> uint8x16_t {
        loop {}
    }

    #[rustc_intrinsic]
    fn __neon_vdupq_n_u8(value: u8) -> uint8x16_t {
        loop {}
    }

    #[rustc_intrinsic]
    fn __neon_vceqq_u8(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        loop {}
    }

    #[rustc_intrinsic]
    fn __neon_vandq_u8(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        loop {}
    }

    #[rustc_intrinsic]
    fn __neon_vorrq_u8(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        loop {}
    }

    #[rustc_intrinsic]
    fn __neon_vgetq_lane_u64<const LANE: i32>(a: uint64x2_t) -> u64 {
        loop {}
    }

    #[rustc_intrinsic]
    fn __neon_vget_lane_u64<const LANE: i32>(a: uint64x1_t) -> u64 {
        loop {}
    }



    /// Compares each lane for equality and returns the corresponding mask.
    #[target_feature(enable = "neon")]
    pub fn vceqq_s64(a: int64x2_t, b: int64x2_t) -> uint64x2_t {
        vceqq_u64(vreinterpretq_u64_s64(a), vreinterpretq_u64_s64(b))
    }

    /// Reads four halfwords without requiring pointer alignment.
    ///
    /// # Safety
    /// The pointer must provide eight readable initialized bytes.
    #[target_feature(enable = "neon")]
    pub unsafe fn vld1_u16(pointer: *const u16) -> uint16x4_t {
        // SAFETY: the caller provides four initialized halfwords.
        unsafe { crate::ptr::read_unaligned(pointer.cast::<uint16x4_t>()) }
    }

    /// Extracts one word lane. N selects lane 0 or 1.
    #[rustc_legacy_const_generics(1)]
    #[target_feature(enable = "neon")]
    pub fn vget_lane_u32<const N: i32>(value: uint32x2_t) -> u32 {
        value.0[N as usize]
    }

    /// Reads 64 consecutive bytes in four vectors.
    ///
    /// # Safety
    /// The pointer must provide 64 readable initialized bytes.
    #[target_feature(enable = "neon")]
    pub unsafe fn vld1q_u8_x4(pointer: *const u8) -> uint8x16x4_t {
        // SAFETY: all four consecutive loads are within the supplied range.
        unsafe {
            uint8x16x4_t(
                vld1q_u8(pointer),
                vld1q_u8(pointer.add(16)),
                vld1q_u8(pointer.add(32)),
                vld1q_u8(pointer.add(48)),
            )
        }
    }

    // Keep the instruction and operand types visible at each definition. The
    // compiler handles the vector register moves at the Rust call boundary.
    macro_rules! neon_unary {
        ($name:ident, $input:ty, $output:ty, $instruction:literal $(, $feature:literal)?) => {
            #[inline]
            #[target_feature(enable = "neon")]
            $(#[target_feature(enable = $feature)])?
            pub fn $name(value: $input) -> $output {
                let result;
                // SAFETY: the instruction uses only the given SIMD registers.
                unsafe {
                    crate::arch::asm!($instruction, lateout(vreg) result, in(vreg) value,
                                     options(nomem, nostack));
                }
                result
            }
        };
    }

    macro_rules! neon_binary {
        ($name:ident, $left:ty, $right:ty, $output:ty, $instruction:literal $(, $feature:literal)?) => {
            #[inline]
            #[target_feature(enable = "neon")]
            $(#[target_feature(enable = $feature)])?
            pub fn $name(a: $left, b: $right) -> $output {
                let result;
                // SAFETY: the instruction reads both operands before writing
                // the result and uses no memory or stack.
                unsafe {
                    crate::arch::asm!($instruction, lateout(vreg) result, in(vreg) a, in(vreg) b,
                                     options(nomem, nostack));
                }
                result
            }
        };
    }

    neon_unary!(vrecpeq_f32, float32x4_t, float32x4_t, "frecpe {0:v}.4s, {1:v}.4s");
    neon_binary!(vrecpsq_f32, float32x4_t, float32x4_t, float32x4_t,
                 "frecps {0:v}.4s, {1:v}.4s, {2:v}.4s");
    neon_unary!(vrsqrteq_f32, float32x4_t, float32x4_t, "frsqrte {0:v}.4s, {1:v}.4s");
    neon_binary!(vrsqrtsq_f32, float32x4_t, float32x4_t, float32x4_t,
                 "frsqrts {0:v}.4s, {1:v}.4s, {2:v}.4s");
    neon_binary!(vcleq_u16, uint16x8_t, uint16x8_t, uint16x8_t,
                 "cmhs {0:v}.8h, {2:v}.8h, {1:v}.8h");

    neon_binary!(vcgeq_u32, uint32x4_t, uint32x4_t, uint32x4_t,
                 "cmhs {0:v}.4s, {1:v}.4s, {2:v}.4s");
    neon_binary!(vcleq_u32, uint32x4_t, uint32x4_t, uint32x4_t,
                 "cmhs {0:v}.4s, {2:v}.4s, {1:v}.4s");
    neon_binary!(vcltq_u32, uint32x4_t, uint32x4_t, uint32x4_t,
                 "cmhi {0:v}.4s, {2:v}.4s, {1:v}.4s");
    neon_binary!(vuzp1q_u32, uint32x4_t, uint32x4_t, uint32x4_t,
                 "uzp1 {0:v}.4s, {1:v}.4s, {2:v}.4s");
    neon_binary!(vuzp2q_u32, uint32x4_t, uint32x4_t, uint32x4_t,
                 "uzp2 {0:v}.4s, {1:v}.4s, {2:v}.4s");

    /// Adds halfword lanes modulo 2^16.
    neon_binary!(vaddq_u16, uint16x8_t, uint16x8_t, uint16x8_t,
                 "add {0:v}.8h, {1:v}.8h, {2:v}.8h");

    /// Compares signed byte lanes with zero, returning all-bit masks.
    neon_unary!(vcgtzq_s8, int8x16_t, uint8x16_t, "cmgt {0:v}.16b, {1:v}.16b, #0");

    /// Reverses bytes independently inside each word.
    neon_unary!(vrev32q_u8, uint8x16_t, uint8x16_t, "rev32 {0:v}.16b, {1:v}.16b");

    /// Reverses bytes independently inside each doubleword.
    neon_unary!(vrev64q_u8, uint8x16_t, uint8x16_t, "rev64 {0:v}.16b, {1:v}.16b");

    /// Reverses halfword lanes within each word.
    neon_unary!(vrev32q_u16, uint16x8_t, uint16x8_t, "rev32 {0:v}.8h, {1:v}.8h");

    /// Takes the bitwise OR of corresponding words.
    neon_binary!(vorrq_u32, uint32x4_t, uint32x4_t, uint32x4_t,
                 "orr {0:v}.16b, {1:v}.16b, {2:v}.16b");

    /// Takes the bitwise XOR of corresponding words.
    neon_binary!(veorq_u32, uint32x4_t, uint32x4_t, uint32x4_t,
                 "eor {0:v}.16b, {1:v}.16b, {2:v}.16b");

    /// Takes the bitwise union of halfword lanes.
    neon_binary!(vorrq_u16, uint16x8_t, uint16x8_t, uint16x8_t,
                 "orr {0:v}.16b, {1:v}.16b, {2:v}.16b");

    /// Sums all sixteen bytes after widening them to halfwords.
    neon_unary!(vaddlvq_u8, uint8x16_t, u16, "uaddlv {0:h}, {1:v}.16b");

    /// Compares signed bytes, producing an all-ones or all-zeroes mask.
    neon_binary!(vcgtq_s8, int8x16_t, int8x16_t, uint8x16_t,
                 "cmgt {0:v}.16b, {1:v}.16b, {2:v}.16b");

    /// Complements every vector bit.
    neon_unary!(vmvnq_u8, uint8x16_t, uint8x16_t, "mvn {0:v}.16b, {1:v}.16b");

    /// Returns the largest unsigned byte lane.
    neon_unary!(vmaxvq_u8, uint8x16_t, u8, "umaxv {0:b}, {1:v}.16b");

    /// Adds the halfword lanes with wrapping arithmetic.
    neon_unary!(vaddvq_s16, int16x8_t, i16, "addv {0:h}, {1:v}.8h");
    neon_binary!(vaddq_u8, uint8x16_t, uint8x16_t, uint8x16_t,
                 "add {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vsubq_u8, uint8x16_t, uint8x16_t, uint8x16_t,
                 "sub {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vqsubq_u8, uint8x16_t, uint8x16_t, uint8x16_t,
                 "uqsub {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vbicq_u8, uint8x16_t, uint8x16_t, uint8x16_t,
                 "bic {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vcleq_u8, uint8x16_t, uint8x16_t, uint8x16_t,
                 "cmhs {0:v}.16b, {2:v}.16b, {1:v}.16b");
    neon_binary!(vaddq_s8, int8x16_t, int8x16_t, int8x16_t,
                 "add {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vsubq_s8, int8x16_t, int8x16_t, int8x16_t,
                 "sub {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vaddq_s64, int64x2_t, int64x2_t, int64x2_t,
                 "add {0:v}.2d, {1:v}.2d, {2:v}.2d");
    neon_binary!(vsubq_s64, int64x2_t, int64x2_t, int64x2_t,
                 "sub {0:v}.2d, {1:v}.2d, {2:v}.2d");
    neon_binary!(vandq_s8, int8x16_t, int8x16_t, int8x16_t,
                 "and {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vandq_s16, int16x8_t, int16x8_t, int16x8_t,
                 "and {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vandq_s32, int32x4_t, int32x4_t, int32x4_t,
                 "and {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vandq_s64, int64x2_t, int64x2_t, int64x2_t,
                 "and {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vorrq_s8, int8x16_t, int8x16_t, int8x16_t,
                 "orr {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vorrq_s16, int16x8_t, int16x8_t, int16x8_t,
                 "orr {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vorrq_s64, int64x2_t, int64x2_t, int64x2_t,
                 "orr {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(veorq_s8, int8x16_t, int8x16_t, int8x16_t,
                 "eor {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(veorq_s16, int16x8_t, int16x8_t, int16x8_t,
                 "eor {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(veorq_s32, int32x4_t, int32x4_t, int32x4_t,
                 "eor {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(veorq_s64, int64x2_t, int64x2_t, int64x2_t,
                 "eor {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vcgtq_u16, uint16x8_t, uint16x8_t, uint16x8_t,
                 "cmhi {0:v}.8h, {1:v}.8h, {2:v}.8h");
    neon_binary!(vceqq_u16, uint16x8_t, uint16x8_t, uint16x8_t,
                 "cmeq {0:v}.8h, {1:v}.8h, {2:v}.8h");
    neon_binary!(vandq_u16, uint16x8_t, uint16x8_t, uint16x8_t,
                 "and {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vsubq_u16, uint16x8_t, uint16x8_t, uint16x8_t,
                 "sub {0:v}.8h, {1:v}.8h, {2:v}.8h");
    neon_unary!(vaddvq_u16, uint16x8_t, u16, "addv {0:h}, {1:v}.8h");

    /// Repeats a scalar in every lane.
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vdupq_n_u16(value: u16) -> uint16x8_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("dup {0:v}.8h, {1:w}", lateout(vreg) result, in(reg) value,
                             options(nomem, nostack));
        }
        result
    }

    neon_binary!(vcgtq_u32, uint32x4_t, uint32x4_t, uint32x4_t,
                 "cmhi {0:v}.4s, {1:v}.4s, {2:v}.4s");
    neon_binary!(vceqq_u32, uint32x4_t, uint32x4_t, uint32x4_t,
                 "cmeq {0:v}.4s, {1:v}.4s, {2:v}.4s");
    neon_binary!(vandq_u32, uint32x4_t, uint32x4_t, uint32x4_t,
                 "and {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vsubq_u32, uint32x4_t, uint32x4_t, uint32x4_t,
                 "sub {0:v}.4s, {1:v}.4s, {2:v}.4s");
    neon_unary!(vaddvq_u32, uint32x4_t, u32, "addv {0:s}, {1:v}.4s");

    /// Repeats a scalar in every lane.
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vdupq_n_u32(value: u32) -> uint32x4_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("dup {0:v}.4s, {1:w}", lateout(vreg) result, in(reg) value,
                             options(nomem, nostack));
        }
        result
    }

    neon_binary!(vcgtq_u64, uint64x2_t, uint64x2_t, uint64x2_t,
                 "cmhi {0:v}.2d, {1:v}.2d, {2:v}.2d");
    neon_binary!(vceqq_u64, uint64x2_t, uint64x2_t, uint64x2_t,
                 "cmeq {0:v}.2d, {1:v}.2d, {2:v}.2d");
    neon_binary!(vandq_u64, uint64x2_t, uint64x2_t, uint64x2_t,
                 "and {0:v}.16b, {1:v}.16b, {2:v}.16b");
    neon_binary!(vsubq_u64, uint64x2_t, uint64x2_t, uint64x2_t,
                 "sub {0:v}.2d, {1:v}.2d, {2:v}.2d");
    neon_unary!(vaddvq_u64, uint64x2_t, u64, "addp {0:d}, {1:v}.2d");

    /// Repeats a scalar in every lane.
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vdupq_n_u64(value: u64) -> uint64x2_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("dup {0:v}.2d, {1:x}", lateout(vreg) result, in(reg) value,
                             options(nomem, nostack));
        }
        result
    }

    macro_rules! neon_select {
        ($name:ident, $mask:ident, $vector:ident) => {
            /// Selects each bit from a when the mask bit is one, and from b otherwise.
            #[inline]
            #[target_feature(enable = "neon")]
            pub fn $name(mask: $mask, a: $vector, b: $vector) -> $vector {
                let result;
                // SAFETY: both vector types have the same size and no invalid
                // bit patterns. The instruction updates only the mask.
                unsafe {
                    let mask = crate::mem::transmute::<$mask, $vector>(mask);
                    crate::arch::asm!("bsl {0:v}.16b, {1:v}.16b, {2:v}.16b",
                                     inout(vreg) mask => result, in(vreg) a, in(vreg) b,
                                     options(nomem, nostack));
                }
                result
            }
        };
    }
    neon_select!(vbslq_u8, uint8x16_t, uint8x16_t);
    neon_select!(vbslq_s8, uint8x16_t, int8x16_t);
    neon_select!(vbslq_s16, uint16x8_t, int16x8_t);
    neon_select!(vbslq_s32, uint32x4_t, int32x4_t);
    neon_select!(vbslq_s64, uint64x2_t, int64x2_t);

    /// Multiplies lanes by a scalar and adds modulo the lane width.
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vmla_n_s32(mut a: int32x2_t, b: int32x2_t, value: i32) -> int32x2_t {
        // SAFETY: the instruction updates only the accumulator register.
        unsafe {
            crate::arch::asm!("mla {0:v}.2s, {1:v}.2s, {2:v}.2s", inout(vreg) a,
                             in(vreg) b, in(vreg) int32x2_t([value; 2]), options(nomem, nostack));
        }
        a
    }

    /// Multiplies lanes by a scalar and adds modulo the lane width.
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vmlaq_n_s16(mut a: int16x8_t, b: int16x8_t, value: i16) -> int16x8_t {
        // SAFETY: the instruction updates only the accumulator register.
        unsafe {
            crate::arch::asm!("mla {0:v}.8h, {1:v}.8h, {2:v}.8h", inout(vreg) a,
                             in(vreg) b, in(vreg) int16x8_t([value; 8]), options(nomem, nostack));
        }
        a
    }

    /// Multiplies lanes by a scalar and adds modulo the lane width.
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vmlaq_n_s32(mut a: int32x4_t, b: int32x4_t, value: i32) -> int32x4_t {
        // SAFETY: the instruction updates only the accumulator register.
        unsafe {
            crate::arch::asm!("mla {0:v}.4s, {1:v}.4s, {2:v}.4s", inout(vreg) a,
                             in(vreg) b, in(vreg) int32x4_t([value; 4]), options(nomem, nostack));
        }
        a
    }

    /// Returns the saturated high half of signed doubled products.
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vqdmulh_n_s32(a: int32x2_t, value: i32) -> int32x2_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("sqdmulh {0:v}.2s, {1:v}.2s, {2:v}.2s",
                             lateout(vreg) result, in(vreg) a, in(vreg) int32x2_t([value; 2]),
                             options(nomem, nostack));
        }
        result
    }

    /// Returns the saturated high half of signed doubled products.
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vqdmulhq_n_s16(a: int16x8_t, value: i16) -> int16x8_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("sqdmulh {0:v}.8h, {1:v}.8h, {2:v}.8h",
                             lateout(vreg) result, in(vreg) a, in(vreg) int16x8_t([value; 8]),
                             options(nomem, nostack));
        }
        result
    }

    /// Returns the saturated high half of signed doubled products.
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vqdmulhq_n_s32(a: int32x4_t, value: i32) -> int32x4_t {
        let result;
        // SAFETY: the instruction uses only the given SIMD registers.
        unsafe {
            crate::arch::asm!("sqdmulh {0:v}.4s, {1:v}.4s, {2:v}.4s",
                             lateout(vreg) result, in(vreg) a, in(vreg) int32x4_t([value; 4]),
                             options(nomem, nostack));
        }
        result
    }

    /// Stores sixteen bytes without an alignment requirement.
    ///
    /// # Safety
    /// `ptr` must address sixteen writable bytes.
    #[inline]
    #[target_feature(enable = "neon")]
    pub unsafe fn vst1q_u8(ptr: *mut u8, a: uint8x16_t) {
        // SAFETY: the caller provides sixteen writable bytes.
        unsafe { crate::ptr::write_unaligned(ptr.cast::<uint8x16_t>(), a) }
    }

    /// Writes four words without requiring pointer alignment.
    ///
    /// # Safety
    /// `ptr` must address sixteen writable bytes.
    #[inline]
    #[target_feature(enable = "neon")]
    pub unsafe fn vst1q_u32(ptr: *mut u32, a: uint32x4_t) {
        // SAFETY: the caller provides sixteen writable bytes.
        unsafe { crate::ptr::write_unaligned(ptr.cast::<uint32x4_t>(), a) }
    }

    /// Writes two doublewords without requiring pointer alignment.
    ///
    /// # Safety
    /// `ptr` must address sixteen writable bytes.
    #[inline]
    #[target_feature(enable = "neon")]
    pub unsafe fn vst1q_u64(ptr: *mut u64, a: uint64x2_t) {
        // SAFETY: the caller provides sixteen writable bytes.
        unsafe { crate::ptr::write_unaligned(ptr.cast::<uint64x2_t>(), a) }
    }

    /// Reads eight halfwords without requiring pointer alignment.
    ///
    /// # Safety
    /// `pointer` must address sixteen readable initialized bytes.
    #[inline]
    #[target_feature(enable = "neon")]
    pub unsafe fn vld1q_u16(pointer: *const u16) -> uint16x8_t {
        // SAFETY: the caller provides sixteen readable initialized bytes.
        unsafe { crate::ptr::read_unaligned(pointer.cast::<uint16x8_t>()) }
    }

    /// Accumulates one byte with the reflected IEEE CRC-32 polynomial.
    /// The state is not complemented.
    ///
    /// # Safety
    /// The caller must run on an AArch64 target with the CRC feature enabled.
    #[inline]
    #[target_feature(enable = "crc")]
    pub fn __crc32b(crc: u32, value: u8) -> u32 {
        let result;
        // SAFETY: the instruction uses only the given general registers.
        unsafe {
            crate::arch::asm!("crc32b {0:w}, {1:w}, {2:w}", lateout(reg) result, in(reg) crc, in(reg) value,
                             options(nomem, nostack));
        }
        result
    }

    /// Accumulates a doubleword, starting with its least significant byte, with the reflected IEEE CRC-32 polynomial.
    /// The state is not complemented.
    ///
    /// # Safety
    /// The caller must run on an AArch64 target with the CRC feature enabled.
    #[inline]
    #[target_feature(enable = "crc")]
    pub fn __crc32d(crc: u32, value: u64) -> u32 {
        let result;
        // SAFETY: the instruction uses only the given general registers.
        unsafe {
            crate::arch::asm!("crc32x {0:w}, {1:w}, {2:x}", lateout(reg) result, in(reg) crc, in(reg) value,
                             options(nomem, nostack));
        }
        result
    }

    /// Shifts word lanes left; N must be in 0..=31.
    #[rustc_legacy_const_generics(1)]
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vshlq_n_u32<const N: i32>(a: uint32x4_t) -> uint32x4_t {
        let result;
        // SAFETY: monomorphization checks the immediate for this operation.
        unsafe {
            crate::arch::asm!("shl {0:v}.4s, {1:v}.4s, #{2}", lateout(vreg) result, in(vreg) a, const N,
                             options(nomem, nostack));
        }
        result
    }

    /// Shifts word lanes right; N must be in 1..=32.
    #[rustc_legacy_const_generics(1)]
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vshrq_n_u32<const N: i32>(a: uint32x4_t) -> uint32x4_t {
        let result;
        // SAFETY: monomorphization checks the immediate for this operation.
        unsafe {
            crate::arch::asm!("ushr {0:v}.4s, {1:v}.4s, #{2}", lateout(vreg) result, in(vreg) a, const N,
                             options(nomem, nostack));
        }
        result
    }

    /// Shifts byte lanes right; N must be in 1..=8.
    #[rustc_legacy_const_generics(1)]
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vshrq_n_u8<const N: i32>(a: uint8x16_t) -> uint8x16_t {
        let result;
        // SAFETY: monomorphization checks the immediate for this operation.
        unsafe {
            crate::arch::asm!("ushr {0:v}.16b, {1:v}.16b, #{2}", lateout(vreg) result, in(vreg) a, const N,
                             options(nomem, nostack));
        }
        result
    }

    /// Shifts halfword lanes left; N must be in 0..=15.
    #[rustc_legacy_const_generics(1)]
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vshlq_n_u16<const N: i32>(a: uint16x8_t) -> uint16x8_t {
        let result;
        // SAFETY: monomorphization checks the immediate for this operation.
        unsafe {
            crate::arch::asm!("shl {0:v}.8h, {1:v}.8h, #{2}", lateout(vreg) result, in(vreg) a, const N,
                             options(nomem, nostack));
        }
        result
    }

    /// Shifts halfword lanes right; N must be in 1..=16.
    #[rustc_legacy_const_generics(1)]
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vshrq_n_u16<const N: i32>(a: uint16x8_t) -> uint16x8_t {
        let result;
        // SAFETY: monomorphization checks the immediate for this operation.
        unsafe {
            crate::arch::asm!("ushr {0:v}.8h, {1:v}.8h, #{2}", lateout(vreg) result, in(vreg) a, const N,
                             options(nomem, nostack));
        }
        result
    }

    /// Extracts sixteen bytes starting at N in the concatenated vectors.
    #[rustc_legacy_const_generics(2)]
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vextq_u8<const N: i32>(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        const { assert!(N >= 0 && N < 16); }
        let result;
        // SAFETY: the byte offset lies within the first vector.
        unsafe {
            crate::arch::asm!("ext {0:v}.16b, {1:v}.16b, {2:v}.16b, #{3}",
                             lateout(vreg) result, in(vreg) a, in(vreg) b, const N,
                             options(nomem, nostack));
        }
        result
    }

    /// Extracts four words starting at N in the concatenated vectors.
    #[rustc_legacy_const_generics(2)]
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vextq_u32<const N: i32>(a: uint32x4_t, b: uint32x4_t) -> uint32x4_t {
        const { assert!(N >= 0 && N < 4); }
        let result;
        // SAFETY: the byte offset lies within the first vector.
        unsafe {
            crate::arch::asm!("ext {0:v}.16b, {1:v}.16b, {2:v}.16b, #{3}", lateout(vreg) result, in(vreg) a, in(vreg) b, const N * 4,
                             options(nomem, nostack));
        }
        result
    }

    /// Interleaves the even and odd halfword lanes into separate vectors.
    #[inline]
    #[target_feature(enable = "neon")]
    pub fn vtrnq_s16(a: int16x8_t, b: int16x8_t) -> int16x8x2_t {
        let even;
        let odd;
        // SAFETY: the distinct outputs cannot overlap the two inputs,
        // which both instructions read.
        unsafe {
            crate::arch::asm!("trn1 {0:v}.8h, {2:v}.8h, {3:v}.8h",
                             "trn2 {1:v}.8h, {2:v}.8h, {3:v}.8h",
                             out(vreg) even, out(vreg) odd, in(vreg) a, in(vreg) b,
                             options(nomem, nostack));
        }
        int16x8x2_t(even, odd)
    }

    /// Reads 16 groups of four interleaved bytes and separates the channels.
    ///
    /// # Safety
    /// The pointer must provide 64 readable initialized bytes.
    #[inline]
    #[target_feature(enable = "neon")]
    pub unsafe fn vld4q_u8(pointer: *const u8) -> uint8x16x4_t {
        let a;
        let b;
        let c;
        let d;
        // SAFETY: the caller provides every byte that the instruction reads.
        unsafe {
            crate::arch::asm!("ld4 {{v0.16b, v1.16b, v2.16b, v3.16b}}, [{0}]", in(reg) pointer,
                             lateout("v0") a, lateout("v1") b, lateout("v2") c, lateout("v3") d,
                             options(nostack, readonly));
        }
        uint8x16x4_t(a, b, c, d)
    }

    /// Reads four groups of three interleaved words and separates the channels.
    ///
    /// # Safety
    /// The pointer must provide 48 readable initialized bytes.
    #[inline]
    #[target_feature(enable = "neon")]
    pub unsafe fn vld3q_u32(pointer: *const u32) -> uint32x4x3_t {
        let a;
        let b;
        let c;
        // SAFETY: the caller provides every byte that the instruction reads.
        unsafe {
            crate::arch::asm!("ld3 {{v0.4s, v1.4s, v2.4s}}, [{0}]", in(reg) pointer,
                             lateout("v0") a, lateout("v1") b, lateout("v2") c,
                             options(nostack, readonly));
        }
        uint32x4x3_t(a, b, c)
    }

    neon_tuple!(int16x8x2_t, int16x8_t, int16x8_t);
    neon_tuple!(int32x4x2_t, int32x4_t, int32x4_t);
    neon_tuple!(uint16x8x2_t, uint16x8_t, uint16x8_t);
    neon_tuple!(uint32x4x2_t, uint32x4_t, uint32x4_t);

    mod neon_arithmetic;
    mod neon_convert;
    mod neon_extended;
    mod neon_f32;
    mod neon_f64;
    mod neon_hash;
    mod neon_integer;
    mod neon_lanes;
    mod neon_memory;
    mod neon_multiply;
    mod neon_reductions;
    mod neon_reinterpret;
    mod neon_shift;
    mod neon_table;
    mod neon_variable;
    mod neon_widen;
    pub use self::neon_arithmetic::*;
    pub use self::neon_convert::*;
    pub use self::neon_extended::*;
    pub use self::neon_f32::*;
    pub use self::neon_f64::*;
    pub use self::neon_hash::*;
    pub use self::neon_integer::*;
    pub use self::neon_lanes::*;
    pub use self::neon_memory::*;
    pub use self::neon_multiply::*;
    pub use self::neon_reductions::*;
    pub use self::neon_reinterpret::*;
    pub use self::neon_shift::*;
    pub use self::neon_table::*;
    pub use self::neon_variable::*;
    pub use self::neon_widen::*;
}
