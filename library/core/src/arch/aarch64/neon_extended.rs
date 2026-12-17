//! Dot products, widening floating-point accumulation and SHA-3 primitives.
use super::*;

macro_rules! accumulate_vector {
    ($name:ident, $acc:ty, $lhs:ty, $rhs:ty, $feature:literal, $op:literal) => {
        #[inline]
        #[target_feature(enable = $feature)]
        pub fn $name(mut acc: $acc, left: $lhs, right: $rhs) -> $acc {
            // SAFETY: the instruction updates the accumulator register.
            unsafe {
                crate::arch::asm!($op, inout(vreg) acc, in(vreg) left, in(vreg) right,
                                  options(nomem, nostack));
            }
            acc
        }
    };
}

macro_rules! accumulate_lane {
    ($name:ident, $acc:ty, $lhs:ty, $rhs:ty, $feature:literal, $op:literal) => {
        #[rustc_legacy_const_generics(3)]
        #[inline]
        #[target_feature(enable = $feature)]
        pub fn $name<const LANE: i32>(mut acc: $acc, left: $lhs, right: $rhs) -> $acc {
            // SAFETY: the lane is checked and the indexed source is in V0.
            unsafe {
                crate::arch::asm!($op, inout(vreg) acc, in(vreg) left, lane = const LANE,
                                  in("v0") right, options(nomem, nostack));
            }
            acc
        }
    };
}

macro_rules! sha3_op {
    ($name:ident, $vector:ty, $first:literal, $second:literal) => {
        #[inline]
        #[target_feature(enable = "neon,sha3")]
        pub fn $name(a: $vector, b: $vector, c: $vector) -> $vector {
            let result;
            // SAFETY: the early output keeps every input live for both
            // instructions, which use only SIMD registers.
            unsafe {
                crate::arch::asm!($first, $second, out(vreg) result, in(vreg) a, in(vreg) b,
                                  in(vreg) c, options(nomem, nostack));
            }
            result
        }
    };
}

/// XORs each lane with its corresponding lane of `b` rotated left one bit.
#[inline]
#[target_feature(enable = "neon,sha3")]
pub fn vrax1q_u64(a: uint64x2_t, b: uint64x2_t) -> uint64x2_t {
    let result;
    // SAFETY: the early output keeps both inputs live for every instruction.
    unsafe {
        crate::arch::asm!("add {0:v}.2d, {2:v}.2d, {2:v}.2d", "sri {0:v}.2d, {2:v}.2d, #63", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b", out(vreg) result, in(vreg) a, in(vreg) b,
                         options(nomem, nostack));
    }
    result
}

/// XORs pairs of lanes and rotates each result right by the immediate.
#[rustc_legacy_const_generics(2)]
#[inline]
#[target_feature(enable = "neon,sha3")]
pub fn vxarq_u64<const IMM6: i32>(a: uint64x2_t, b: uint64x2_t) -> uint64x2_t {
    let both = veorq_u64(a, b);
    let result;
    // Rotating by nothing inserts no bits.
    // SAFETY: the early output keeps the input live for both instructions.
    unsafe {
        crate::arch::asm!("shl {0:v}.2d, {1:v}.2d, #{2}", "sri {0:v}.2d, {1:v}.2d, #{3}", out(vreg) result, in(vreg) both, const (64 - IMM6) % 64,
                         const if IMM6 == 0 { 64 } else { IMM6 },
                         options(nomem, nostack));
    }
    result
}

