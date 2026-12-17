//! AArch64 lane manipulation, selections and bit casts.
use super::*;
use crate::arch::asm;

macro_rules! combine {
    ($name:ident, $half:ident, $full:ident) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(low: $half, high: $half) -> $full {
            let result;
            // SAFETY: the instruction uses only the given SIMD registers.
            unsafe {
                asm!("zip1 {0:v}.2d, {1:v}.2d, {2:v}.2d", lateout(vreg) result, in(vreg) low,
                     in(vreg) high, options(nomem, nostack));
            }
            result
        }
    };
}

macro_rules! half {
    ($name:ident, $full:ident, $half:ident, $instruction:literal) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(value: $full) -> $half {
            let result;
            // SAFETY: the instruction uses only the given SIMD registers.
            unsafe {
                asm!($instruction, lateout(vreg) result, in(vreg) value, options(nomem, nostack));
            }
            result
        }
    };
}

macro_rules! lane {
    ($name:ident, $input:ident, $scalar:ty) => {
        #[rustc_legacy_const_generics(1)]
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name<const LANE: i32>(value: $input) -> $scalar {
            value.0[LANE as usize]
        }
    };
}

macro_rules! broadcast {
    ($name:ident, $scalar:ident, $output:ident, $lanes:tt) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(value: $scalar) -> $output {
            neon_broadcast!(value, $scalar, $output, $lanes)
        }
    };
}

macro_rules! load {
    ($name:ident, $scalar:ty, $output:ident) => {
        /// Loads a vector's worth of consecutive lanes.
        ///
        /// # Safety
        /// The pointer must address enough initialized lanes for the vector.
        #[inline]
        #[target_feature(enable = "neon")]
        pub unsafe fn $name(pointer: *const $scalar) -> $output {
            // SAFETY: the vector and its lane array have identical storage.
            unsafe { crate::ptr::read_unaligned(pointer.cast::<$output>()) }
        }
    };
}

macro_rules! bit_select {
    ($name:ident, $mask:ident, $vector:ident, $shape:literal, $features:literal) => {
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name(mask: $mask, a: $vector, b: $vector) -> $vector {
            let result;
            // SAFETY: both vectors have identical storage and all bit
            // patterns are valid. The instruction updates only the mask.
            unsafe {
                let mask = crate::mem::transmute::<$mask, $vector>(mask);
                asm!(concat!("bsl {0:v}.", $shape, ", {1:v}.", $shape, ", {2:v}.", $shape),
                     inout(vreg) mask => result, in(vreg) a, in(vreg) b,
                     options(nomem, nostack));
            }
            result
        }
    };
}

macro_rules! permute_pair {
    ($name:ident, $vector:ident, $pair:ident, $shape:literal, $first:literal, $second:literal, $features:literal) => {
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name(a: $vector, b: $vector) -> $pair {
            let low;
            let high;
            // SAFETY: the distinct outputs cannot overlap the two inputs,
            // which both instructions read.
            unsafe {
                asm!(
                    concat!($first, " {0:v}.", $shape, ", {2:v}.", $shape, ", {3:v}.", $shape),
                    concat!($second, " {1:v}.", $shape, ", {2:v}.", $shape, ", {3:v}.", $shape),
                    out(vreg) low, out(vreg) high, in(vreg) a, in(vreg) b,
                    options(nomem, nostack)
                );
            }
            $pair(low, high)
        }
    };
}

macro_rules! vector_binary {
    ($vector:ident, $shape:literal, $features:literal; $($name:ident = $op:literal),+ $(,)?) => {
        $(
            #[inline]
            #[target_feature(enable = $features)]
            pub fn $name(a: $vector, b: $vector) -> $vector {
                let result;
                // SAFETY: the instruction reads both input registers before writing the result.
                unsafe {
                    asm!(concat!($op, " {0:v}.", $shape, ", {1:v}.", $shape, ", {2:v}.", $shape),
                         lateout(vreg) result, in(vreg) a, in(vreg) b, options(nomem, nostack));
                }
                result
            }
        )+
    };
}

macro_rules! vector_unary {
    ($vector:ident, $shape:literal, $features:literal; $($name:ident = $op:literal),+ $(,)?) => {
        vector_unary!($vector => $vector, $shape, $features; $($name = $op),+);
    };
    ($input:ident => $output:ident, $shape:literal, $features:literal; $($name:ident = $op:literal),+ $(,)?) => {
        $(
            #[inline]
            #[target_feature(enable = $features)]
            pub fn $name(value: $input) -> $output {
                let result;
                // SAFETY: the instruction uses only the given SIMD registers.
                unsafe {
                    asm!(concat!($op, " {0:v}.", $shape, ", {1:v}.", $shape),
                         lateout(vreg) result, in(vreg) value, options(nomem, nostack));
                }
                result
            }
        )+
    };
}

macro_rules! table_lookup {
    ($name:ident, $pair:ident, $instruction:literal $(, $register:literal, $index:tt)+) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(table: $pair, indices: uint8x16_t) -> uint8x16_t {
            let result;
            // SAFETY: the instruction reads the given consecutive registers
            // and returns zero for out-of-range indices.
            unsafe {
                asm!($instruction, lateout(vreg) result, in(vreg) indices,
                     $(in($register) table.$index,)+ options(nomem, nostack));
            }
            result
        }
    };
}

broadcast!(vdupq_n_s64, i64, int64x2_t, 2);
pub use self::vdupq_n_s64 as vmovq_n_s64;
pub use super::vdupq_n_s32 as vmovq_n_s32;
pub use super::vdupq_n_u8 as vmovq_n_u8;

#[inline]
#[target_feature(enable = "neon")]
pub fn vqtbl1q_s8(table: int8x16_t, indices: uint8x16_t) -> int8x16_t {
    vreinterpretq_s8_u8(vqtbl1q_u8(vreinterpretq_u8_s8(table), indices))
}

table_lookup!(
    vqtbl2q_u8,
    uint8x16x2_t,
    "tbl {0:v}.16b, {{v0.16b, v1.16b}}, {1:v}.16b",
    "v0",
    0,
    "v1",
    1
);
table_lookup!(
    vqtbl3q_u8,
    uint8x16x3_t,
    "tbl {0:v}.16b, {{v0.16b, v1.16b, v2.16b}}, {1:v}.16b",
    "v0",
    0,
    "v1",
    1,
    "v2",
    2
);
table_lookup!(
    vqtbl4q_u8,
    uint8x16x4_t,
    "tbl {0:v}.16b, {{v0.16b, v1.16b, v2.16b, v3.16b}}, {1:v}.16b",
    "v0",
    0,
    "v1",
    1,
    "v2",
    2,
    "v3",
    3
);

/// Extracts eight lanes from the concatenation of `a` and `b`.
#[rustc_legacy_const_generics(2)]
#[inline]
#[target_feature(enable = "neon")]
pub fn vextq_u16<const N: i32>(a: uint16x8_t, b: uint16x8_t) -> uint16x8_t {
    const { assert!(N >= 0 && N < 8); }
    let result;
    // SAFETY: the byte offset lies within the first vector.
    unsafe {
        crate::arch::asm!("ext {0:v}.16b, {1:v}.16b, {2:v}.16b, #{3}", lateout(vreg) result, in(vreg) a, in(vreg) b, const N * 2,
                         options(nomem, nostack));
    }
    result
}

/// Shifts each lane right before truncating it to a word.
#[rustc_legacy_const_generics(1)]
#[inline]
#[target_feature(enable = "neon")]
pub fn vshrn_n_u64<const N: i32>(a: uint64x2_t) -> uint32x2_t {
    let result;
    // SAFETY: monomorphization checks the immediate for this operation.
    unsafe {
        crate::arch::asm!("shrn {0:v}.2s, {1:v}.2d, #{2}", lateout(vreg) result, in(vreg) a, const N,
                         options(nomem, nostack));
    }
    result
}

