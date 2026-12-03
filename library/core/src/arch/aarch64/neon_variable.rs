//! Variable shifts, mixed-sign saturation and scalar operations.
use super::*;

macro_rules! binary {
    ($name:ident, $left:ty, $right:ty, $out:ty, $features:literal, $op:literal) => {
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name(left: $left, right: $right) -> $out {
            let result;
            // SAFETY: the instruction operates on registers only.
            unsafe {
                crate::arch::asm!($op, lateout(vreg) result, in(vreg) left, in(vreg) right,
                                  options(nomem, nostack));
            }
            result
        }
    };
}

macro_rules! unary {
    ($name:ident, $input:ty, $out:ty, $features:literal, $op:literal) => {
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name(input: $input) -> $out {
            let result;
            // SAFETY: the instruction operates on registers only.
            unsafe {
                crate::arch::asm!($op, lateout(vreg) result, in(vreg) input, options(nomem, nostack));
            }
            result
        }
    };
}

macro_rules! mixed_add {
    ($name:ident, $acc:ty, $input:ty, $op:literal) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(mut acc: $acc, input: $input) -> $acc {
            // SAFETY: the instruction updates the accumulator register.
            unsafe {
                crate::arch::asm!($op, inout(vreg) acc, in(vreg) input, options(nomem, nostack));
            }
            acc
        }
    };
}

macro_rules! scalar_int {
    ($name:ident, $ty:ty, $method:ident $(, $arg:ident)?) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(value: $ty $(, $arg: $ty)?) -> $ty {
            value.$method($($arg)?)
        }
    };
}

macro_rules! scalar_cmp {
    ($name:ident, $input:ty, $mask:ty, bit_test) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(left: $input, right: $input) -> $mask {
            (0 as $mask).wrapping_sub(((left & right) != 0) as $mask)
        }
    };
    ($name:ident, $input:ty, $mask:ty, $op:tt) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(left: $input, right: $input) -> $mask {
            (0 as $mask).wrapping_sub((left $op right) as $mask)
        }
    };
}

macro_rules! crc {
    ($name:ident, $input:ty, $op:literal) => {
        #[inline]
        #[target_feature(enable = "crc")]
        pub fn $name(crc: u32, value: $input) -> u32 {
            let result;
            // SAFETY: the instruction operates on registers only.
            unsafe {
                crate::arch::asm!($op, lateout(reg) result, in(reg) crc, in(reg) value,
                                  options(nomem, nostack));
            }
            result
        }
    };
}

/// Converts a double to an integer using the JavaScript `ToInt32` rules.
#[inline]
#[target_feature(enable = "jsconv")]
pub fn __jcvt(value: f64) -> i32 {
    let result;
    // SAFETY: the conversion consumes only a floating-point register.
    unsafe {
        crate::arch::asm!("fjcvtzs {0:w}, {1:d}", lateout(reg) result, in(vreg) value,
                          options(nomem, nostack));
    }
    result
}

crc!(__crc32cb, u8, "crc32cb {0:w}, {1:w}, {2:w}");
crc!(__crc32cd, u64, "crc32cx {0:w}, {1:w}, {2:x}");
crc!(__crc32ch, u16, "crc32ch {0:w}, {1:w}, {2:w}");
crc!(__crc32cw, u32, "crc32cw {0:w}, {1:w}, {2:w}");

scalar_int!(vabsd_s64, i64, wrapping_abs);
scalar_int!(vaddd_s64, i64, wrapping_add, rhs);
scalar_int!(vaddd_u64, u64, wrapping_add, rhs);
scalar_int!(vnegd_s64, i64, wrapping_neg);
scalar_int!(vqabsb_s8, i8, saturating_abs);
scalar_int!(vqabsd_s64, i64, saturating_abs);
scalar_int!(vqabsh_s16, i16, saturating_abs);
scalar_int!(vqabss_s32, i32, saturating_abs);
scalar_int!(vqnegb_s8, i8, saturating_neg);
scalar_int!(vqnegd_s64, i64, saturating_neg);
scalar_int!(vqnegh_s16, i16, saturating_neg);
scalar_int!(vqnegs_s32, i32, saturating_neg);
scalar_int!(vsubd_s64, i64, wrapping_sub, rhs);
scalar_int!(vsubd_u64, u64, wrapping_sub, rhs);