sha3_op!(vbcaxq_s16, int16x8_t,
    "bic {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(vbcaxq_s32, int32x4_t,
    "bic {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(vbcaxq_s64, int64x2_t,
    "bic {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(vbcaxq_s8, int8x16_t,
    "bic {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(vbcaxq_u16, uint16x8_t,
    "bic {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(vbcaxq_u32, uint32x4_t,
    "bic {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(vbcaxq_u64, uint64x2_t,
    "bic {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(vbcaxq_u8, uint8x16_t,
    "bic {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
accumulate_lane!(
    vdot_lane_s32, int32x2_t, int8x8_t, int8x8_t,
    "neon,dotprod", "sdot {0:v}.2s, {1:v}.8b, v0.4b[{lane}]"
);
accumulate_lane!(
    vdot_lane_u32, uint32x2_t, uint8x8_t, uint8x8_t,
    "neon,dotprod", "udot {0:v}.2s, {1:v}.8b, v0.4b[{lane}]"
);
accumulate_lane!(
    vdot_laneq_s32, int32x2_t, int8x8_t, int8x16_t,
    "neon,dotprod", "sdot {0:v}.2s, {1:v}.8b, v0.4b[{lane}]"
);
accumulate_lane!(
    vdot_laneq_u32, uint32x2_t, uint8x8_t, uint8x16_t,
    "neon,dotprod", "udot {0:v}.2s, {1:v}.8b, v0.4b[{lane}]"
);
accumulate_vector!(
    vdot_s32, int32x2_t, int8x8_t, int8x8_t,
    "neon,dotprod", "sdot {0:v}.2s, {1:v}.8b, {2:v}.8b"
);
accumulate_vector!(
    vdot_u32, uint32x2_t, uint8x8_t, uint8x8_t,
    "neon,dotprod", "udot {0:v}.2s, {1:v}.8b, {2:v}.8b"
);
accumulate_lane!(
    vdotq_lane_s32, int32x4_t, int8x16_t, int8x8_t,
    "neon,dotprod", "sdot {0:v}.4s, {1:v}.16b, v0.4b[{lane}]"
);
accumulate_lane!(
    vdotq_lane_u32, uint32x4_t, uint8x16_t, uint8x8_t,
    "neon,dotprod", "udot {0:v}.4s, {1:v}.16b, v0.4b[{lane}]"
);
accumulate_lane!(
    vdotq_laneq_s32, int32x4_t, int8x16_t, int8x16_t,
    "neon,dotprod", "sdot {0:v}.4s, {1:v}.16b, v0.4b[{lane}]"
);
accumulate_lane!(
    vdotq_laneq_u32, uint32x4_t, uint8x16_t, uint8x16_t,
    "neon,dotprod", "udot {0:v}.4s, {1:v}.16b, v0.4b[{lane}]"
);
accumulate_vector!(
    vdotq_s32, int32x4_t, int8x16_t, int8x16_t,
    "neon,dotprod", "sdot {0:v}.4s, {1:v}.16b, {2:v}.16b"
);
accumulate_vector!(
    vdotq_u32, uint32x4_t, uint8x16_t, uint8x16_t,
    "neon,dotprod", "udot {0:v}.4s, {1:v}.16b, {2:v}.16b"
);
sha3_op!(veor3q_s16, int16x8_t,
    "eor {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(veor3q_s32, int32x4_t,
    "eor {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(veor3q_s64, int64x2_t,
    "eor {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(veor3q_s8, int8x16_t,
    "eor {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(veor3q_u16, uint16x8_t,
    "eor {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(veor3q_u32, uint32x4_t,
    "eor {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(veor3q_u64, uint64x2_t,
    "eor {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
sha3_op!(veor3q_u8, uint8x16_t,
    "eor {0:v}.16b, {2:v}.16b, {3:v}.16b", "eor {0:v}.16b, {0:v}.16b, {1:v}.16b");
accumulate_vector!(
    vfmlal_high_f16, float32x2_t, float16x4_t, float16x4_t,
    "neon,fp16,fhm", "fmlal2 {0:v}.2s, {1:v}.2h, {2:v}.2h"
);
accumulate_lane!(
    vfmlal_lane_high_f16, float32x2_t, float16x4_t, float16x4_t,
    "neon,fp16,fhm", "fmlal2 {0:v}.2s, {1:v}.2h, v0.h[{lane}]"
);
accumulate_lane!(
    vfmlal_lane_low_f16, float32x2_t, float16x4_t, float16x4_t,
    "neon,fp16,fhm", "fmlal {0:v}.2s, {1:v}.2h, v0.h[{lane}]"
);
accumulate_lane!(
    vfmlal_laneq_high_f16, float32x2_t, float16x4_t, float16x8_t,
    "neon,fp16,fhm", "fmlal2 {0:v}.2s, {1:v}.2h, v0.h[{lane}]"
);
accumulate_lane!(
    vfmlal_laneq_low_f16, float32x2_t, float16x4_t, float16x8_t,
    "neon,fp16,fhm", "fmlal {0:v}.2s, {1:v}.2h, v0.h[{lane}]"
);
accumulate_vector!(
    vfmlal_low_f16, float32x2_t, float16x4_t, float16x4_t,
    "neon,fp16,fhm", "fmlal {0:v}.2s, {1:v}.2h, {2:v}.2h"
);
accumulate_vector!(
    vfmlalq_high_f16, float32x4_t, float16x8_t, float16x8_t,
    "neon,fp16,fhm", "fmlal2 {0:v}.4s, {1:v}.4h, {2:v}.4h"
);
accumulate_lane!(
    vfmlalq_lane_high_f16, float32x4_t, float16x8_t, float16x4_t,
    "neon,fp16,fhm", "fmlal2 {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_lane!(
    vfmlalq_lane_low_f16, float32x4_t, float16x8_t, float16x4_t,
    "neon,fp16,fhm", "fmlal {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_lane!(
    vfmlalq_laneq_high_f16, float32x4_t, float16x8_t, float16x8_t,
    "neon,fp16,fhm", "fmlal2 {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_lane!(
    vfmlalq_laneq_low_f16, float32x4_t, float16x8_t, float16x8_t,
    "neon,fp16,fhm", "fmlal {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_vector!(
    vfmlalq_low_f16, float32x4_t, float16x8_t, float16x8_t,
    "neon,fp16,fhm", "fmlal {0:v}.4s, {1:v}.4h, {2:v}.4h"
);
accumulate_vector!(
    vfmlsl_high_f16, float32x2_t, float16x4_t, float16x4_t,
    "neon,fp16,fhm", "fmlsl2 {0:v}.2s, {1:v}.2h, {2:v}.2h"
);
accumulate_lane!(
    vfmlsl_lane_high_f16, float32x2_t, float16x4_t, float16x4_t,
    "neon,fp16,fhm", "fmlsl2 {0:v}.2s, {1:v}.2h, v0.h[{lane}]"
);
accumulate_lane!(
    vfmlsl_lane_low_f16, float32x2_t, float16x4_t, float16x4_t,
    "neon,fp16,fhm", "fmlsl {0:v}.2s, {1:v}.2h, v0.h[{lane}]"
);
accumulate_lane!(
    vfmlsl_laneq_high_f16, float32x2_t, float16x4_t, float16x8_t,
    "neon,fp16,fhm", "fmlsl2 {0:v}.2s, {1:v}.2h, v0.h[{lane}]"
);
accumulate_lane!(
    vfmlsl_laneq_low_f16, float32x2_t, float16x4_t, float16x8_t,
    "neon,fp16,fhm", "fmlsl {0:v}.2s, {1:v}.2h, v0.h[{lane}]"
);
accumulate_vector!(
    vfmlsl_low_f16, float32x2_t, float16x4_t, float16x4_t,
    "neon,fp16,fhm", "fmlsl {0:v}.2s, {1:v}.2h, {2:v}.2h"
);
accumulate_vector!(
    vfmlslq_high_f16, float32x4_t, float16x8_t, float16x8_t,
    "neon,fp16,fhm", "fmlsl2 {0:v}.4s, {1:v}.4h, {2:v}.4h"
);
accumulate_lane!(
    vfmlslq_lane_high_f16, float32x4_t, float16x8_t, float16x4_t,
    "neon,fp16,fhm", "fmlsl2 {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_lane!(
    vfmlslq_lane_low_f16, float32x4_t, float16x8_t, float16x4_t,
    "neon,fp16,fhm", "fmlsl {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_lane!(
    vfmlslq_laneq_high_f16, float32x4_t, float16x8_t, float16x8_t,
    "neon,fp16,fhm", "fmlsl2 {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_lane!(
    vfmlslq_laneq_low_f16, float32x4_t, float16x8_t, float16x8_t,
    "neon,fp16,fhm", "fmlsl {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_vector!(
    vfmlslq_low_f16, float32x4_t, float16x8_t, float16x8_t,
    "neon,fp16,fhm", "fmlsl {0:v}.4s, {1:v}.4h, {2:v}.4h"
);