permute_pair!(vuzpq_s16, int16x8_t, int16x8x2_t, "8h", "uzp1", "uzp2", "neon");
permute_pair!(vuzpq_s32, int32x4_t, int32x4x2_t, "4s", "uzp1", "uzp2", "neon");
permute_pair!(vuzpq_s8, int8x16_t, int8x16x2_t, "16b", "uzp1", "uzp2", "neon");
permute_pair!(vuzpq_u16, uint16x8_t, uint16x8x2_t, "8h", "uzp1", "uzp2", "neon");
permute_pair!(vuzpq_u32, uint32x4_t, uint32x4x2_t, "4s", "uzp1", "uzp2", "neon");
permute_pair!(vuzpq_u8, uint8x16_t, uint8x16x2_t, "16b", "uzp1", "uzp2", "neon");
bit_select!(vbslq_f64, uint64x2_t, float64x2_t, "16b", "neon");
bit_select!(vbslq_u16, uint16x8_t, uint16x8_t, "16b", "neon");
bit_select!(vbslq_u32, uint32x4_t, uint32x4_t, "16b", "neon");
bit_select!(vbslq_u64, uint64x2_t, uint64x2_t, "16b", "neon");
combine!(vcombine_s16, int16x4_t, int16x8_t);
combine!(vcombine_s8, int8x8_t, int8x16_t);
combine!(vcombine_u16, uint16x4_t, uint16x8_t);
combine!(vcombine_u32, uint32x2_t, uint32x4_t);
combine!(vcombine_u8, uint8x8_t, uint8x16_t);
half!(vget_high_s16, int16x8_t, int16x4_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_high_s32, int32x4_t, int32x2_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_high_s8, int8x16_t, int8x8_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_high_u16, uint16x8_t, uint16x4_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_high_u32, uint32x4_t, uint32x2_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_high_u64, uint64x2_t, uint64x1_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_high_u8, uint8x16_t, uint8x8_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_low_s16, int16x8_t, int16x4_t, "fmov {0:d}, {1:d}");
half!(vget_low_s32, int32x4_t, int32x2_t, "fmov {0:d}, {1:d}");
half!(vget_low_s8, int8x16_t, int8x8_t, "fmov {0:d}, {1:d}");
half!(vget_low_u16, uint16x8_t, uint16x4_t, "fmov {0:d}, {1:d}");
half!(vget_low_u32, uint32x4_t, uint32x2_t, "fmov {0:d}, {1:d}");
half!(vget_low_u64, uint64x2_t, uint64x1_t, "fmov {0:d}, {1:d}");
lane!(vgetq_lane_f64, float64x2_t, f64);
lane!(vget_lane_s16, int16x4_t, i16);
lane!(vget_lane_u16, uint16x4_t, u16);
lane!(vgetq_lane_s64, int64x2_t, i64);
lane!(vgetq_lane_s8, int8x16_t, i8);
lane!(vgetq_lane_u16, uint16x8_t, u16);
lane!(vgetq_lane_u8, uint8x16_t, u8);
load!(vld1q_s16, i16, int16x8_t);
load!(vld1q_s8, i8, int8x16_t);
broadcast!(vdup_n_s16, i16, int16x4_t, 4);
broadcast!(vdup_n_u16, u16, uint16x4_t, 4);
pub use self::vdup_n_s16 as vmov_n_s16;
pub use self::vdup_n_u16 as vmov_n_u16;
broadcast!(vdupq_n_s16, i16, int16x8_t, 8);
pub use self::vdupq_n_s16 as vmovq_n_s16;
broadcast!(vmovq_n_s8, i8, int8x16_t, 16);
broadcast!(vmovq_n_u16, u16, uint16x8_t, 8);
broadcast!(vmovq_n_u32, u32, uint32x4_t, 4);
broadcast!(vmovq_n_u64, u64, uint64x2_t, 2);
permute_pair!(vtrnq_u16, uint16x8_t, uint16x8x2_t, "8h", "trn1", "trn2", "neon");
permute_pair!(vtrnq_u32, uint32x4_t, uint32x4x2_t, "4s", "trn1", "trn2", "neon");
permute_pair!(vzip_u8, uint8x8_t, uint8x8x2_t, "8b", "zip1", "zip2", "neon");

neon_reinterpret!(vreinterpretq_f32_s32, int32x4_t, float32x4_t);
neon_reinterpret!(vreinterpretq_f64_s64, int64x2_t, float64x2_t);
neon_reinterpret!(vreinterpretq_f64_u32, uint32x4_t, float64x2_t);
neon_reinterpret!(vreinterpretq_f64_u64, uint64x2_t, float64x2_t);
neon_reinterpret!(vreinterpretq_s16_u16, uint16x8_t, int16x8_t);
neon_reinterpret!(vreinterpretq_s32_s64, int64x2_t, int32x4_t);
neon_reinterpret!(vreinterpretq_s64_u64, uint64x2_t, int64x2_t);
neon_reinterpret!(vreinterpretq_s8_s16, int16x8_t, int8x16_t);
neon_reinterpret!(vreinterpretq_u16_s16, int16x8_t, uint16x8_t);
neon_reinterpret!(vreinterpretq_u16_s32, int32x4_t, uint16x8_t);
neon_reinterpret!(vreinterpretq_u32_f64, float64x2_t, uint32x4_t);
neon_reinterpret!(vreinterpretq_u32_s32, int32x4_t, uint32x4_t);
neon_reinterpret!(vreinterpretq_u64_f64, float64x2_t, uint64x2_t);
neon_reinterpret!(vreinterpretq_u8_s8, int8x16_t, uint8x16_t);

neon_reinterpret!(vreinterpretq_s64_s32, int32x4_t, int64x2_t);
permute_pair!(vtrnq_s32, int32x4_t, int32x4x2_t, "4s", "trn1", "trn2", "neon");

#[inline]
#[target_feature(enable = "neon")]
pub fn vcreate_s16(bits: u64) -> int16x4_t {
    // SAFETY: the vector occupies exactly 64 bits and accepts any bit pattern.
    unsafe { crate::mem::transmute(bits) }
}

macro_rules! load_pair {
    ($name:ident, $element:ty, $pair:ident, $load:ident, $lanes:literal) => {
        /// Loads two consecutive vectors.
        ///
        /// # Safety
        /// The pointer must address two vectors' worth of initialized elements.
        #[inline]
        #[target_feature(enable = "neon")]
        pub unsafe fn $name(pointer: *const $element) -> $pair {
            // SAFETY: both loads are within the caller's readable range.
            unsafe { $pair($load(pointer), $load(pointer.add($lanes))) }
        }
    };
}

load_pair!(vld1q_s16_x2, i16, int16x8x2_t, vld1q_s16, 8);
load_pair!(vld1q_s32_x2, i32, int32x4x2_t, vld1q_s32, 4);

/// Stores eight consecutive halfwords.
///
/// # Safety
/// The pointer must address eight writable halfwords.
#[inline]
#[target_feature(enable = "neon")]
pub unsafe fn vst1q_s16(pointer: *mut i16, value: int16x8_t) {
    // SAFETY: the caller supplies space for the complete vector.
    unsafe { crate::ptr::write_unaligned(pointer.cast::<int16x8_t>(), value) }
}

/// Stores two consecutive halfword vectors.
///
/// # Safety
/// The pointer must address sixteen writable halfwords.
#[inline]
#[target_feature(enable = "neon")]
pub unsafe fn vst1q_s16_x2(pointer: *mut i16, value: int16x8x2_t) {
    // SAFETY: both stores are within the caller's writable range.
    unsafe {
        vst1q_s16(pointer, value.0);
        vst1q_s16(pointer.add(8), value.1);
    }
}

macro_rules! store_interleaved {
    ($name:ident, $input:ty, $instruction:literal $(, $register:literal, $channel:tt)+) => {
        /// Stores lanes with the supplied channels interleaved in memory.
        ///
        /// # Safety
        /// The pointer must address sixteen writable bytes per channel.
        #[inline]
        #[target_feature(enable = "neon")]
        pub unsafe fn $name(pointer: *mut u8, value: $input) {
            // SAFETY: the caller provides the writable range, and the
            // instruction reads its channels from the given consecutive registers.
            unsafe {
                asm!($instruction, in(reg) pointer, $(in($register) value.$channel,)+
                     options(nostack, preserves_flags));
            }
        }
    };
}

store_interleaved!(vst3q_u8, uint8x16x3_t,
    "st3 {{v0.16b, v1.16b, v2.16b}}, [{0}]", "v0", 0, "v1", 1, "v2", 2);