scalar_cmp!(vceqd_f64, f64, u64, ==);
scalar_cmp!(vceqd_s64, i64, u64, ==);
scalar_cmp!(vceqd_u64, u64, u64, ==);
scalar_cmp!(vceqs_f32, f32, u32, ==);
scalar_cmp!(vcged_f64, f64, u64, >=);
scalar_cmp!(vcged_s64, i64, u64, >=);
scalar_cmp!(vcged_u64, u64, u64, >=);
scalar_cmp!(vcges_f32, f32, u32, >=);
scalar_cmp!(vcgtd_f64, f64, u64, >);
scalar_cmp!(vcgtd_s64, i64, u64, >);
scalar_cmp!(vcgtd_u64, u64, u64, >);
scalar_cmp!(vcgts_f32, f32, u32, >);
scalar_cmp!(vcled_f64, f64, u64, <=);
scalar_cmp!(vcled_s64, i64, u64, <=);
scalar_cmp!(vcled_u64, u64, u64, <=);
scalar_cmp!(vcles_f32, f32, u32, <=);
scalar_cmp!(vcltd_f64, f64, u64, <);
scalar_cmp!(vcltd_s64, i64, u64, <);
scalar_cmp!(vcltd_u64, u64, u64, <);
scalar_cmp!(vclts_f32, f32, u32, <);
scalar_cmp!(vtstd_s64, i64, u64, bit_test);
scalar_cmp!(vtstd_u64, u64, u64, bit_test);

