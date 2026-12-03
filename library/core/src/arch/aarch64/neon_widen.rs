//! AArch64 widening and narrowing integer instructions and horizontal sums.
use super::*;

macro_rules! accumulate {
    ($name:ident, $acc:ty $(, $value:ident: $ty:ty)+; $operation:literal) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(mut acc: $acc, $($value: $ty),+) -> $acc {
            // SAFETY: the instruction accumulates into the given register.
            unsafe {
                crate::arch::asm!($operation, inout(vreg) acc, $(in(vreg) $value),+,
                                  options(nomem, nostack));
            }
            acc
        }
    };
}

macro_rules! narrow_high {
    ($name:ident, $low:ty, $output:ty $(, $value:ident: $ty:ty)+; $operation:literal) => {
        #[inline]
        #[target_feature(enable = "neon")]
        pub fn $name(low: $low, $($value: $ty),+) -> $output {
            let result;
            // SAFETY: the first instruction preserves the supplied low half.
            // The distinct output register keeps subsequent inputs untouched.
            unsafe {
                crate::arch::asm!("fmov {0:d}, {1:d}", $operation,
                                  out(vreg) result, in(vreg) low, $(in(vreg) $value),+,
                                  options(nomem, nostack));
            }
            result
        }
    };
}

accumulate!(vaba_s16, int16x4_t, a: int16x4_t, b: int16x4_t;
    "saba {0:v}.4h, {1:v}.4h, {2:v}.4h");
accumulate!(vaba_s32, int32x2_t, a: int32x2_t, b: int32x2_t;
    "saba {0:v}.2s, {1:v}.2s, {2:v}.2s");
accumulate!(vaba_s8, int8x8_t, a: int8x8_t, b: int8x8_t;
    "saba {0:v}.8b, {1:v}.8b, {2:v}.8b");
accumulate!(vaba_u16, uint16x4_t, a: uint16x4_t, b: uint16x4_t;
    "uaba {0:v}.4h, {1:v}.4h, {2:v}.4h");
accumulate!(vaba_u32, uint32x2_t, a: uint32x2_t, b: uint32x2_t;
    "uaba {0:v}.2s, {1:v}.2s, {2:v}.2s");
accumulate!(vaba_u8, uint8x8_t, a: uint8x8_t, b: uint8x8_t;
    "uaba {0:v}.8b, {1:v}.8b, {2:v}.8b");
accumulate!(vabaq_s16, int16x8_t, a: int16x8_t, b: int16x8_t;
    "saba {0:v}.8h, {1:v}.8h, {2:v}.8h");
accumulate!(vabaq_s32, int32x4_t, a: int32x4_t, b: int32x4_t;
    "saba {0:v}.4s, {1:v}.4s, {2:v}.4s");
accumulate!(vabaq_s8, int8x16_t, a: int8x16_t, b: int8x16_t;
    "saba {0:v}.16b, {1:v}.16b, {2:v}.16b");
accumulate!(vabaq_u16, uint16x8_t, a: uint16x8_t, b: uint16x8_t;
    "uaba {0:v}.8h, {1:v}.8h, {2:v}.8h");
accumulate!(vabaq_u32, uint32x4_t, a: uint32x4_t, b: uint32x4_t;
    "uaba {0:v}.4s, {1:v}.4s, {2:v}.4s");
accumulate!(vabaq_u8, uint8x16_t, a: uint8x16_t, b: uint8x16_t;
    "uaba {0:v}.16b, {1:v}.16b, {2:v}.16b");

accumulate!(vabal_high_s16, int32x4_t, a: int16x8_t, b: int16x8_t;
    "sabal2 {0:v}.4s, {1:v}.8h, {2:v}.8h");
accumulate!(vabal_high_s32, int64x2_t, a: int32x4_t, b: int32x4_t;
    "sabal2 {0:v}.2d, {1:v}.4s, {2:v}.4s");
accumulate!(vabal_high_s8, int16x8_t, a: int8x16_t, b: int8x16_t;
    "sabal2 {0:v}.8h, {1:v}.16b, {2:v}.16b");
accumulate!(vabal_high_u16, uint32x4_t, a: uint16x8_t, b: uint16x8_t;
    "uabal2 {0:v}.4s, {1:v}.8h, {2:v}.8h");
accumulate!(vabal_high_u32, uint64x2_t, a: uint32x4_t, b: uint32x4_t;
    "uabal2 {0:v}.2d, {1:v}.4s, {2:v}.4s");
accumulate!(vabal_high_u8, uint16x8_t, a: uint8x16_t, b: uint8x16_t;
    "uabal2 {0:v}.8h, {1:v}.16b, {2:v}.16b");
accumulate!(vabal_s16, int32x4_t, a: int16x4_t, b: int16x4_t;
    "sabal {0:v}.4s, {1:v}.4h, {2:v}.4h");
accumulate!(vabal_s32, int64x2_t, a: int32x2_t, b: int32x2_t;
    "sabal {0:v}.2d, {1:v}.2s, {2:v}.2s");
accumulate!(vabal_s8, int16x8_t, a: int8x8_t, b: int8x8_t;
    "sabal {0:v}.8h, {1:v}.8b, {2:v}.8b");
accumulate!(vabal_u16, uint32x4_t, a: uint16x4_t, b: uint16x4_t;
    "uabal {0:v}.4s, {1:v}.4h, {2:v}.4h");
accumulate!(vabal_u32, uint64x2_t, a: uint32x2_t, b: uint32x2_t;
    "uabal {0:v}.2d, {1:v}.2s, {2:v}.2s");
accumulate!(vabal_u8, uint16x8_t, a: uint8x8_t, b: uint8x8_t;
    "uabal {0:v}.8h, {1:v}.8b, {2:v}.8b");