store_interleaved!(vst4q_u8, uint8x16x4_t,
    "st4 {{v0.16b, v1.16b, v2.16b, v3.16b}}, [{0}]", "v0", 0, "v1", 1, "v2", 2, "v3", 3);

macro_rules! set_lane {
    ($name:ident, $vector:ident, $scalar:ident) => {
        #[rustc_legacy_const_generics(2)]
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name<const LANE: i32>(value: $scalar, dest: $vector) -> $vector {
            neon_insert!(dest, LANE, value, $scalar)
        }
    };
}

macro_rules! duplicate_lane {
    ($name:ident, $feature:literal, $dest:ident, $source:ident, 1) => {
        #[rustc_legacy_const_generics(1)]
        #[inline]
        #[target_feature(enable = $feature)]
        pub fn $name<const LANE: i32>(value: $source) -> $dest {
            $dest([value.0[LANE as usize]])
        }
    };
    ($name:ident, $feature:literal, $dest:ident, $source:ident, $lanes:tt, $size:tt) => {
        #[rustc_legacy_const_generics(1)]
        #[inline]
        #[target_feature(enable = $feature)]
        pub fn $name<const LANE: i32>(value: $source) -> $dest {
            let result;
            // SAFETY: the compiler checks the lane's number.
            unsafe {
                asm!(concat!("dup {0:v}.", neon_lanes!($dest), ", {1:v}.", neon_lane!($size), "[{2}]"),
                     lateout(vreg) result, in(vreg) value, const LANE, options(nomem, nostack));
            }
            result
        }
    };
}

macro_rules! copy_lane {
    ($name:ident, $dest:ident, $source:ident, $size:tt) => {
        #[rustc_legacy_const_generics(1, 3)]
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name<const DEST: i32, const SOURCE: i32>(
            mut dest: $dest,
            source: $source,
        ) -> $dest {
            // SAFETY: the compiler checks the lanes' numbers.
            unsafe {
                asm!(concat!("ins {0:v}.", neon_lane!($size), "[{2}], {1:v}.", neon_lane!($size), "[{3}]"),
                     inout(vreg) dest, in(vreg) source, const DEST, const SOURCE,
                     options(nomem, nostack));
            }
            dest
        }
    };
}

macro_rules! extract {
    ($name:ident, $feature:literal, $vector:ident, 1 $(, $qualifier:ident)?) => {
        #[rustc_legacy_const_generics(2)]
        #[inline]
        #[target_feature(enable = $feature)]
        pub $($qualifier)? fn $name<const START: i32>(a: $vector, _: $vector) -> $vector {
            const { assert!(START == 0); }
            a
        }
    };
    ($name:ident, $feature:literal, $vector:ident, $lanes:tt, $size:tt, $bytes:literal) => {
        #[rustc_legacy_const_generics(2)]
        #[inline]
        #[target_feature(enable = $feature)]
        pub fn $name<const START: i32>(a: $vector, b: $vector) -> $vector {
            const { assert!(START >= 0 && START < $lanes); }
            let result;
            // SAFETY: the first byte lies within the first vector.
            unsafe {
                asm!(concat!("ext {0:v}.", $bytes, ", {1:v}.", $bytes, ", {2:v}.", $bytes, ", #{3}"),
                     lateout(vreg) result, in(vreg) a, in(vreg) b, const START * $size,
                     options(nomem, nostack));
            }
            result
        }
    };
}

macro_rules! from_bits {
    ($name:ident, $feature:literal, $vector:ident) => {
        #[inline]
        #[target_feature(enable = $feature)]
        pub fn $name(bits: u64) -> $vector {
            // SAFETY: each vector occupies exactly 64 bits and accepts any bit pattern.
            unsafe { crate::mem::transmute(bits) }
        }
    };
}


lane!(vget_lane_f64, float64x1_t, f64);
lane!(vget_lane_p16, poly16x4_t, u16);
lane!(vget_lane_p64, poly64x1_t, u64);
lane!(vget_lane_p8, poly8x8_t, u8);
lane!(vget_lane_s32, int32x2_t, i32);
lane!(vget_lane_s64, int64x1_t, i64);
lane!(vget_lane_s8, int8x8_t, i8);
lane!(vget_lane_u8, uint8x8_t, u8);

lane!(vgetq_lane_p16, poly16x8_t, u16);
lane!(vgetq_lane_p64, poly64x2_t, u64);
lane!(vgetq_lane_p8, poly8x16_t, u8);
lane!(vgetq_lane_s16, int16x8_t, i16);
lane!(vgetq_lane_s32, int32x4_t, i32);

set_lane!(vset_lane_f32, float32x2_t, f32);
set_lane!(vset_lane_f64, float64x1_t, f64);
set_lane!(vset_lane_p16, poly16x4_t, u16);
set_lane!(vset_lane_p64, poly64x1_t, u64);
set_lane!(vset_lane_p8, poly8x8_t, u8);
set_lane!(vset_lane_s16, int16x4_t, i16);
set_lane!(vset_lane_s32, int32x2_t, i32);
set_lane!(vset_lane_s64, int64x1_t, i64);
set_lane!(vset_lane_s8, int8x8_t, i8);
set_lane!(vset_lane_u16, uint16x4_t, u16);
set_lane!(vset_lane_u32, uint32x2_t, u32);
set_lane!(vset_lane_u64, uint64x1_t, u64);
set_lane!(vset_lane_u8, uint8x8_t, u8);

set_lane!(vsetq_lane_f64, float64x2_t, f64);
set_lane!(vsetq_lane_p16, poly16x8_t, u16);
set_lane!(vsetq_lane_p64, poly64x2_t, u64);
set_lane!(vsetq_lane_p8, poly8x16_t, u8);
set_lane!(vsetq_lane_s16, int16x8_t, i16);
set_lane!(vsetq_lane_s32, int32x4_t, i32);
set_lane!(vsetq_lane_s64, int64x2_t, i64);
set_lane!(vsetq_lane_s8, int8x16_t, i8);
set_lane!(vsetq_lane_u16, uint16x8_t, u16);

duplicate_lane!(vdup_lane_f16, "neon,fp16", float16x4_t, float16x4_t, 4, 2);
duplicate_lane!(vdup_lane_f32, "neon", float32x2_t, float32x2_t, 2, 4);
duplicate_lane!(vdup_lane_f64, "neon", float64x1_t, float64x1_t, 1);
duplicate_lane!(vdup_lane_p16, "neon", poly16x4_t, poly16x4_t, 4, 2);
duplicate_lane!(vdup_lane_p64, "neon", poly64x1_t, poly64x1_t, 1);
duplicate_lane!(vdup_lane_p8, "neon", poly8x8_t, poly8x8_t, 8, 1);
duplicate_lane!(vdup_lane_s16, "neon", int16x4_t, int16x4_t, 4, 2);
duplicate_lane!(vdup_lane_s32, "neon", int32x2_t, int32x2_t, 2, 4);
duplicate_lane!(vdup_lane_s64, "neon", int64x1_t, int64x1_t, 1);
duplicate_lane!(vdup_lane_s8, "neon", int8x8_t, int8x8_t, 8, 1);
duplicate_lane!(vdup_lane_u16, "neon", uint16x4_t, uint16x4_t, 4, 2);
duplicate_lane!(vdup_lane_u32, "neon", uint32x2_t, uint32x2_t, 2, 4);
duplicate_lane!(vdup_lane_u64, "neon", uint64x1_t, uint64x1_t, 1);
duplicate_lane!(vdup_lane_u8, "neon", uint8x8_t, uint8x8_t, 8, 1);

duplicate_lane!(vdup_laneq_f16, "neon,fp16", float16x4_t, float16x8_t, 4, 2);
duplicate_lane!(vdup_laneq_f32, "neon", float32x2_t, float32x4_t, 2, 4);
duplicate_lane!(vdup_laneq_f64, "neon", float64x1_t, float64x2_t, 1);
duplicate_lane!(vdup_laneq_p16, "neon", poly16x4_t, poly16x8_t, 4, 2);
duplicate_lane!(vdup_laneq_p64, "neon", poly64x1_t, poly64x2_t, 1);
duplicate_lane!(vdup_laneq_p8, "neon", poly8x8_t, poly8x16_t, 8, 1);
duplicate_lane!(vdup_laneq_s16, "neon", int16x4_t, int16x8_t, 4, 2);
duplicate_lane!(vdup_laneq_s32, "neon", int32x2_t, int32x4_t, 2, 4);
duplicate_lane!(vdup_laneq_s64, "neon", int64x1_t, int64x2_t, 1);
duplicate_lane!(vdup_laneq_s8, "neon", int8x8_t, int8x16_t, 8, 1);
duplicate_lane!(vdup_laneq_u16, "neon", uint16x4_t, uint16x8_t, 4, 2);
duplicate_lane!(vdup_laneq_u32, "neon", uint32x2_t, uint32x4_t, 2, 4);
duplicate_lane!(vdup_laneq_u64, "neon", uint64x1_t, uint64x2_t, 1);
duplicate_lane!(vdup_laneq_u8, "neon", uint8x8_t, uint8x16_t, 8, 1);