binary!(vdiv_f16, float16x4_t, float16x4_t, float16x4_t, "neon,fp16", "fdiv {0:v}.4h, {1:v}.4h, {2:v}.4h");
binary!(vdiv_f32, float32x2_t, float32x2_t, float32x2_t, "neon", "fdiv {0:v}.2s, {1:v}.2s, {2:v}.2s");
binary!(vdiv_f64, float64x1_t, float64x1_t, float64x1_t, "neon", "fdiv {0:d}, {1:d}, {2:d}");
binary!(vdivq_f16, float16x8_t, float16x8_t, float16x8_t, "neon,fp16", "fdiv {0:v}.8h, {1:v}.8h, {2:v}.8h");
binary!(vqrshl_s16, int16x4_t, int16x4_t, int16x4_t, "neon", "sqrshl {0:v}.4h, {1:v}.4h, {2:v}.4h");
binary!(vqrshl_s32, int32x2_t, int32x2_t, int32x2_t, "neon", "sqrshl {0:v}.2s, {1:v}.2s, {2:v}.2s");
binary!(vqrshl_s64, int64x1_t, int64x1_t, int64x1_t, "neon", "sqrshl {0:d}, {1:d}, {2:d}");
binary!(vqrshl_s8, int8x8_t, int8x8_t, int8x8_t, "neon", "sqrshl {0:v}.8b, {1:v}.8b, {2:v}.8b");
binary!(vqrshl_u16, uint16x4_t, int16x4_t, uint16x4_t, "neon", "uqrshl {0:v}.4h, {1:v}.4h, {2:v}.4h");
binary!(vqrshl_u32, uint32x2_t, int32x2_t, uint32x2_t, "neon", "uqrshl {0:v}.2s, {1:v}.2s, {2:v}.2s");
binary!(vqrshl_u64, uint64x1_t, int64x1_t, uint64x1_t, "neon", "uqrshl {0:d}, {1:d}, {2:d}");
binary!(vqrshl_u8, uint8x8_t, int8x8_t, uint8x8_t, "neon", "uqrshl {0:v}.8b, {1:v}.8b, {2:v}.8b");
binary!(vqrshlb_s8, i8, i8, i8, "neon", "sqrshl {0:b}, {1:b}, {2:b}");
binary!(vqrshlb_u8, u8, i8, u8, "neon", "uqrshl {0:b}, {1:b}, {2:b}");
binary!(vqrshld_s64, i64, i64, i64, "neon", "sqrshl {0:d}, {1:d}, {2:d}");
binary!(vqrshld_u64, u64, i64, u64, "neon", "uqrshl {0:d}, {1:d}, {2:d}");
binary!(vqrshlh_s16, i16, i16, i16, "neon", "sqrshl {0:h}, {1:h}, {2:h}");
binary!(vqrshlh_u16, u16, i16, u16, "neon", "uqrshl {0:h}, {1:h}, {2:h}");
binary!(vqrshlq_s16, int16x8_t, int16x8_t, int16x8_t, "neon", "sqrshl {0:v}.8h, {1:v}.8h, {2:v}.8h");
binary!(vqrshlq_s32, int32x4_t, int32x4_t, int32x4_t, "neon", "sqrshl {0:v}.4s, {1:v}.4s, {2:v}.4s");
binary!(vqrshlq_s64, int64x2_t, int64x2_t, int64x2_t, "neon", "sqrshl {0:v}.2d, {1:v}.2d, {2:v}.2d");
binary!(vqrshlq_s8, int8x16_t, int8x16_t, int8x16_t, "neon", "sqrshl {0:v}.16b, {1:v}.16b, {2:v}.16b");
binary!(vqrshlq_u16, uint16x8_t, int16x8_t, uint16x8_t, "neon", "uqrshl {0:v}.8h, {1:v}.8h, {2:v}.8h");
binary!(vqrshlq_u32, uint32x4_t, int32x4_t, uint32x4_t, "neon", "uqrshl {0:v}.4s, {1:v}.4s, {2:v}.4s");
binary!(vqrshlq_u64, uint64x2_t, int64x2_t, uint64x2_t, "neon", "uqrshl {0:v}.2d, {1:v}.2d, {2:v}.2d");
binary!(vqrshlq_u8, uint8x16_t, int8x16_t, uint8x16_t, "neon", "uqrshl {0:v}.16b, {1:v}.16b, {2:v}.16b");
binary!(vqrshls_s32, i32, i32, i32, "neon", "sqrshl {0:s}, {1:s}, {2:s}");
binary!(vqrshls_u32, u32, i32, u32, "neon", "uqrshl {0:s}, {1:s}, {2:s}");
binary!(vqshl_s16, int16x4_t, int16x4_t, int16x4_t, "neon", "sqshl {0:v}.4h, {1:v}.4h, {2:v}.4h");
binary!(vqshl_s32, int32x2_t, int32x2_t, int32x2_t, "neon", "sqshl {0:v}.2s, {1:v}.2s, {2:v}.2s");
binary!(vqshl_s64, int64x1_t, int64x1_t, int64x1_t, "neon", "sqshl {0:d}, {1:d}, {2:d}");
binary!(vqshl_s8, int8x8_t, int8x8_t, int8x8_t, "neon", "sqshl {0:v}.8b, {1:v}.8b, {2:v}.8b");
binary!(vqshl_u16, uint16x4_t, int16x4_t, uint16x4_t, "neon", "uqshl {0:v}.4h, {1:v}.4h, {2:v}.4h");
binary!(vqshl_u32, uint32x2_t, int32x2_t, uint32x2_t, "neon", "uqshl {0:v}.2s, {1:v}.2s, {2:v}.2s");
binary!(vqshl_u64, uint64x1_t, int64x1_t, uint64x1_t, "neon", "uqshl {0:d}, {1:d}, {2:d}");
binary!(vqshl_u8, uint8x8_t, int8x8_t, uint8x8_t, "neon", "uqshl {0:v}.8b, {1:v}.8b, {2:v}.8b");
binary!(vqshlb_s8, i8, i8, i8, "neon", "sqshl {0:b}, {1:b}, {2:b}");
binary!(vqshlb_u8, u8, i8, u8, "neon", "uqshl {0:b}, {1:b}, {2:b}");
binary!(vqshld_s64, i64, i64, i64, "neon", "sqshl {0:d}, {1:d}, {2:d}");
binary!(vqshld_u64, u64, i64, u64, "neon", "uqshl {0:d}, {1:d}, {2:d}");
binary!(vqshlh_s16, i16, i16, i16, "neon", "sqshl {0:h}, {1:h}, {2:h}");
binary!(vqshlh_u16, u16, i16, u16, "neon", "uqshl {0:h}, {1:h}, {2:h}");
binary!(vqshlq_s16, int16x8_t, int16x8_t, int16x8_t, "neon", "sqshl {0:v}.8h, {1:v}.8h, {2:v}.8h");
binary!(vqshlq_s32, int32x4_t, int32x4_t, int32x4_t, "neon", "sqshl {0:v}.4s, {1:v}.4s, {2:v}.4s");
binary!(vqshlq_s64, int64x2_t, int64x2_t, int64x2_t, "neon", "sqshl {0:v}.2d, {1:v}.2d, {2:v}.2d");
binary!(vqshlq_s8, int8x16_t, int8x16_t, int8x16_t, "neon", "sqshl {0:v}.16b, {1:v}.16b, {2:v}.16b");
binary!(vqshlq_u16, uint16x8_t, int16x8_t, uint16x8_t, "neon", "uqshl {0:v}.8h, {1:v}.8h, {2:v}.8h");
binary!(vqshlq_u32, uint32x4_t, int32x4_t, uint32x4_t, "neon", "uqshl {0:v}.4s, {1:v}.4s, {2:v}.4s");
binary!(vqshlq_u64, uint64x2_t, int64x2_t, uint64x2_t, "neon", "uqshl {0:v}.2d, {1:v}.2d, {2:v}.2d");
binary!(vqshlq_u8, uint8x16_t, int8x16_t, uint8x16_t, "neon", "uqshl {0:v}.16b, {1:v}.16b, {2:v}.16b");
binary!(vqshls_s32, i32, i32, i32, "neon", "sqshl {0:s}, {1:s}, {2:s}");
binary!(vqshls_u32, u32, i32, u32, "neon", "uqshl {0:s}, {1:s}, {2:s}");
binary!(vrshl_s16, int16x4_t, int16x4_t, int16x4_t, "neon", "srshl {0:v}.4h, {1:v}.4h, {2:v}.4h");
binary!(vrshl_s32, int32x2_t, int32x2_t, int32x2_t, "neon", "srshl {0:v}.2s, {1:v}.2s, {2:v}.2s");
binary!(vrshl_s64, int64x1_t, int64x1_t, int64x1_t, "neon", "srshl {0:d}, {1:d}, {2:d}");
binary!(vrshl_s8, int8x8_t, int8x8_t, int8x8_t, "neon", "srshl {0:v}.8b, {1:v}.8b, {2:v}.8b");
binary!(vrshl_u16, uint16x4_t, int16x4_t, uint16x4_t, "neon", "urshl {0:v}.4h, {1:v}.4h, {2:v}.4h");
binary!(vrshl_u32, uint32x2_t, int32x2_t, uint32x2_t, "neon", "urshl {0:v}.2s, {1:v}.2s, {2:v}.2s");
binary!(vrshl_u64, uint64x1_t, int64x1_t, uint64x1_t, "neon", "urshl {0:d}, {1:d}, {2:d}");
binary!(vrshl_u8, uint8x8_t, int8x8_t, uint8x8_t, "neon", "urshl {0:v}.8b, {1:v}.8b, {2:v}.8b");
binary!(vrshld_s64, i64, i64, i64, "neon", "srshl {0:d}, {1:d}, {2:d}");
binary!(vrshld_u64, u64, i64, u64, "neon", "urshl {0:d}, {1:d}, {2:d}");
binary!(vrshlq_s16, int16x8_t, int16x8_t, int16x8_t, "neon", "srshl {0:v}.8h, {1:v}.8h, {2:v}.8h");
binary!(vrshlq_s32, int32x4_t, int32x4_t, int32x4_t, "neon", "srshl {0:v}.4s, {1:v}.4s, {2:v}.4s");
binary!(vrshlq_s64, int64x2_t, int64x2_t, int64x2_t, "neon", "srshl {0:v}.2d, {1:v}.2d, {2:v}.2d");
binary!(vrshlq_s8, int8x16_t, int8x16_t, int8x16_t, "neon", "srshl {0:v}.16b, {1:v}.16b, {2:v}.16b");
binary!(vrshlq_u16, uint16x8_t, int16x8_t, uint16x8_t, "neon", "urshl {0:v}.8h, {1:v}.8h, {2:v}.8h");
binary!(vrshlq_u32, uint32x4_t, int32x4_t, uint32x4_t, "neon", "urshl {0:v}.4s, {1:v}.4s, {2:v}.4s");
binary!(vrshlq_u64, uint64x2_t, int64x2_t, uint64x2_t, "neon", "urshl {0:v}.2d, {1:v}.2d, {2:v}.2d");
binary!(vrshlq_u8, uint8x16_t, int8x16_t, uint8x16_t, "neon", "urshl {0:v}.16b, {1:v}.16b, {2:v}.16b");
binary!(vshl_s16, int16x4_t, int16x4_t, int16x4_t, "neon", "sshl {0:v}.4h, {1:v}.4h, {2:v}.4h");
binary!(vshl_s32, int32x2_t, int32x2_t, int32x2_t, "neon", "sshl {0:v}.2s, {1:v}.2s, {2:v}.2s");
binary!(vshl_s64, int64x1_t, int64x1_t, int64x1_t, "neon", "sshl {0:d}, {1:d}, {2:d}");
binary!(vshl_s8, int8x8_t, int8x8_t, int8x8_t, "neon", "sshl {0:v}.8b, {1:v}.8b, {2:v}.8b");
binary!(vshl_u16, uint16x4_t, int16x4_t, uint16x4_t, "neon", "ushl {0:v}.4h, {1:v}.4h, {2:v}.4h");
binary!(vshl_u32, uint32x2_t, int32x2_t, uint32x2_t, "neon", "ushl {0:v}.2s, {1:v}.2s, {2:v}.2s");
binary!(vshl_u64, uint64x1_t, int64x1_t, uint64x1_t, "neon", "ushl {0:d}, {1:d}, {2:d}");
binary!(vshl_u8, uint8x8_t, int8x8_t, uint8x8_t, "neon", "ushl {0:v}.8b, {1:v}.8b, {2:v}.8b");
binary!(vshld_s64, i64, i64, i64, "neon", "sshl {0:d}, {1:d}, {2:d}");
binary!(vshld_u64, u64, i64, u64, "neon", "ushl {0:d}, {1:d}, {2:d}");