neon_binary!(vabd_f16, float16x4_t, float16x4_t, float16x4_t, "fabd {0:v}.4h, {1:v}.4h, {2:v}.4h", "fp16");
neon_binary!(vabd_f32, float32x2_t, float32x2_t, float32x2_t, "fabd {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vabd_f64, float64x1_t, float64x1_t, float64x1_t, "fabd {0:d}, {1:d}, {2:d}");
neon_binary!(vabd_s16, int16x4_t, int16x4_t, int16x4_t, "sabd {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vabd_s32, int32x2_t, int32x2_t, int32x2_t, "sabd {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vabd_s8, int8x8_t, int8x8_t, int8x8_t, "sabd {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vabd_u16, uint16x4_t, uint16x4_t, uint16x4_t, "uabd {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vabd_u32, uint32x2_t, uint32x2_t, uint32x2_t, "uabd {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vabd_u8, uint8x8_t, uint8x8_t, uint8x8_t, "uabd {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vabdd_f64, f64, f64, f64, "fabd {0:d}, {1:d}, {2:d}");
neon_binary!(vabdq_f16, float16x8_t, float16x8_t, float16x8_t, "fabd {0:v}.8h, {1:v}.8h, {2:v}.8h", "fp16");
neon_binary!(vabdq_f32, float32x4_t, float32x4_t, float32x4_t, "fabd {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vabdq_f64, float64x2_t, float64x2_t, float64x2_t, "fabd {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vabdq_s16, int16x8_t, int16x8_t, int16x8_t, "sabd {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vabdq_s32, int32x4_t, int32x4_t, int32x4_t, "sabd {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vabdq_s8, int8x16_t, int8x16_t, int8x16_t, "sabd {0:v}.16b, {1:v}.16b, {2:v}.16b");
neon_binary!(vabdq_u16, uint16x8_t, uint16x8_t, uint16x8_t, "uabd {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vabdq_u32, uint32x4_t, uint32x4_t, uint32x4_t, "uabd {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vabdq_u8, uint8x16_t, uint8x16_t, uint8x16_t, "uabd {0:v}.16b, {1:v}.16b, {2:v}.16b");
neon_binary!(vabds_f32, f32, f32, f32, "fabd {0:s}, {1:s}, {2:s}");

neon_binary!(vabdl_high_s16, int16x8_t, int16x8_t, int32x4_t, "sabdl2 {0:v}.4s, {1:v}.8h, {2:v}.8h");
neon_binary!(vabdl_high_s32, int32x4_t, int32x4_t, int64x2_t, "sabdl2 {0:v}.2d, {1:v}.4s, {2:v}.4s");
neon_binary!(vabdl_high_s8, int8x16_t, int8x16_t, int16x8_t, "sabdl2 {0:v}.8h, {1:v}.16b, {2:v}.16b");
neon_binary!(vabdl_high_u16, uint16x8_t, uint16x8_t, uint32x4_t, "uabdl2 {0:v}.4s, {1:v}.8h, {2:v}.8h");
neon_binary!(vabdl_high_u32, uint32x4_t, uint32x4_t, uint64x2_t, "uabdl2 {0:v}.2d, {1:v}.4s, {2:v}.4s");
neon_binary!(vabdl_high_u8, uint8x16_t, uint8x16_t, uint16x8_t, "uabdl2 {0:v}.8h, {1:v}.16b, {2:v}.16b");
neon_binary!(vabdl_s16, int16x4_t, int16x4_t, int32x4_t, "sabdl {0:v}.4s, {1:v}.4h, {2:v}.4h");
neon_binary!(vabdl_s32, int32x2_t, int32x2_t, int64x2_t, "sabdl {0:v}.2d, {1:v}.2s, {2:v}.2s");
neon_binary!(vabdl_s8, int8x8_t, int8x8_t, int16x8_t, "sabdl {0:v}.8h, {1:v}.8b, {2:v}.8b");
neon_binary!(vabdl_u16, uint16x4_t, uint16x4_t, uint32x4_t, "uabdl {0:v}.4s, {1:v}.4h, {2:v}.4h");
neon_binary!(vabdl_u32, uint32x2_t, uint32x2_t, uint64x2_t, "uabdl {0:v}.2d, {1:v}.2s, {2:v}.2s");
neon_binary!(vabdl_u8, uint8x8_t, uint8x8_t, uint16x8_t, "uabdl {0:v}.8h, {1:v}.8b, {2:v}.8b");

narrow_high!(vaddhn_high_s16, int8x8_t, int8x16_t, a: int16x8_t, b: int16x8_t;
    "addhn2 {0:v}.16b, {2:v}.8h, {3:v}.8h");
narrow_high!(vaddhn_high_s32, int16x4_t, int16x8_t, a: int32x4_t, b: int32x4_t;
    "addhn2 {0:v}.8h, {2:v}.4s, {3:v}.4s");
narrow_high!(vaddhn_high_s64, int32x2_t, int32x4_t, a: int64x2_t, b: int64x2_t;
    "addhn2 {0:v}.4s, {2:v}.2d, {3:v}.2d");
narrow_high!(vaddhn_high_u16, uint8x8_t, uint8x16_t, a: uint16x8_t, b: uint16x8_t;
    "addhn2 {0:v}.16b, {2:v}.8h, {3:v}.8h");
narrow_high!(vaddhn_high_u32, uint16x4_t, uint16x8_t, a: uint32x4_t, b: uint32x4_t;
    "addhn2 {0:v}.8h, {2:v}.4s, {3:v}.4s");
narrow_high!(vaddhn_high_u64, uint32x2_t, uint32x4_t, a: uint64x2_t, b: uint64x2_t;
    "addhn2 {0:v}.4s, {2:v}.2d, {3:v}.2d");
neon_binary!(vaddhn_s16, int16x8_t, int16x8_t, int8x8_t, "addhn {0:v}.8b, {1:v}.8h, {2:v}.8h");
neon_binary!(vaddhn_s32, int32x4_t, int32x4_t, int16x4_t, "addhn {0:v}.4h, {1:v}.4s, {2:v}.4s");
neon_binary!(vaddhn_s64, int64x2_t, int64x2_t, int32x2_t, "addhn {0:v}.2s, {1:v}.2d, {2:v}.2d");
neon_binary!(vaddhn_u16, uint16x8_t, uint16x8_t, uint8x8_t, "addhn {0:v}.8b, {1:v}.8h, {2:v}.8h");
neon_binary!(vaddhn_u32, uint32x4_t, uint32x4_t, uint16x4_t, "addhn {0:v}.4h, {1:v}.4s, {2:v}.4s");
neon_binary!(vaddhn_u64, uint64x2_t, uint64x2_t, uint32x2_t, "addhn {0:v}.2s, {1:v}.2d, {2:v}.2d");

neon_binary!(vaddl_high_s16, int16x8_t, int16x8_t, int32x4_t, "saddl2 {0:v}.4s, {1:v}.8h, {2:v}.8h");
neon_binary!(vaddl_high_s32, int32x4_t, int32x4_t, int64x2_t, "saddl2 {0:v}.2d, {1:v}.4s, {2:v}.4s");
neon_binary!(vaddl_high_s8, int8x16_t, int8x16_t, int16x8_t, "saddl2 {0:v}.8h, {1:v}.16b, {2:v}.16b");
neon_binary!(vaddl_high_u16, uint16x8_t, uint16x8_t, uint32x4_t, "uaddl2 {0:v}.4s, {1:v}.8h, {2:v}.8h");
neon_binary!(vaddl_high_u32, uint32x4_t, uint32x4_t, uint64x2_t, "uaddl2 {0:v}.2d, {1:v}.4s, {2:v}.4s");
neon_binary!(vaddl_high_u8, uint8x16_t, uint8x16_t, uint16x8_t, "uaddl2 {0:v}.8h, {1:v}.16b, {2:v}.16b");
neon_binary!(vaddl_s16, int16x4_t, int16x4_t, int32x4_t, "saddl {0:v}.4s, {1:v}.4h, {2:v}.4h");
neon_binary!(vaddl_s32, int32x2_t, int32x2_t, int64x2_t, "saddl {0:v}.2d, {1:v}.2s, {2:v}.2s");
neon_binary!(vaddl_s8, int8x8_t, int8x8_t, int16x8_t, "saddl {0:v}.8h, {1:v}.8b, {2:v}.8b");
neon_binary!(vaddl_u16, uint16x4_t, uint16x4_t, uint32x4_t, "uaddl {0:v}.4s, {1:v}.4h, {2:v}.4h");
neon_binary!(vaddl_u32, uint32x2_t, uint32x2_t, uint64x2_t, "uaddl {0:v}.2d, {1:v}.2s, {2:v}.2s");
neon_binary!(vaddl_u8, uint8x8_t, uint8x8_t, uint16x8_t, "uaddl {0:v}.8h, {1:v}.8b, {2:v}.8b");

neon_unary!(vaddlv_s16, int16x4_t, i32, "saddlv {0:s}, {1:v}.4h");
neon_unary!(vaddlv_s32, int32x2_t, i64, "saddlp {0:v}.1d, {1:v}.2s");
neon_unary!(vaddlv_s8, int8x8_t, i16, "saddlv {0:h}, {1:v}.8b");
neon_unary!(vaddlv_u16, uint16x4_t, u32, "uaddlv {0:s}, {1:v}.4h");
neon_unary!(vaddlv_u32, uint32x2_t, u64, "uaddlp {0:v}.1d, {1:v}.2s");
neon_unary!(vaddlv_u8, uint8x8_t, u16, "uaddlv {0:h}, {1:v}.8b");
neon_unary!(vaddlvq_s16, int16x8_t, i32, "saddlv {0:s}, {1:v}.8h");
neon_unary!(vaddlvq_s32, int32x4_t, i64, "saddlv {0:d}, {1:v}.4s");
neon_unary!(vaddlvq_s8, int8x16_t, i16, "saddlv {0:h}, {1:v}.16b");
neon_unary!(vaddlvq_u16, uint16x8_t, u32, "uaddlv {0:s}, {1:v}.8h");
neon_unary!(vaddlvq_u32, uint32x4_t, u64, "uaddlv {0:d}, {1:v}.4s");

neon_binary!(vaddw_high_s16, int32x4_t, int16x8_t, int32x4_t, "saddw2 {0:v}.4s, {1:v}.4s, {2:v}.8h");
neon_binary!(vaddw_high_s32, int64x2_t, int32x4_t, int64x2_t, "saddw2 {0:v}.2d, {1:v}.2d, {2:v}.4s");
neon_binary!(vaddw_high_s8, int16x8_t, int8x16_t, int16x8_t, "saddw2 {0:v}.8h, {1:v}.8h, {2:v}.16b");
neon_binary!(vaddw_high_u16, uint32x4_t, uint16x8_t, uint32x4_t, "uaddw2 {0:v}.4s, {1:v}.4s, {2:v}.8h");
neon_binary!(vaddw_high_u32, uint64x2_t, uint32x4_t, uint64x2_t, "uaddw2 {0:v}.2d, {1:v}.2d, {2:v}.4s");
neon_binary!(vaddw_s16, int32x4_t, int16x4_t, int32x4_t, "saddw {0:v}.4s, {1:v}.4s, {2:v}.4h");
neon_binary!(vaddw_s32, int64x2_t, int32x2_t, int64x2_t, "saddw {0:v}.2d, {1:v}.2d, {2:v}.2s");
neon_binary!(vaddw_s8, int16x8_t, int8x8_t, int16x8_t, "saddw {0:v}.8h, {1:v}.8h, {2:v}.8b");
neon_binary!(vaddw_u16, uint32x4_t, uint16x4_t, uint32x4_t, "uaddw {0:v}.4s, {1:v}.4s, {2:v}.4h");
neon_binary!(vaddw_u32, uint64x2_t, uint32x2_t, uint64x2_t, "uaddw {0:v}.2d, {1:v}.2d, {2:v}.2s");

neon_binary!(vhadd_s16, int16x4_t, int16x4_t, int16x4_t, "shadd {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vhadd_s32, int32x2_t, int32x2_t, int32x2_t, "shadd {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vhadd_s8, int8x8_t, int8x8_t, int8x8_t, "shadd {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vhadd_u16, uint16x4_t, uint16x4_t, uint16x4_t, "uhadd {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vhadd_u32, uint32x2_t, uint32x2_t, uint32x2_t, "uhadd {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vhadd_u8, uint8x8_t, uint8x8_t, uint8x8_t, "uhadd {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vhaddq_s16, int16x8_t, int16x8_t, int16x8_t, "shadd {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vhaddq_s32, int32x4_t, int32x4_t, int32x4_t, "shadd {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vhaddq_s8, int8x16_t, int8x16_t, int8x16_t, "shadd {0:v}.16b, {1:v}.16b, {2:v}.16b");
neon_binary!(vhaddq_u16, uint16x8_t, uint16x8_t, uint16x8_t, "uhadd {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vhaddq_u32, uint32x4_t, uint32x4_t, uint32x4_t, "uhadd {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vhaddq_u8, uint8x16_t, uint8x16_t, uint8x16_t, "uhadd {0:v}.16b, {1:v}.16b, {2:v}.16b");

neon_binary!(vhsub_s16, int16x4_t, int16x4_t, int16x4_t, "shsub {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vhsub_s32, int32x2_t, int32x2_t, int32x2_t, "shsub {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vhsub_s8, int8x8_t, int8x8_t, int8x8_t, "shsub {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vhsub_u16, uint16x4_t, uint16x4_t, uint16x4_t, "uhsub {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vhsub_u32, uint32x2_t, uint32x2_t, uint32x2_t, "uhsub {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vhsub_u8, uint8x8_t, uint8x8_t, uint8x8_t, "uhsub {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vhsubq_s16, int16x8_t, int16x8_t, int16x8_t, "shsub {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vhsubq_s32, int32x4_t, int32x4_t, int32x4_t, "shsub {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vhsubq_s8, int8x16_t, int8x16_t, int8x16_t, "shsub {0:v}.16b, {1:v}.16b, {2:v}.16b");
neon_binary!(vhsubq_u16, uint16x8_t, uint16x8_t, uint16x8_t, "uhsub {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vhsubq_u32, uint32x4_t, uint32x4_t, uint32x4_t, "uhsub {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vhsubq_u8, uint8x16_t, uint8x16_t, uint8x16_t, "uhsub {0:v}.16b, {1:v}.16b, {2:v}.16b");

neon_unary!(vmovl_high_s16, int16x8_t, int32x4_t, "sshll2 {0:v}.4s, {1:v}.8h, #0");
neon_unary!(vmovl_high_s32, int32x4_t, int64x2_t, "sshll2 {0:v}.2d, {1:v}.4s, #0");
neon_unary!(vmovl_high_s8, int8x16_t, int16x8_t, "sshll2 {0:v}.8h, {1:v}.16b, #0");
neon_unary!(vmovl_high_u16, uint16x8_t, uint32x4_t, "ushll2 {0:v}.4s, {1:v}.8h, #0");
neon_unary!(vmovl_high_u32, uint32x4_t, uint64x2_t, "ushll2 {0:v}.2d, {1:v}.4s, #0");
neon_unary!(vmovl_high_u8, uint8x16_t, uint16x8_t, "ushll2 {0:v}.8h, {1:v}.16b, #0");
neon_unary!(vmovl_s8, int8x8_t, int16x8_t, "sshll {0:v}.8h, {1:v}.8b, #0");
neon_unary!(vmovl_u16, uint16x4_t, uint32x4_t, "ushll {0:v}.4s, {1:v}.4h, #0");
neon_unary!(vmovl_u32, uint32x2_t, uint64x2_t, "ushll {0:v}.2d, {1:v}.2s, #0");
neon_unary!(vmovl_u8, uint8x8_t, uint16x8_t, "ushll {0:v}.8h, {1:v}.8b, #0");

narrow_high!(vmovn_high_s16, int8x8_t, int8x16_t, a: int16x8_t;
    "xtn2 {0:v}.16b, {2:v}.8h");
narrow_high!(vmovn_high_s32, int16x4_t, int16x8_t, a: int32x4_t;
    "xtn2 {0:v}.8h, {2:v}.4s");
narrow_high!(vmovn_high_s64, int32x2_t, int32x4_t, a: int64x2_t;
    "xtn2 {0:v}.4s, {2:v}.2d");
narrow_high!(vmovn_high_u16, uint8x8_t, uint8x16_t, a: uint16x8_t;
    "xtn2 {0:v}.16b, {2:v}.8h");
narrow_high!(vmovn_high_u32, uint16x4_t, uint16x8_t, a: uint32x4_t;
    "xtn2 {0:v}.8h, {2:v}.4s");
narrow_high!(vmovn_high_u64, uint32x2_t, uint32x4_t, a: uint64x2_t;
    "xtn2 {0:v}.4s, {2:v}.2d");
neon_unary!(vmovn_s16, int16x8_t, int8x8_t, "xtn {0:v}.8b, {1:v}.8h");
neon_unary!(vmovn_s32, int32x4_t, int16x4_t, "xtn {0:v}.4h, {1:v}.4s");
neon_unary!(vmovn_s64, int64x2_t, int32x2_t, "xtn {0:v}.2s, {1:v}.2d");
neon_unary!(vmovn_u16, uint16x8_t, uint8x8_t, "xtn {0:v}.8b, {1:v}.8h");
neon_unary!(vmovn_u32, uint32x4_t, uint16x4_t, "xtn {0:v}.4h, {1:v}.4s");

accumulate!(vpadal_s16, int32x2_t, a: int16x4_t;
    "sadalp {0:v}.2s, {1:v}.4h");
accumulate!(vpadal_s32, int64x1_t, a: int32x2_t;
    "sadalp {0:v}.1d, {1:v}.2s");
accumulate!(vpadal_s8, int16x4_t, a: int8x8_t;
    "sadalp {0:v}.4h, {1:v}.8b");
accumulate!(vpadal_u16, uint32x2_t, a: uint16x4_t;
    "uadalp {0:v}.2s, {1:v}.4h");
accumulate!(vpadal_u32, uint64x1_t, a: uint32x2_t;
    "uadalp {0:v}.1d, {1:v}.2s");
accumulate!(vpadal_u8, uint16x4_t, a: uint8x8_t;
    "uadalp {0:v}.4h, {1:v}.8b");
accumulate!(vpadalq_s16, int32x4_t, a: int16x8_t;
    "sadalp {0:v}.4s, {1:v}.8h");
accumulate!(vpadalq_s32, int64x2_t, a: int32x4_t;
    "sadalp {0:v}.2d, {1:v}.4s");
accumulate!(vpadalq_s8, int16x8_t, a: int8x16_t;
    "sadalp {0:v}.8h, {1:v}.16b");
accumulate!(vpadalq_u32, uint64x2_t, a: uint32x4_t;
    "uadalp {0:v}.2d, {1:v}.4s");

neon_unary!(vpaddl_s16, int16x4_t, int32x2_t, "saddlp {0:v}.2s, {1:v}.4h");
neon_unary!(vpaddl_s32, int32x2_t, int64x1_t, "saddlp {0:v}.1d, {1:v}.2s");
neon_unary!(vpaddl_s8, int8x8_t, int16x4_t, "saddlp {0:v}.4h, {1:v}.8b");
neon_unary!(vpaddl_u16, uint16x4_t, uint32x2_t, "uaddlp {0:v}.2s, {1:v}.4h");
neon_unary!(vpaddl_u32, uint32x2_t, uint64x1_t, "uaddlp {0:v}.1d, {1:v}.2s");
neon_unary!(vpaddl_u8, uint8x8_t, uint16x4_t, "uaddlp {0:v}.4h, {1:v}.8b");
neon_unary!(vpaddlq_s16, int16x8_t, int32x4_t, "saddlp {0:v}.4s, {1:v}.8h");
neon_unary!(vpaddlq_s32, int32x4_t, int64x2_t, "saddlp {0:v}.2d, {1:v}.4s");
neon_unary!(vpaddlq_s8, int8x16_t, int16x8_t, "saddlp {0:v}.8h, {1:v}.16b");
neon_unary!(vpaddlq_u16, uint16x8_t, uint32x4_t, "uaddlp {0:v}.4s, {1:v}.8h");
neon_unary!(vpaddlq_u32, uint32x4_t, uint64x2_t, "uaddlp {0:v}.2d, {1:v}.4s");

neon_binary!(vqadd_s16, int16x4_t, int16x4_t, int16x4_t, "sqadd {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vqadd_s32, int32x2_t, int32x2_t, int32x2_t, "sqadd {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vqadd_s64, int64x1_t, int64x1_t, int64x1_t, "sqadd {0:d}, {1:d}, {2:d}");
neon_binary!(vqadd_s8, int8x8_t, int8x8_t, int8x8_t, "sqadd {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vqadd_u16, uint16x4_t, uint16x4_t, uint16x4_t, "uqadd {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vqadd_u32, uint32x2_t, uint32x2_t, uint32x2_t, "uqadd {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vqadd_u64, uint64x1_t, uint64x1_t, uint64x1_t, "uqadd {0:d}, {1:d}, {2:d}");
neon_binary!(vqadd_u8, uint8x8_t, uint8x8_t, uint8x8_t, "uqadd {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vqaddb_s8, i8, i8, i8, "sqadd {0:b}, {1:b}, {2:b}");
neon_binary!(vqaddb_u8, u8, u8, u8, "uqadd {0:b}, {1:b}, {2:b}");
neon_binary!(vqaddd_s64, i64, i64, i64, "sqadd {0:d}, {1:d}, {2:d}");
neon_binary!(vqaddd_u64, u64, u64, u64, "uqadd {0:d}, {1:d}, {2:d}");
neon_binary!(vqaddh_s16, i16, i16, i16, "sqadd {0:h}, {1:h}, {2:h}");
neon_binary!(vqaddh_u16, u16, u16, u16, "uqadd {0:h}, {1:h}, {2:h}");
neon_binary!(vqadds_s32, i32, i32, i32, "sqadd {0:s}, {1:s}, {2:s}");
neon_binary!(vqadds_u32, u32, u32, u32, "uqadd {0:s}, {1:s}, {2:s}");

narrow_high!(vqmovn_high_s16, int8x8_t, int8x16_t, a: int16x8_t;
    "sqxtn2 {0:v}.16b, {2:v}.8h");
narrow_high!(vqmovn_high_s32, int16x4_t, int16x8_t, a: int32x4_t;
    "sqxtn2 {0:v}.8h, {2:v}.4s");
narrow_high!(vqmovn_high_s64, int32x2_t, int32x4_t, a: int64x2_t;
    "sqxtn2 {0:v}.4s, {2:v}.2d");
narrow_high!(vqmovn_high_u16, uint8x8_t, uint8x16_t, a: uint16x8_t;
    "uqxtn2 {0:v}.16b, {2:v}.8h");
narrow_high!(vqmovn_high_u32, uint16x4_t, uint16x8_t, a: uint32x4_t;
    "uqxtn2 {0:v}.8h, {2:v}.4s");
narrow_high!(vqmovn_high_u64, uint32x2_t, uint32x4_t, a: uint64x2_t;
    "uqxtn2 {0:v}.4s, {2:v}.2d");
neon_unary!(vqmovn_s64, int64x2_t, int32x2_t, "sqxtn {0:v}.2s, {1:v}.2d");
neon_unary!(vqmovn_u32, uint32x4_t, uint16x4_t, "uqxtn {0:v}.4h, {1:v}.4s");
neon_unary!(vqmovn_u64, uint64x2_t, uint32x2_t, "uqxtn {0:v}.2s, {1:v}.2d");
neon_unary!(vqmovnd_s64, i64, i32, "sqxtn {0:s}, {1:d}");
neon_unary!(vqmovnd_u64, u64, u32, "uqxtn {0:s}, {1:d}");
neon_unary!(vqmovnh_s16, i16, i8, "sqxtn {0:b}, {1:h}");
neon_unary!(vqmovnh_u16, u16, u8, "uqxtn {0:b}, {1:h}");
neon_unary!(vqmovns_s32, i32, i16, "sqxtn {0:h}, {1:s}");
neon_unary!(vqmovns_u32, u32, u16, "uqxtn {0:h}, {1:s}");

narrow_high!(vqmovun_high_s16, uint8x8_t, uint8x16_t, a: int16x8_t;
    "sqxtun2 {0:v}.16b, {2:v}.8h");
narrow_high!(vqmovun_high_s32, uint16x4_t, uint16x8_t, a: int32x4_t;
    "sqxtun2 {0:v}.8h, {2:v}.4s");
narrow_high!(vqmovun_high_s64, uint32x2_t, uint32x4_t, a: int64x2_t;
    "sqxtun2 {0:v}.4s, {2:v}.2d");
neon_unary!(vqmovun_s64, int64x2_t, uint32x2_t, "sqxtun {0:v}.2s, {1:v}.2d");
neon_unary!(vqmovund_s64, i64, u32, "sqxtun {0:s}, {1:d}");
neon_unary!(vqmovunh_s16, i16, u8, "sqxtun {0:b}, {1:h}");
neon_unary!(vqmovuns_s32, i32, u16, "sqxtun {0:h}, {1:s}");

neon_binary!(vqsub_s16, int16x4_t, int16x4_t, int16x4_t, "sqsub {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vqsub_s32, int32x2_t, int32x2_t, int32x2_t, "sqsub {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vqsub_s64, int64x1_t, int64x1_t, int64x1_t, "sqsub {0:d}, {1:d}, {2:d}");
neon_binary!(vqsub_s8, int8x8_t, int8x8_t, int8x8_t, "sqsub {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vqsub_u16, uint16x4_t, uint16x4_t, uint16x4_t, "uqsub {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vqsub_u32, uint32x2_t, uint32x2_t, uint32x2_t, "uqsub {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vqsub_u64, uint64x1_t, uint64x1_t, uint64x1_t, "uqsub {0:d}, {1:d}, {2:d}");
neon_binary!(vqsub_u8, uint8x8_t, uint8x8_t, uint8x8_t, "uqsub {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vqsubb_s8, i8, i8, i8, "sqsub {0:b}, {1:b}, {2:b}");
neon_binary!(vqsubb_u8, u8, u8, u8, "uqsub {0:b}, {1:b}, {2:b}");
neon_binary!(vqsubd_s64, i64, i64, i64, "sqsub {0:d}, {1:d}, {2:d}");
neon_binary!(vqsubd_u64, u64, u64, u64, "uqsub {0:d}, {1:d}, {2:d}");
neon_binary!(vqsubh_s16, i16, i16, i16, "sqsub {0:h}, {1:h}, {2:h}");
neon_binary!(vqsubh_u16, u16, u16, u16, "uqsub {0:h}, {1:h}, {2:h}");
neon_binary!(vqsubs_s32, i32, i32, i32, "sqsub {0:s}, {1:s}, {2:s}");
neon_binary!(vqsubs_u32, u32, u32, u32, "uqsub {0:s}, {1:s}, {2:s}");

narrow_high!(vraddhn_high_s16, int8x8_t, int8x16_t, a: int16x8_t, b: int16x8_t;
    "raddhn2 {0:v}.16b, {2:v}.8h, {3:v}.8h");
narrow_high!(vraddhn_high_s32, int16x4_t, int16x8_t, a: int32x4_t, b: int32x4_t;
    "raddhn2 {0:v}.8h, {2:v}.4s, {3:v}.4s");
narrow_high!(vraddhn_high_s64, int32x2_t, int32x4_t, a: int64x2_t, b: int64x2_t;
    "raddhn2 {0:v}.4s, {2:v}.2d, {3:v}.2d");
narrow_high!(vraddhn_high_u16, uint8x8_t, uint8x16_t, a: uint16x8_t, b: uint16x8_t;
    "raddhn2 {0:v}.16b, {2:v}.8h, {3:v}.8h");
narrow_high!(vraddhn_high_u32, uint16x4_t, uint16x8_t, a: uint32x4_t, b: uint32x4_t;
    "raddhn2 {0:v}.8h, {2:v}.4s, {3:v}.4s");
narrow_high!(vraddhn_high_u64, uint32x2_t, uint32x4_t, a: uint64x2_t, b: uint64x2_t;
    "raddhn2 {0:v}.4s, {2:v}.2d, {3:v}.2d");
neon_binary!(vraddhn_s16, int16x8_t, int16x8_t, int8x8_t, "raddhn {0:v}.8b, {1:v}.8h, {2:v}.8h");
neon_binary!(vraddhn_s32, int32x4_t, int32x4_t, int16x4_t, "raddhn {0:v}.4h, {1:v}.4s, {2:v}.4s");
neon_binary!(vraddhn_s64, int64x2_t, int64x2_t, int32x2_t, "raddhn {0:v}.2s, {1:v}.2d, {2:v}.2d");
neon_binary!(vraddhn_u16, uint16x8_t, uint16x8_t, uint8x8_t, "raddhn {0:v}.8b, {1:v}.8h, {2:v}.8h");
neon_binary!(vraddhn_u32, uint32x4_t, uint32x4_t, uint16x4_t, "raddhn {0:v}.4h, {1:v}.4s, {2:v}.4s");
neon_binary!(vraddhn_u64, uint64x2_t, uint64x2_t, uint32x2_t, "raddhn {0:v}.2s, {1:v}.2d, {2:v}.2d");

neon_binary!(vrhadd_s16, int16x4_t, int16x4_t, int16x4_t, "srhadd {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vrhadd_s32, int32x2_t, int32x2_t, int32x2_t, "srhadd {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vrhadd_s8, int8x8_t, int8x8_t, int8x8_t, "srhadd {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vrhadd_u16, uint16x4_t, uint16x4_t, uint16x4_t, "urhadd {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vrhadd_u32, uint32x2_t, uint32x2_t, uint32x2_t, "urhadd {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vrhadd_u8, uint8x8_t, uint8x8_t, uint8x8_t, "urhadd {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vrhaddq_s16, int16x8_t, int16x8_t, int16x8_t, "srhadd {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vrhaddq_s32, int32x4_t, int32x4_t, int32x4_t, "srhadd {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vrhaddq_s8, int8x16_t, int8x16_t, int8x16_t, "srhadd {0:v}.16b, {1:v}.16b, {2:v}.16b");
neon_binary!(vrhaddq_u16, uint16x8_t, uint16x8_t, uint16x8_t, "urhadd {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vrhaddq_u32, uint32x4_t, uint32x4_t, uint32x4_t, "urhadd {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vrhaddq_u8, uint8x16_t, uint8x16_t, uint8x16_t, "urhadd {0:v}.16b, {1:v}.16b, {2:v}.16b");

narrow_high!(vrsubhn_high_s16, int8x8_t, int8x16_t, a: int16x8_t, b: int16x8_t;
    "rsubhn2 {0:v}.16b, {2:v}.8h, {3:v}.8h");
narrow_high!(vrsubhn_high_s32, int16x4_t, int16x8_t, a: int32x4_t, b: int32x4_t;
    "rsubhn2 {0:v}.8h, {2:v}.4s, {3:v}.4s");
narrow_high!(vrsubhn_high_s64, int32x2_t, int32x4_t, a: int64x2_t, b: int64x2_t;
    "rsubhn2 {0:v}.4s, {2:v}.2d, {3:v}.2d");
narrow_high!(vrsubhn_high_u16, uint8x8_t, uint8x16_t, a: uint16x8_t, b: uint16x8_t;
    "rsubhn2 {0:v}.16b, {2:v}.8h, {3:v}.8h");
narrow_high!(vrsubhn_high_u32, uint16x4_t, uint16x8_t, a: uint32x4_t, b: uint32x4_t;
    "rsubhn2 {0:v}.8h, {2:v}.4s, {3:v}.4s");
narrow_high!(vrsubhn_high_u64, uint32x2_t, uint32x4_t, a: uint64x2_t, b: uint64x2_t;
    "rsubhn2 {0:v}.4s, {2:v}.2d, {3:v}.2d");
neon_binary!(vrsubhn_s16, int16x8_t, int16x8_t, int8x8_t, "rsubhn {0:v}.8b, {1:v}.8h, {2:v}.8h");
neon_binary!(vrsubhn_s32, int32x4_t, int32x4_t, int16x4_t, "rsubhn {0:v}.4h, {1:v}.4s, {2:v}.4s");
neon_binary!(vrsubhn_s64, int64x2_t, int64x2_t, int32x2_t, "rsubhn {0:v}.2s, {1:v}.2d, {2:v}.2d");
neon_binary!(vrsubhn_u16, uint16x8_t, uint16x8_t, uint8x8_t, "rsubhn {0:v}.8b, {1:v}.8h, {2:v}.8h");
neon_binary!(vrsubhn_u32, uint32x4_t, uint32x4_t, uint16x4_t, "rsubhn {0:v}.4h, {1:v}.4s, {2:v}.4s");
neon_binary!(vrsubhn_u64, uint64x2_t, uint64x2_t, uint32x2_t, "rsubhn {0:v}.2s, {1:v}.2d, {2:v}.2d");

narrow_high!(vsubhn_high_s16, int8x8_t, int8x16_t, a: int16x8_t, b: int16x8_t;
    "subhn2 {0:v}.16b, {2:v}.8h, {3:v}.8h");
narrow_high!(vsubhn_high_s32, int16x4_t, int16x8_t, a: int32x4_t, b: int32x4_t;
    "subhn2 {0:v}.8h, {2:v}.4s, {3:v}.4s");
narrow_high!(vsubhn_high_s64, int32x2_t, int32x4_t, a: int64x2_t, b: int64x2_t;
    "subhn2 {0:v}.4s, {2:v}.2d, {3:v}.2d");
narrow_high!(vsubhn_high_u16, uint8x8_t, uint8x16_t, a: uint16x8_t, b: uint16x8_t;
    "subhn2 {0:v}.16b, {2:v}.8h, {3:v}.8h");
narrow_high!(vsubhn_high_u32, uint16x4_t, uint16x8_t, a: uint32x4_t, b: uint32x4_t;
    "subhn2 {0:v}.8h, {2:v}.4s, {3:v}.4s");
narrow_high!(vsubhn_high_u64, uint32x2_t, uint32x4_t, a: uint64x2_t, b: uint64x2_t;
    "subhn2 {0:v}.4s, {2:v}.2d, {3:v}.2d");
neon_binary!(vsubhn_s16, int16x8_t, int16x8_t, int8x8_t, "subhn {0:v}.8b, {1:v}.8h, {2:v}.8h");
neon_binary!(vsubhn_s32, int32x4_t, int32x4_t, int16x4_t, "subhn {0:v}.4h, {1:v}.4s, {2:v}.4s");
neon_binary!(vsubhn_s64, int64x2_t, int64x2_t, int32x2_t, "subhn {0:v}.2s, {1:v}.2d, {2:v}.2d");
neon_binary!(vsubhn_u16, uint16x8_t, uint16x8_t, uint8x8_t, "subhn {0:v}.8b, {1:v}.8h, {2:v}.8h");
neon_binary!(vsubhn_u32, uint32x4_t, uint32x4_t, uint16x4_t, "subhn {0:v}.4h, {1:v}.4s, {2:v}.4s");
neon_binary!(vsubhn_u64, uint64x2_t, uint64x2_t, uint32x2_t, "subhn {0:v}.2s, {1:v}.2d, {2:v}.2d");

neon_binary!(vsubl_high_s16, int16x8_t, int16x8_t, int32x4_t, "ssubl2 {0:v}.4s, {1:v}.8h, {2:v}.8h");
neon_binary!(vsubl_high_s32, int32x4_t, int32x4_t, int64x2_t, "ssubl2 {0:v}.2d, {1:v}.4s, {2:v}.4s");
neon_binary!(vsubl_high_s8, int8x16_t, int8x16_t, int16x8_t, "ssubl2 {0:v}.8h, {1:v}.16b, {2:v}.16b");
neon_binary!(vsubl_high_u16, uint16x8_t, uint16x8_t, uint32x4_t, "usubl2 {0:v}.4s, {1:v}.8h, {2:v}.8h");
neon_binary!(vsubl_high_u32, uint32x4_t, uint32x4_t, uint64x2_t, "usubl2 {0:v}.2d, {1:v}.4s, {2:v}.4s");
neon_binary!(vsubl_high_u8, uint8x16_t, uint8x16_t, uint16x8_t, "usubl2 {0:v}.8h, {1:v}.16b, {2:v}.16b");
neon_binary!(vsubl_s16, int16x4_t, int16x4_t, int32x4_t, "ssubl {0:v}.4s, {1:v}.4h, {2:v}.4h");
neon_binary!(vsubl_s32, int32x2_t, int32x2_t, int64x2_t, "ssubl {0:v}.2d, {1:v}.2s, {2:v}.2s");
neon_binary!(vsubl_s8, int8x8_t, int8x8_t, int16x8_t, "ssubl {0:v}.8h, {1:v}.8b, {2:v}.8b");
neon_binary!(vsubl_u16, uint16x4_t, uint16x4_t, uint32x4_t, "usubl {0:v}.4s, {1:v}.4h, {2:v}.4h");
neon_binary!(vsubl_u32, uint32x2_t, uint32x2_t, uint64x2_t, "usubl {0:v}.2d, {1:v}.2s, {2:v}.2s");
neon_binary!(vsubl_u8, uint8x8_t, uint8x8_t, uint16x8_t, "usubl {0:v}.8h, {1:v}.8b, {2:v}.8b");

neon_binary!(vsubw_high_s16, int32x4_t, int16x8_t, int32x4_t, "ssubw2 {0:v}.4s, {1:v}.4s, {2:v}.8h");
neon_binary!(vsubw_high_s32, int64x2_t, int32x4_t, int64x2_t, "ssubw2 {0:v}.2d, {1:v}.2d, {2:v}.4s");
neon_binary!(vsubw_high_s8, int16x8_t, int8x16_t, int16x8_t, "ssubw2 {0:v}.8h, {1:v}.8h, {2:v}.16b");
neon_binary!(vsubw_high_u16, uint32x4_t, uint16x8_t, uint32x4_t, "usubw2 {0:v}.4s, {1:v}.4s, {2:v}.8h");
neon_binary!(vsubw_high_u32, uint64x2_t, uint32x4_t, uint64x2_t, "usubw2 {0:v}.2d, {1:v}.2d, {2:v}.4s");
neon_binary!(vsubw_high_u8, uint16x8_t, uint8x16_t, uint16x8_t, "usubw2 {0:v}.8h, {1:v}.8h, {2:v}.16b");
neon_binary!(vsubw_s16, int32x4_t, int16x4_t, int32x4_t, "ssubw {0:v}.4s, {1:v}.4s, {2:v}.4h");
neon_binary!(vsubw_s32, int64x2_t, int32x2_t, int64x2_t, "ssubw {0:v}.2d, {1:v}.2d, {2:v}.2s");
neon_binary!(vsubw_s8, int16x8_t, int8x8_t, int16x8_t, "ssubw {0:v}.8h, {1:v}.8h, {2:v}.8b");
neon_binary!(vsubw_u16, uint32x4_t, uint16x4_t, uint32x4_t, "usubw {0:v}.4s, {1:v}.4s, {2:v}.4h");
neon_binary!(vsubw_u32, uint64x2_t, uint32x2_t, uint64x2_t, "usubw {0:v}.2d, {1:v}.2d, {2:v}.2s");
neon_binary!(vsubw_u8, uint16x8_t, uint8x8_t, uint16x8_t, "usubw {0:v}.8h, {1:v}.8h, {2:v}.8b");