duplicate_lane!(vdupq_lane_f16, "neon,fp16", float16x8_t, float16x4_t, 8, 2);
duplicate_lane!(vdupq_lane_f64, "neon", float64x2_t, float64x1_t, 2, 8);
duplicate_lane!(vdupq_lane_p16, "neon", poly16x8_t, poly16x4_t, 8, 2);
duplicate_lane!(vdupq_lane_p64, "neon", poly64x2_t, poly64x1_t, 2, 8);
duplicate_lane!(vdupq_lane_p8, "neon", poly8x16_t, poly8x8_t, 16, 1);
duplicate_lane!(vdupq_lane_s16, "neon", int16x8_t, int16x4_t, 8, 2);
duplicate_lane!(vdupq_lane_s32, "neon", int32x4_t, int32x2_t, 4, 4);
duplicate_lane!(vdupq_lane_s64, "neon", int64x2_t, int64x1_t, 2, 8);
duplicate_lane!(vdupq_lane_s8, "neon", int8x16_t, int8x8_t, 16, 1);
duplicate_lane!(vdupq_lane_u16, "neon", uint16x8_t, uint16x4_t, 8, 2);
duplicate_lane!(vdupq_lane_u32, "neon", uint32x4_t, uint32x2_t, 4, 4);
duplicate_lane!(vdupq_lane_u64, "neon", uint64x2_t, uint64x1_t, 2, 8);
duplicate_lane!(vdupq_lane_u8, "neon", uint8x16_t, uint8x8_t, 16, 1);

duplicate_lane!(vdupq_laneq_f16, "neon,fp16", float16x8_t, float16x8_t, 8, 2);
duplicate_lane!(vdupq_laneq_f64, "neon", float64x2_t, float64x2_t, 2, 8);
duplicate_lane!(vdupq_laneq_p16, "neon", poly16x8_t, poly16x8_t, 8, 2);
duplicate_lane!(vdupq_laneq_p64, "neon", poly64x2_t, poly64x2_t, 2, 8);
duplicate_lane!(vdupq_laneq_p8, "neon", poly8x16_t, poly8x16_t, 16, 1);
duplicate_lane!(vdupq_laneq_s16, "neon", int16x8_t, int16x8_t, 8, 2);
duplicate_lane!(vdupq_laneq_s32, "neon", int32x4_t, int32x4_t, 4, 4);
duplicate_lane!(vdupq_laneq_s64, "neon", int64x2_t, int64x2_t, 2, 8);
duplicate_lane!(vdupq_laneq_s8, "neon", int8x16_t, int8x16_t, 16, 1);
duplicate_lane!(vdupq_laneq_u16, "neon", uint16x8_t, uint16x8_t, 8, 2);
duplicate_lane!(vdupq_laneq_u32, "neon", uint32x4_t, uint32x4_t, 4, 4);
duplicate_lane!(vdupq_laneq_u64, "neon", uint64x2_t, uint64x2_t, 2, 8);
duplicate_lane!(vdupq_laneq_u8, "neon", uint8x16_t, uint8x16_t, 16, 1);

copy_lane!(vcopy_lane_f32, float32x2_t, float32x2_t, 4);
copy_lane!(vcopy_lane_f64, float64x1_t, float64x1_t, 8);
copy_lane!(vcopy_lane_p16, poly16x4_t, poly16x4_t, 2);
copy_lane!(vcopy_lane_p64, poly64x1_t, poly64x1_t, 8);
copy_lane!(vcopy_lane_p8, poly8x8_t, poly8x8_t, 1);
copy_lane!(vcopy_lane_s16, int16x4_t, int16x4_t, 2);
copy_lane!(vcopy_lane_s32, int32x2_t, int32x2_t, 4);
copy_lane!(vcopy_lane_s64, int64x1_t, int64x1_t, 8);
copy_lane!(vcopy_lane_s8, int8x8_t, int8x8_t, 1);
copy_lane!(vcopy_lane_u16, uint16x4_t, uint16x4_t, 2);
copy_lane!(vcopy_lane_u32, uint32x2_t, uint32x2_t, 4);
copy_lane!(vcopy_lane_u64, uint64x1_t, uint64x1_t, 8);
copy_lane!(vcopy_lane_u8, uint8x8_t, uint8x8_t, 1);

copy_lane!(vcopy_laneq_f32, float32x2_t, float32x4_t, 4);
copy_lane!(vcopy_laneq_f64, float64x1_t, float64x2_t, 8);
copy_lane!(vcopy_laneq_p16, poly16x4_t, poly16x8_t, 2);
copy_lane!(vcopy_laneq_p64, poly64x1_t, poly64x2_t, 8);
copy_lane!(vcopy_laneq_p8, poly8x8_t, poly8x16_t, 1);
copy_lane!(vcopy_laneq_s16, int16x4_t, int16x8_t, 2);
copy_lane!(vcopy_laneq_s32, int32x2_t, int32x4_t, 4);
copy_lane!(vcopy_laneq_s64, int64x1_t, int64x2_t, 8);
copy_lane!(vcopy_laneq_s8, int8x8_t, int8x16_t, 1);
copy_lane!(vcopy_laneq_u16, uint16x4_t, uint16x8_t, 2);
copy_lane!(vcopy_laneq_u32, uint32x2_t, uint32x4_t, 4);
copy_lane!(vcopy_laneq_u64, uint64x1_t, uint64x2_t, 8);
copy_lane!(vcopy_laneq_u8, uint8x8_t, uint8x16_t, 1);

copy_lane!(vcopyq_lane_f32, float32x4_t, float32x2_t, 4);
copy_lane!(vcopyq_lane_f64, float64x2_t, float64x1_t, 8);
copy_lane!(vcopyq_lane_p16, poly16x8_t, poly16x4_t, 2);
copy_lane!(vcopyq_lane_p64, poly64x2_t, poly64x1_t, 8);
copy_lane!(vcopyq_lane_p8, poly8x16_t, poly8x8_t, 1);
copy_lane!(vcopyq_lane_s16, int16x8_t, int16x4_t, 2);
copy_lane!(vcopyq_lane_s32, int32x4_t, int32x2_t, 4);
copy_lane!(vcopyq_lane_s64, int64x2_t, int64x1_t, 8);
copy_lane!(vcopyq_lane_s8, int8x16_t, int8x8_t, 1);
copy_lane!(vcopyq_lane_u16, uint16x8_t, uint16x4_t, 2);
copy_lane!(vcopyq_lane_u32, uint32x4_t, uint32x2_t, 4);
copy_lane!(vcopyq_lane_u64, uint64x2_t, uint64x1_t, 8);
copy_lane!(vcopyq_lane_u8, uint8x16_t, uint8x8_t, 1);

copy_lane!(vcopyq_laneq_f32, float32x4_t, float32x4_t, 4);
copy_lane!(vcopyq_laneq_f64, float64x2_t, float64x2_t, 8);
copy_lane!(vcopyq_laneq_p16, poly16x8_t, poly16x8_t, 2);
copy_lane!(vcopyq_laneq_p64, poly64x2_t, poly64x2_t, 8);
copy_lane!(vcopyq_laneq_p8, poly8x16_t, poly8x16_t, 1);
copy_lane!(vcopyq_laneq_s16, int16x8_t, int16x8_t, 2);
copy_lane!(vcopyq_laneq_s32, int32x4_t, int32x4_t, 4);
copy_lane!(vcopyq_laneq_s64, int64x2_t, int64x2_t, 8);
copy_lane!(vcopyq_laneq_s8, int8x16_t, int8x16_t, 1);
copy_lane!(vcopyq_laneq_u16, uint16x8_t, uint16x8_t, 2);
copy_lane!(vcopyq_laneq_u32, uint32x4_t, uint32x4_t, 4);
copy_lane!(vcopyq_laneq_u64, uint64x2_t, uint64x2_t, 8);
copy_lane!(vcopyq_laneq_u8, uint8x16_t, uint8x16_t, 1);