unary!(vpmaxnmqd_f64, float64x2_t, f64, "neon", "fmaxnmp {0:d}, {1:v}.2d");
unary!(vpmaxqd_f64, float64x2_t, f64, "neon", "fmaxp {0:d}, {1:v}.2d");
unary!(vpminnmqd_f64, float64x2_t, f64, "neon", "fminnmp {0:d}, {1:v}.2d");
unary!(vpminqd_f64, float64x2_t, f64, "neon", "fminp {0:d}, {1:v}.2d");
unary!(vsqrt_f16, float16x4_t, float16x4_t, "neon,fp16", "fsqrt {0:v}.4h, {1:v}.4h");
unary!(vsqrt_f32, float32x2_t, float32x2_t, "neon", "fsqrt {0:v}.2s, {1:v}.2s");
unary!(vsqrt_f64, float64x1_t, float64x1_t, "neon", "fsqrt {0:d}, {1:d}");
unary!(vsqrtq_f16, float16x8_t, float16x8_t, "neon,fp16", "fsqrt {0:v}.8h, {1:v}.8h");

mixed_add!(vsqadd_u16, uint16x4_t, int16x4_t, "usqadd {0:v}.4h, {1:v}.4h");
mixed_add!(vsqadd_u32, uint32x2_t, int32x2_t, "usqadd {0:v}.2s, {1:v}.2s");
mixed_add!(vsqadd_u64, uint64x1_t, int64x1_t, "usqadd {0:d}, {1:d}");
mixed_add!(vsqadd_u8, uint8x8_t, int8x8_t, "usqadd {0:v}.8b, {1:v}.8b");
mixed_add!(vsqaddb_u8, u8, i8, "usqadd {0:b}, {1:b}");
mixed_add!(vsqaddd_u64, u64, i64, "usqadd {0:d}, {1:d}");
mixed_add!(vsqaddh_u16, u16, i16, "usqadd {0:h}, {1:h}");
mixed_add!(vsqaddq_u16, uint16x8_t, int16x8_t, "usqadd {0:v}.8h, {1:v}.8h");
mixed_add!(vsqaddq_u32, uint32x4_t, int32x4_t, "usqadd {0:v}.4s, {1:v}.4s");
mixed_add!(vsqaddq_u64, uint64x2_t, int64x2_t, "usqadd {0:v}.2d, {1:v}.2d");
mixed_add!(vsqaddq_u8, uint8x16_t, int8x16_t, "usqadd {0:v}.16b, {1:v}.16b");
mixed_add!(vsqadds_u32, u32, i32, "usqadd {0:s}, {1:s}");
mixed_add!(vuqadd_s16, int16x4_t, uint16x4_t, "suqadd {0:v}.4h, {1:v}.4h");
mixed_add!(vuqadd_s32, int32x2_t, uint32x2_t, "suqadd {0:v}.2s, {1:v}.2s");
mixed_add!(vuqadd_s64, int64x1_t, uint64x1_t, "suqadd {0:d}, {1:d}");
mixed_add!(vuqadd_s8, int8x8_t, uint8x8_t, "suqadd {0:v}.8b, {1:v}.8b");
mixed_add!(vuqaddb_s8, i8, u8, "suqadd {0:b}, {1:b}");
mixed_add!(vuqaddd_s64, i64, u64, "suqadd {0:d}, {1:d}");
mixed_add!(vuqaddh_s16, i16, u16, "suqadd {0:h}, {1:h}");
mixed_add!(vuqaddq_s16, int16x8_t, uint16x8_t, "suqadd {0:v}.8h, {1:v}.8h");
mixed_add!(vuqaddq_s32, int32x4_t, uint32x4_t, "suqadd {0:v}.4s, {1:v}.4s");
mixed_add!(vuqaddq_s64, int64x2_t, uint64x2_t, "suqadd {0:v}.2d, {1:v}.2d");
mixed_add!(vuqaddq_s8, int8x16_t, uint8x16_t, "suqadd {0:v}.16b, {1:v}.16b");
mixed_add!(vuqadds_s32, i32, u32, "suqadd {0:s}, {1:s}");
