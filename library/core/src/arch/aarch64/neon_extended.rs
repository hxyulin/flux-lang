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

macro_rules! sha3_word {
    (bit_clear_xor, $left:expr, $middle:expr, $right:expr) => {
        $left ^ ($middle & !$right)
    };
    (xor_three, $left:expr, $middle:expr, $right:expr) => {
        $left ^ $middle ^ $right
    };
}

macro_rules! sha3_op {
    ($name:ident, $vector:ty, $op:ident) => {
        #[inline]
        #[target_feature(enable = "neon,sha3")]
        pub fn $name(a: $vector, b: $vector, c: $vector) -> $vector {
            // SAFETY: every source and destination is a 128-bit integer vector.
            unsafe {
                let a: uint64x2_t = crate::mem::transmute(a);
                let b: uint64x2_t = crate::mem::transmute(b);
                let c: uint64x2_t = crate::mem::transmute(c);
                crate::mem::transmute(uint64x2_t([
                    sha3_word!($op, a.0[0], b.0[0], c.0[0]),
                    sha3_word!($op, a.0[1], b.0[1], c.0[1]),
                ]))
            }
        }
    };
}

/// XORs each lane with its corresponding lane of `b` rotated left one bit.
#[inline]
#[target_feature(enable = "neon,sha3")]
pub fn vrax1q_u64(a: uint64x2_t, b: uint64x2_t) -> uint64x2_t {
    uint64x2_t([a.0[0] ^ b.0[0].rotate_left(1), a.0[1] ^ b.0[1].rotate_left(1)])
}

/// XORs pairs of lanes and rotates each result right by the immediate.
#[rustc_legacy_const_generics(2)]
#[inline]
#[target_feature(enable = "neon,sha3")]
pub fn vxarq_u64<const IMM6: i32>(a: uint64x2_t, b: uint64x2_t) -> uint64x2_t {
    uint64x2_t([
        (a.0[0] ^ b.0[0]).rotate_right(IMM6 as u32),
        (a.0[1] ^ b.0[1]).rotate_right(IMM6 as u32),
    ])
}

sha3_op!(vbcaxq_s16, int16x8_t, bit_clear_xor);
sha3_op!(vbcaxq_s32, int32x4_t, bit_clear_xor);
sha3_op!(vbcaxq_s64, int64x2_t, bit_clear_xor);
sha3_op!(vbcaxq_s8, int8x16_t, bit_clear_xor);
sha3_op!(vbcaxq_u16, uint16x8_t, bit_clear_xor);
sha3_op!(vbcaxq_u32, uint32x4_t, bit_clear_xor);
sha3_op!(vbcaxq_u64, uint64x2_t, bit_clear_xor);
sha3_op!(vbcaxq_u8, uint8x16_t, bit_clear_xor);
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
sha3_op!(veor3q_s16, int16x8_t, xor_three);
sha3_op!(veor3q_s32, int32x4_t, xor_three);
sha3_op!(veor3q_s64, int64x2_t, xor_three);
sha3_op!(veor3q_s8, int8x16_t, xor_three);
sha3_op!(veor3q_u16, uint16x8_t, xor_three);
sha3_op!(veor3q_u32, uint32x4_t, xor_three);
sha3_op!(veor3q_u64, uint64x2_t, xor_three);
sha3_op!(veor3q_u8, uint8x16_t, xor_three);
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