extract!(vext_f16, "neon,fp16", float16x4_t, 4, 2, "8b");
extract!(vext_f32, "neon", float32x2_t, 2, 4, "8b");
extract!(vext_f64, "neon", float64x1_t, 1);
extract!(vext_p16, "neon", poly16x4_t, 4, 2, "8b");
extract!(vext_p64, "neon", poly64x1_t, 1);
extract!(vext_p8, "neon", poly8x8_t, 8, 1, "8b");
extract!(vext_s16, "neon", int16x4_t, 4, 2, "8b");
extract!(vext_s32, "neon", int32x2_t, 2, 4, "8b");
extract!(vext_s64, "neon", int64x1_t, 1, unsafe);
extract!(vext_s8, "neon", int8x8_t, 8, 1, "8b");
extract!(vext_u16, "neon", uint16x4_t, 4, 2, "8b");
extract!(vext_u32, "neon", uint32x2_t, 2, 4, "8b");
extract!(vext_u64, "neon", uint64x1_t, 1, unsafe);
extract!(vext_u8, "neon", uint8x8_t, 8, 1, "8b");

extract!(vextq_f16, "neon,fp16", float16x8_t, 8, 2, "16b");
extract!(vextq_f64, "neon", float64x2_t, 2, 8, "16b");
extract!(vextq_p16, "neon", poly16x8_t, 8, 2, "16b");
extract!(vextq_p64, "neon", poly64x2_t, 2, 8, "16b");
extract!(vextq_p8, "neon", poly8x16_t, 16, 1, "16b");
extract!(vextq_s16, "neon", int16x8_t, 8, 2, "16b");
extract!(vextq_s32, "neon", int32x4_t, 4, 4, "16b");
extract!(vextq_s64, "neon", int64x2_t, 2, 8, "16b");
extract!(vextq_s8, "neon", int8x16_t, 16, 1, "16b");

from_bits!(vcreate_f16, "neon,fp16", float16x4_t);
from_bits!(vcreate_f32, "neon", float32x2_t);
from_bits!(vcreate_f64, "neon", float64x1_t);
from_bits!(vcreate_p16, "neon", poly16x4_t);
from_bits!(vcreate_p64, "neon", poly64x1_t);
from_bits!(vcreate_p8, "neon", poly8x8_t);
from_bits!(vcreate_s32, "neon", int32x2_t);
from_bits!(vcreate_s64, "neon", int64x1_t);
from_bits!(vcreate_s8, "neon", int8x8_t);
from_bits!(vcreate_u16, "neon", uint16x4_t);
from_bits!(vcreate_u32, "neon", uint32x2_t);
from_bits!(vcreate_u8, "neon", uint8x8_t);

broadcast!(vdup_n_f32, f32, float32x2_t, 2);
broadcast!(vdup_n_f64, f64, float64x1_t, 1);
broadcast!(vdup_n_p16, u16, poly16x4_t, 4);
broadcast!(vdup_n_p64, u64, poly64x1_t, 1);
broadcast!(vdup_n_p8, u8, poly8x8_t, 8);
broadcast!(vdup_n_s64, i64, int64x1_t, 1);
broadcast!(vdup_n_s8, i8, int8x8_t, 8);
broadcast!(vdup_n_u32, u32, uint32x2_t, 2);
broadcast!(vdup_n_u64, u64, uint64x1_t, 1);

broadcast!(vdupq_n_p16, u16, poly16x8_t, 8);
broadcast!(vdupq_n_p64, u64, poly64x2_t, 2);
broadcast!(vdupq_n_p8, u8, poly8x16_t, 16);

pub use self::vdup_n_f32 as vmov_n_f32;
pub use self::vdup_n_f64 as vmov_n_f64;
pub use self::vdup_n_p16 as vmov_n_p16;
pub use self::vdup_n_p64 as vmov_n_p64;
pub use self::vdup_n_p8 as vmov_n_p8;
pub use super::vdup_n_s32 as vmov_n_s32;
pub use self::vdup_n_s64 as vmov_n_s64;
pub use self::vdup_n_s8 as vmov_n_s8;
pub use self::vdup_n_u64 as vmov_n_u64;
pub use super::vdup_n_u8 as vmov_n_u8;

pub use self::vdupq_n_p16 as vmovq_n_p16;
pub use self::vdupq_n_p64 as vmovq_n_p64;
pub use self::vdupq_n_p8 as vmovq_n_p8;

// Lane permutations and bit operations on the remaining vector shapes.
vector_unary!(float16x4_t, "4h", "neon,fp16";
    vrev64_f16 = "rev64",
);
vector_unary!(float16x8_t, "8h", "neon,fp16";
    vrev64q_f16 = "rev64",
);
vector_unary!(float32x2_t, "2s", "neon";
    vrev64_f32 = "rev64",
);
vector_unary!(int16x4_t, "4h", "neon";
    vcls_s16 = "cls",
    vclz_s16 = "clz",
    vrev32_s16 = "rev32",
    vrev64_s16 = "rev64",
);
vector_unary!(int16x4_t, "8b", "neon";
    vmvn_s16 = "mvn",
);
vector_unary!(int16x8_t, "16b", "neon";
    vmvnq_s16 = "mvn",
);
vector_unary!(int16x8_t, "8h", "neon";
    vclsq_s16 = "cls",
    vclzq_s16 = "clz",
    vrev32q_s16 = "rev32",
    vrev64q_s16 = "rev64",
);
vector_unary!(int32x2_t, "2s", "neon";
    vcls_s32 = "cls",
    vclz_s32 = "clz",
    vrev64_s32 = "rev64",
);
vector_unary!(int32x2_t, "8b", "neon";
    vmvn_s32 = "mvn",
);
vector_unary!(int32x4_t, "16b", "neon";
    vmvnq_s32 = "mvn",
);
vector_unary!(int32x4_t, "4s", "neon";
    vclsq_s32 = "cls",
    vclzq_s32 = "clz",
    vrev64q_s32 = "rev64",
);
vector_unary!(int8x16_t, "16b", "neon";
    vclsq_s8 = "cls",
    vclzq_s8 = "clz",
    vcntq_s8 = "cnt",
    vmvnq_s8 = "mvn",
    vrbitq_s8 = "rbit",
    vrev16q_s8 = "rev16",
    vrev32q_s8 = "rev32",
    vrev64q_s8 = "rev64",
);
vector_unary!(int8x8_t, "8b", "neon";
    vcls_s8 = "cls",
    vclz_s8 = "clz",
    vcnt_s8 = "cnt",
    vmvn_s8 = "mvn",
    vrbit_s8 = "rbit",
    vrev16_s8 = "rev16",
    vrev32_s8 = "rev32",
    vrev64_s8 = "rev64",
);
vector_unary!(poly16x4_t, "4h", "neon";
    vrev32_p16 = "rev32",
    vrev64_p16 = "rev64",
);
vector_unary!(poly16x8_t, "8h", "neon";
    vrev32q_p16 = "rev32",
    vrev64q_p16 = "rev64",
);
vector_unary!(poly8x16_t, "16b", "neon";
    vcntq_p8 = "cnt",
    vmvnq_p8 = "mvn",
    vrbitq_p8 = "rbit",
    vrev16q_p8 = "rev16",
    vrev32q_p8 = "rev32",
    vrev64q_p8 = "rev64",
);
vector_unary!(poly8x8_t, "8b", "neon";
    vcnt_p8 = "cnt",
    vmvn_p8 = "mvn",
    vrbit_p8 = "rbit",
    vrev16_p8 = "rev16",
    vrev32_p8 = "rev32",
    vrev64_p8 = "rev64",
);
vector_unary!(uint16x4_t, "4h", "neon";
    vclz_u16 = "clz",
    vrev32_u16 = "rev32",
    vrev64_u16 = "rev64",
);
vector_unary!(uint16x4_t, "8b", "neon";
    vmvn_u16 = "mvn",
);
vector_unary!(uint16x8_t, "16b", "neon";
    vmvnq_u16 = "mvn",
);
vector_unary!(uint16x8_t, "8h", "neon";
    vclzq_u16 = "clz",
);
vector_unary!(uint32x2_t, "2s", "neon";
    vclz_u32 = "clz",
    vrev64_u32 = "rev64",
);
vector_unary!(uint32x2_t, "8b", "neon";
    vmvn_u32 = "mvn",
);
vector_unary!(uint32x4_t, "4s", "neon";
    vclzq_u32 = "clz",
);
vector_unary!(uint8x16_t, "16b", "neon";
    vclzq_u8 = "clz",
    vcntq_u8 = "cnt",
    vrbitq_u8 = "rbit",
);
vector_unary!(uint8x8_t, "8b", "neon";
    vclz_u8 = "clz",
    vcnt_u8 = "cnt",
    vmvn_u8 = "mvn",
    vrbit_u8 = "rbit",
    vrev16_u8 = "rev16",
    vrev32_u8 = "rev32",
    vrev64_u8 = "rev64",
);
vector_unary!(uint8x8_t => int8x8_t, "8b", "neon"; vcls_u8 = "cls");
vector_unary!(uint8x16_t => int8x16_t, "16b", "neon"; vclsq_u8 = "cls");
vector_unary!(uint16x4_t => int16x4_t, "4h", "neon"; vcls_u16 = "cls");
vector_unary!(uint16x8_t => int16x8_t, "8h", "neon"; vclsq_u16 = "cls");
vector_unary!(uint32x2_t => int32x2_t, "2s", "neon"; vcls_u32 = "cls");
vector_unary!(uint32x4_t => int32x4_t, "4s", "neon"; vclsq_u32 = "cls");
vector_binary!(float16x4_t, "4h", "neon,fp16";
    vtrn1_f16 = "trn1",
    vtrn2_f16 = "trn2",
    vuzp1_f16 = "uzp1",
    vuzp2_f16 = "uzp2",
    vzip1_f16 = "zip1",
    vzip2_f16 = "zip2",
);
vector_binary!(float16x8_t, "8h", "neon,fp16";
    vtrn1q_f16 = "trn1",
    vtrn2q_f16 = "trn2",
    vuzp1q_f16 = "uzp1",
    vuzp2q_f16 = "uzp2",
    vzip1q_f16 = "zip1",
    vzip2q_f16 = "zip2",
);
vector_binary!(float32x2_t, "2s", "neon";
    vtrn1_f32 = "trn1",
    vtrn2_f32 = "trn2",
    vuzp1_f32 = "uzp1",
    vuzp2_f32 = "uzp2",
    vzip1_f32 = "zip1",
    vzip2_f32 = "zip2",
);
vector_binary!(float64x2_t, "2d", "neon";
    vtrn1q_f64 = "trn1",
    vtrn2q_f64 = "trn2",
    vuzp1q_f64 = "uzp1",
    vuzp2q_f64 = "uzp2",
);
vector_binary!(int16x4_t, "4h", "neon";
    vtrn1_s16 = "trn1",
    vtrn2_s16 = "trn2",
    vuzp1_s16 = "uzp1",
    vuzp2_s16 = "uzp2",
    vzip1_s16 = "zip1",
    vzip2_s16 = "zip2",
);
vector_binary!(int16x4_t, "8b", "neon";
    vand_s16 = "and",
    vbic_s16 = "bic",
    veor_s16 = "eor",
    vorn_s16 = "orn",
    vorr_s16 = "orr",
);
vector_binary!(int16x8_t, "16b", "neon";
    vbicq_s16 = "bic",
    vornq_s16 = "orn",
);
vector_binary!(int16x8_t, "8h", "neon";
    vtrn1q_s16 = "trn1",
    vtrn2q_s16 = "trn2",
    vuzp1q_s16 = "uzp1",
    vuzp2q_s16 = "uzp2",
);
vector_binary!(int32x2_t, "2s", "neon";
    vtrn1_s32 = "trn1",
    vtrn2_s32 = "trn2",
    vuzp1_s32 = "uzp1",
    vuzp2_s32 = "uzp2",
    vzip1_s32 = "zip1",
    vzip2_s32 = "zip2",
);
vector_binary!(int32x2_t, "8b", "neon";
    vand_s32 = "and",
    vbic_s32 = "bic",
    veor_s32 = "eor",
    vorn_s32 = "orn",
    vorr_s32 = "orr",
);
vector_binary!(int32x4_t, "16b", "neon";
    vbicq_s32 = "bic",
    vornq_s32 = "orn",
);
vector_binary!(int32x4_t, "4s", "neon";
    vtrn1q_s32 = "trn1",
    vtrn2q_s32 = "trn2",
    vuzp1q_s32 = "uzp1",
    vuzp2q_s32 = "uzp2",
    vzip1q_s32 = "zip1",
    vzip2q_s32 = "zip2",
);
vector_binary!(int64x1_t, "8b", "neon";
    vand_s64 = "and",
    vbic_s64 = "bic",
    veor_s64 = "eor",
    vorn_s64 = "orn",
    vorr_s64 = "orr",
);
vector_binary!(int64x2_t, "16b", "neon";
    vbicq_s64 = "bic",
    vornq_s64 = "orn",
);
vector_binary!(int64x2_t, "2d", "neon";
    vuzp1q_s64 = "uzp1",
    vuzp2q_s64 = "uzp2",
);
vector_binary!(int8x16_t, "16b", "neon";
    vbicq_s8 = "bic",
    vornq_s8 = "orn",
    vtrn1q_s8 = "trn1",
    vtrn2q_s8 = "trn2",
    vuzp1q_s8 = "uzp1",
    vuzp2q_s8 = "uzp2",
    vzip1q_s8 = "zip1",
    vzip2q_s8 = "zip2",
);
vector_binary!(int8x8_t, "8b", "neon";
    vand_s8 = "and",
    vbic_s8 = "bic",
    veor_s8 = "eor",
    vorn_s8 = "orn",
    vorr_s8 = "orr",
    vtrn1_s8 = "trn1",
    vtrn2_s8 = "trn2",
    vuzp1_s8 = "uzp1",
    vuzp2_s8 = "uzp2",
    vzip1_s8 = "zip1",
    vzip2_s8 = "zip2",
);
vector_binary!(poly16x4_t, "4h", "neon";
    vtrn1_p16 = "trn1",
    vtrn2_p16 = "trn2",
    vuzp1_p16 = "uzp1",
    vuzp2_p16 = "uzp2",
    vzip1_p16 = "zip1",
    vzip2_p16 = "zip2",
);
vector_binary!(poly16x8_t, "8h", "neon";
    vtrn1q_p16 = "trn1",
    vtrn2q_p16 = "trn2",
    vuzp1q_p16 = "uzp1",
    vuzp2q_p16 = "uzp2",
    vzip1q_p16 = "zip1",
    vzip2q_p16 = "zip2",
);
vector_binary!(poly64x2_t, "2d", "neon";
    vtrn1q_p64 = "trn1",
    vtrn2q_p64 = "trn2",
    vuzp1q_p64 = "uzp1",
    vuzp2q_p64 = "uzp2",
    vzip1q_p64 = "zip1",
    vzip2q_p64 = "zip2",
);
vector_binary!(poly8x16_t, "16b", "neon";
    vtrn1q_p8 = "trn1",
    vtrn2q_p8 = "trn2",
    vuzp1q_p8 = "uzp1",
    vuzp2q_p8 = "uzp2",
    vzip1q_p8 = "zip1",
    vzip2q_p8 = "zip2",
);
vector_binary!(poly8x8_t, "8b", "neon";
    vtrn1_p8 = "trn1",
    vtrn2_p8 = "trn2",
    vuzp1_p8 = "uzp1",
    vuzp2_p8 = "uzp2",
    vzip1_p8 = "zip1",
    vzip2_p8 = "zip2",
);
vector_binary!(uint16x4_t, "4h", "neon";
    vtrn1_u16 = "trn1",
    vtrn2_u16 = "trn2",
    vuzp1_u16 = "uzp1",
    vuzp2_u16 = "uzp2",
    vzip1_u16 = "zip1",
    vzip2_u16 = "zip2",
);
vector_binary!(uint16x4_t, "8b", "neon";
    vand_u16 = "and",
    vbic_u16 = "bic",
    veor_u16 = "eor",
    vorn_u16 = "orn",
    vorr_u16 = "orr",
);
vector_binary!(uint16x8_t, "16b", "neon";
    vbicq_u16 = "bic",
    vornq_u16 = "orn",
);
vector_binary!(uint16x8_t, "8h", "neon";
    vtrn1q_u16 = "trn1",
    vtrn2q_u16 = "trn2",
    vuzp1q_u16 = "uzp1",
    vuzp2q_u16 = "uzp2",
    vzip1q_u16 = "zip1",
    vzip2q_u16 = "zip2",
);
vector_binary!(uint32x2_t, "2s", "neon";
    vtrn1_u32 = "trn1",
    vtrn2_u32 = "trn2",
    vuzp1_u32 = "uzp1",
    vuzp2_u32 = "uzp2",
    vzip1_u32 = "zip1",
    vzip2_u32 = "zip2",
);
vector_binary!(uint32x2_t, "8b", "neon";
    vand_u32 = "and",
    vbic_u32 = "bic",
    veor_u32 = "eor",
    vorn_u32 = "orn",
    vorr_u32 = "orr",
);
vector_binary!(uint32x4_t, "16b", "neon";
    vbicq_u32 = "bic",
    vornq_u32 = "orn",
);
vector_binary!(uint32x4_t, "4s", "neon";
    vtrn1q_u32 = "trn1",
    vtrn2q_u32 = "trn2",
);
vector_binary!(uint64x1_t, "8b", "neon";
    vand_u64 = "and",
    vbic_u64 = "bic",
    veor_u64 = "eor",
    vorn_u64 = "orn",
    vorr_u64 = "orr",
);
vector_binary!(uint64x2_t, "16b", "neon";
    vbicq_u64 = "bic",
    vornq_u64 = "orn",
);
vector_binary!(uint64x2_t, "2d", "neon";
    vtrn1q_u64 = "trn1",
    vtrn2q_u64 = "trn2",
    vuzp1q_u64 = "uzp1",
    vuzp2q_u64 = "uzp2",
);
vector_binary!(uint8x16_t, "16b", "neon";
    vornq_u8 = "orn",
    vtrn1q_u8 = "trn1",
    vtrn2q_u8 = "trn2",
    vuzp1q_u8 = "uzp1",
    vuzp2q_u8 = "uzp2",
);
vector_binary!(uint8x8_t, "8b", "neon";
    vand_u8 = "and",
    vbic_u8 = "bic",
    veor_u8 = "eor",
    vorn_u8 = "orn",
    vtrn1_u8 = "trn1",
    vtrn2_u8 = "trn2",
    vuzp1_u8 = "uzp1",
    vuzp2_u8 = "uzp2",
    vzip1_u8 = "zip1",
    vzip2_u8 = "zip2",
);

permute_pair!(vtrn_f16, float16x4_t, float16x4x2_t, "4h", "trn1", "trn2", "neon,fp16");
permute_pair!(vtrn_f32, float32x2_t, float32x2x2_t, "2s", "trn1", "trn2", "neon");
permute_pair!(vtrn_p16, poly16x4_t, poly16x4x2_t, "4h", "trn1", "trn2", "neon");
permute_pair!(vtrn_p8, poly8x8_t, poly8x8x2_t, "8b", "trn1", "trn2", "neon");
permute_pair!(vtrn_s16, int16x4_t, int16x4x2_t, "4h", "trn1", "trn2", "neon");
permute_pair!(vtrn_s32, int32x2_t, int32x2x2_t, "2s", "trn1", "trn2", "neon");
permute_pair!(vtrn_s8, int8x8_t, int8x8x2_t, "8b", "trn1", "trn2", "neon");
permute_pair!(vtrn_u16, uint16x4_t, uint16x4x2_t, "4h", "trn1", "trn2", "neon");
permute_pair!(vtrn_u32, uint32x2_t, uint32x2x2_t, "2s", "trn1", "trn2", "neon");
permute_pair!(vtrn_u8, uint8x8_t, uint8x8x2_t, "8b", "trn1", "trn2", "neon");
permute_pair!(vtrnq_f16, float16x8_t, float16x8x2_t, "8h", "trn1", "trn2", "neon,fp16");
permute_pair!(vtrnq_f32, float32x4_t, float32x4x2_t, "4s", "trn1", "trn2", "neon");
permute_pair!(vtrnq_p16, poly16x8_t, poly16x8x2_t, "8h", "trn1", "trn2", "neon");
permute_pair!(vtrnq_p8, poly8x16_t, poly8x16x2_t, "16b", "trn1", "trn2", "neon");
permute_pair!(vtrnq_s8, int8x16_t, int8x16x2_t, "16b", "trn1", "trn2", "neon");
permute_pair!(vtrnq_u8, uint8x16_t, uint8x16x2_t, "16b", "trn1", "trn2", "neon");
permute_pair!(vuzp_f16, float16x4_t, float16x4x2_t, "4h", "uzp1", "uzp2", "neon,fp16");
permute_pair!(vuzp_f32, float32x2_t, float32x2x2_t, "2s", "uzp1", "uzp2", "neon");
permute_pair!(vuzp_p16, poly16x4_t, poly16x4x2_t, "4h", "uzp1", "uzp2", "neon");
permute_pair!(vuzp_p8, poly8x8_t, poly8x8x2_t, "8b", "uzp1", "uzp2", "neon");
permute_pair!(vuzp_s16, int16x4_t, int16x4x2_t, "4h", "uzp1", "uzp2", "neon");
permute_pair!(vuzp_s32, int32x2_t, int32x2x2_t, "2s", "uzp1", "uzp2", "neon");
permute_pair!(vuzp_s8, int8x8_t, int8x8x2_t, "8b", "uzp1", "uzp2", "neon");
permute_pair!(vuzp_u16, uint16x4_t, uint16x4x2_t, "4h", "uzp1", "uzp2", "neon");
permute_pair!(vuzp_u32, uint32x2_t, uint32x2x2_t, "2s", "uzp1", "uzp2", "neon");
permute_pair!(vuzp_u8, uint8x8_t, uint8x8x2_t, "8b", "uzp1", "uzp2", "neon");
permute_pair!(vuzpq_f16, float16x8_t, float16x8x2_t, "8h", "uzp1", "uzp2", "neon,fp16");
permute_pair!(vuzpq_f32, float32x4_t, float32x4x2_t, "4s", "uzp1", "uzp2", "neon");
permute_pair!(vuzpq_p16, poly16x8_t, poly16x8x2_t, "8h", "uzp1", "uzp2", "neon");
permute_pair!(vuzpq_p8, poly8x16_t, poly8x16x2_t, "16b", "uzp1", "uzp2", "neon");
permute_pair!(vzip_f16, float16x4_t, float16x4x2_t, "4h", "zip1", "zip2", "neon,fp16");
permute_pair!(vzip_f32, float32x2_t, float32x2x2_t, "2s", "zip1", "zip2", "neon");
permute_pair!(vzip_p16, poly16x4_t, poly16x4x2_t, "4h", "zip1", "zip2", "neon");
permute_pair!(vzip_p8, poly8x8_t, poly8x8x2_t, "8b", "zip1", "zip2", "neon");
permute_pair!(vzip_s16, int16x4_t, int16x4x2_t, "4h", "zip1", "zip2", "neon");
permute_pair!(vzip_s32, int32x2_t, int32x2x2_t, "2s", "zip1", "zip2", "neon");
permute_pair!(vzip_s8, int8x8_t, int8x8x2_t, "8b", "zip1", "zip2", "neon");
permute_pair!(vzip_u16, uint16x4_t, uint16x4x2_t, "4h", "zip1", "zip2", "neon");
permute_pair!(vzip_u32, uint32x2_t, uint32x2x2_t, "2s", "zip1", "zip2", "neon");
permute_pair!(vzipq_f16, float16x8_t, float16x8x2_t, "8h", "zip1", "zip2", "neon,fp16");
permute_pair!(vzipq_f32, float32x4_t, float32x4x2_t, "4s", "zip1", "zip2", "neon");
permute_pair!(vzipq_p16, poly16x8_t, poly16x8x2_t, "8h", "zip1", "zip2", "neon");
permute_pair!(vzipq_p8, poly8x16_t, poly8x16x2_t, "16b", "zip1", "zip2", "neon");
permute_pair!(vzipq_s16, int16x8_t, int16x8x2_t, "8h", "zip1", "zip2", "neon");
permute_pair!(vzipq_s32, int32x4_t, int32x4x2_t, "4s", "zip1", "zip2", "neon");
permute_pair!(vzipq_s8, int8x16_t, int8x16x2_t, "16b", "zip1", "zip2", "neon");
permute_pair!(vzipq_u16, uint16x8_t, uint16x8x2_t, "8h", "zip1", "zip2", "neon");
permute_pair!(vzipq_u32, uint32x4_t, uint32x4x2_t, "4s", "zip1", "zip2", "neon");
permute_pair!(vzipq_u8, uint8x16_t, uint8x16x2_t, "16b", "zip1", "zip2", "neon");

bit_select!(vbsl_f16, uint16x4_t, float16x4_t, "8b", "neon,fp16");
bit_select!(vbsl_f32, uint32x2_t, float32x2_t, "8b", "neon");
bit_select!(vbsl_f64, uint64x1_t, float64x1_t, "8b", "neon");
bit_select!(vbsl_p16, uint16x4_t, poly16x4_t, "8b", "neon");
bit_select!(vbsl_p64, poly64x1_t, poly64x1_t, "8b", "neon");
bit_select!(vbsl_p8, uint8x8_t, poly8x8_t, "8b", "neon");
bit_select!(vbsl_s16, uint16x4_t, int16x4_t, "8b", "neon");
bit_select!(vbsl_s32, uint32x2_t, int32x2_t, "8b", "neon");
bit_select!(vbsl_s64, uint64x1_t, int64x1_t, "8b", "neon");
bit_select!(vbsl_s8, uint8x8_t, int8x8_t, "8b", "neon");
bit_select!(vbsl_u16, uint16x4_t, uint16x4_t, "8b", "neon");
bit_select!(vbsl_u32, uint32x2_t, uint32x2_t, "8b", "neon");
bit_select!(vbsl_u64, uint64x1_t, uint64x1_t, "8b", "neon");
bit_select!(vbsl_u8, uint8x8_t, uint8x8_t, "8b", "neon");
bit_select!(vbslq_f16, uint16x8_t, float16x8_t, "16b", "neon,fp16");
bit_select!(vbslq_p16, uint16x8_t, poly16x8_t, "16b", "neon");
bit_select!(vbslq_p64, poly64x2_t, poly64x2_t, "16b", "neon");
bit_select!(vbslq_p8, uint8x16_t, poly8x16_t, "16b", "neon");

neon_binary!(vtst_p16, poly16x4_t, poly16x4_t, uint16x4_t, "cmtst {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vtst_p64, poly64x1_t, poly64x1_t, uint64x1_t, "cmtst {0:d}, {1:d}, {2:d}");
neon_binary!(vtst_p8, poly8x8_t, poly8x8_t, uint8x8_t, "cmtst {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vtst_s16, int16x4_t, int16x4_t, uint16x4_t, "cmtst {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vtst_s32, int32x2_t, int32x2_t, uint32x2_t, "cmtst {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vtst_s64, int64x1_t, int64x1_t, uint64x1_t, "cmtst {0:d}, {1:d}, {2:d}");
neon_binary!(vtst_s8, int8x8_t, int8x8_t, uint8x8_t, "cmtst {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vtst_u16, uint16x4_t, uint16x4_t, uint16x4_t, "cmtst {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vtst_u32, uint32x2_t, uint32x2_t, uint32x2_t, "cmtst {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vtst_u64, uint64x1_t, uint64x1_t, uint64x1_t, "cmtst {0:d}, {1:d}, {2:d}");
neon_binary!(vtst_u8, uint8x8_t, uint8x8_t, uint8x8_t, "cmtst {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vtstq_p16, poly16x8_t, poly16x8_t, uint16x8_t, "cmtst {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vtstq_p64, poly64x2_t, poly64x2_t, uint64x2_t, "cmtst {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vtstq_p8, poly8x16_t, poly8x16_t, uint8x16_t, "cmtst {0:v}.16b, {1:v}.16b, {2:v}.16b");
neon_binary!(vtstq_s16, int16x8_t, int16x8_t, uint16x8_t, "cmtst {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vtstq_s32, int32x4_t, int32x4_t, uint32x4_t, "cmtst {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vtstq_s64, int64x2_t, int64x2_t, uint64x2_t, "cmtst {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vtstq_s8, int8x16_t, int8x16_t, uint8x16_t, "cmtst {0:v}.16b, {1:v}.16b, {2:v}.16b");
neon_binary!(vtstq_u16, uint16x8_t, uint16x8_t, uint16x8_t, "cmtst {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vtstq_u32, uint32x4_t, uint32x4_t, uint32x4_t, "cmtst {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vtstq_u64, uint64x2_t, uint64x2_t, uint64x2_t, "cmtst {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vtstq_u8, uint8x16_t, uint8x16_t, uint8x16_t, "cmtst {0:v}.16b, {1:v}.16b, {2:v}.16b");

combine!(vcombine_f16, float16x4_t, float16x8_t);
combine!(vcombine_f32, float32x2_t, float32x4_t);
combine!(vcombine_f64, float64x1_t, float64x2_t);
combine!(vcombine_p16, poly16x4_t, poly16x8_t);
combine!(vcombine_p64, poly64x1_t, poly64x2_t);
combine!(vcombine_p8, poly8x8_t, poly8x16_t);
combine!(vcombine_s64, int64x1_t, int64x2_t);
half!(vget_high_f16, float16x8_t, float16x4_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_high_f64, float64x2_t, float64x1_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_high_p16, poly16x8_t, poly16x4_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_high_p64, poly64x2_t, poly64x1_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_high_p8, poly8x16_t, poly8x8_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_high_s64, int64x2_t, int64x1_t, "dup {0:d}, {1:v}.d[1]");
half!(vget_low_f16, float16x8_t, float16x4_t, "fmov {0:d}, {1:d}");
half!(vget_low_f64, float64x2_t, float64x1_t, "fmov {0:d}, {1:d}");
half!(vget_low_p16, poly16x8_t, poly16x4_t, "fmov {0:d}, {1:d}");
half!(vget_low_p64, poly64x2_t, poly64x1_t, "fmov {0:d}, {1:d}");
half!(vget_low_p8, poly8x16_t, poly8x8_t, "fmov {0:d}, {1:d}");
half!(vget_low_s64, int64x2_t, int64x1_t, "fmov {0:d}, {1:d}");

lane!(vdupb_lane_p8, poly8x8_t, u8);
lane!(vdupb_lane_s8, int8x8_t, i8);
lane!(vdupb_lane_u8, uint8x8_t, u8);
lane!(vdupb_laneq_p8, poly8x16_t, u8);
lane!(vdupb_laneq_s8, int8x16_t, i8);
lane!(vdupb_laneq_u8, uint8x16_t, u8);
lane!(vdupd_lane_f64, float64x1_t, f64);
lane!(vdupd_lane_s64, int64x1_t, i64);
lane!(vdupd_lane_u64, uint64x1_t, u64);
lane!(vdupd_laneq_f64, float64x2_t, f64);
lane!(vdupd_laneq_s64, int64x2_t, i64);
lane!(vdupd_laneq_u64, uint64x2_t, u64);
lane!(vduph_lane_p16, poly16x4_t, u16);
lane!(vduph_lane_s16, int16x4_t, i16);
lane!(vduph_lane_u16, uint16x4_t, u16);
lane!(vduph_laneq_p16, poly16x8_t, u16);
lane!(vduph_laneq_s16, int16x8_t, i16);
lane!(vduph_laneq_u16, uint16x8_t, u16);
lane!(vdups_lane_f32, float32x2_t, f32);
lane!(vdups_lane_s32, int32x2_t, i32);
lane!(vdups_lane_u32, uint32x2_t, u32);
lane!(vdups_laneq_f32, float32x4_t, f32);
lane!(vdups_laneq_s32, int32x4_t, i32);
lane!(vdups_laneq_u32, uint32x4_t, u32);
