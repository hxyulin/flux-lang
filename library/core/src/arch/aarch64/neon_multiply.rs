//! AArch64 products and multiply-accumulate operations.
use super::*;

macro_rules! accumulate_product {
    ($name:ident, $acc:ty, $lhs:ty, $rhs:ty, $features:literal, $op:literal) => {
        #[inline]
        #[target_feature(enable = $features)]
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

macro_rules! combine_product {
    ($name:ident, $acc:ty, $lhs:ty, $rhs:ty, $features:literal, $($op:literal),+) => {
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name(acc: $acc, left: $lhs, right: $rhs) -> $acc {
            let result;
            // SAFETY: the early output keeps every input live for both
            // instructions when a separate multiply and add are required.
            unsafe {
                crate::arch::asm!($($op),+, out(vreg) result, in(vreg) acc, in(vreg) left,
                                  in(vreg) right, options(nomem, nostack));
            }
            result
        }
    };
}

// The by-element forms for halfword lanes can address only V0–V15 as
// their indexed register, so bind that operand to V0 for all lane widths.
macro_rules! multiply_element {
    ($name:ident $(<const $lane:ident : $position:literal>)?,
     $lhs:ty, $rhs:ty, $output:ty, $features:literal, $op:literal) => {
        $(#[rustc_legacy_const_generics($position)])?
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name $(<const $lane: i32>)?(left: $lhs, right: $rhs) -> $output {
            let result;
            // SAFETY: the indexed operand is in V0 and its lane is checked.
            unsafe {
                crate::arch::asm!($op, lateout(vreg) result, in(vreg) left,
                                  $(lane = const $lane,)? in("v0") right, options(nomem, nostack));
            }
            result
        }
    };
}

macro_rules! accumulate_element {
    ($name:ident $(<const $lane:ident : $position:literal>)?,
     $acc:ty, $lhs:ty, $rhs:ty, $features:literal, $op:literal) => {
        $(#[rustc_legacy_const_generics($position)])?
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name $(<const $lane: i32>)?(mut acc: $acc, left: $lhs, right: $rhs) -> $acc {
            // SAFETY: the lane is checked and the only write is to acc.
            unsafe {
                crate::arch::asm!($op, inout(vreg) acc, in(vreg) left,
                                  $(lane = const $lane,)? in("v0") right, options(nomem, nostack));
            }
            acc
        }
    };
}

macro_rules! combine_element {
    ($name:ident $(<const $lane:ident : $position:literal>)?,
     $acc:ty, $lhs:ty, $rhs:ty, $features:literal, $multiply:literal, $combine:literal) => {
        $(#[rustc_legacy_const_generics($position)])?
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name $(<const $lane: i32>)?(acc: $acc, left: $lhs, right: $rhs) -> $acc {
            let result;
            // SAFETY: the early output keeps the accumulator and lane source
            // intact until the instruction that consumes each input.
            unsafe {
                crate::arch::asm!($multiply, $combine, out(vreg) result, in(vreg) acc, in(vreg) left,
                                  $(lane = const $lane,)? in("v0") right, options(nomem, nostack));
            }
            result
        }
    };
}

accumulate_product!(
    vfma_f16, float16x4_t, float16x4_t, float16x4_t,
    "neon,fp16",
    "fmla {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
accumulate_product!(
    vfma_f32, float32x2_t, float32x2_t, float32x2_t,
    "neon",
    "fmla {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
combine_product!(vfma_f64, float64x1_t, float64x1_t, float64x1_t, "neon", "fmadd {0:d}, {2:d}, {3:d}, {1:d}");
accumulate_element!(
    vfma_lane_f16<const LANE: 3>, float16x4_t, float16x4_t, float16x4_t,
    "neon,fp16",
    "fmla {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vfma_lane_f32<const LANE: 3>, float32x2_t, float32x2_t, float32x2_t,
    "neon",
    "fmla {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vfma_lane_f64<const LANE: 3>, float64x1_t, float64x1_t, float64x1_t,
    "neon",
    "fmla {0:d}, {1:d}, v0.d[{lane}]"
);
accumulate_element!(
    vfma_laneq_f16<const LANE: 3>, float16x4_t, float16x4_t, float16x8_t,
    "neon,fp16",
    "fmla {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vfma_laneq_f32<const LANE: 3>, float32x2_t, float32x2_t, float32x4_t,
    "neon",
    "fmla {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vfma_laneq_f64<const LANE: 3>, float64x1_t, float64x1_t, float64x2_t,
    "neon",
    "fmla {0:d}, {1:d}, v0.d[{lane}]"
);
accumulate_element!(vfma_n_f32, float32x2_t, float32x2_t, f32, "neon", "fmla {0:v}.2s, {1:v}.2s, v0.s[0]");
accumulate_element!(vfma_n_f64, float64x1_t, float64x1_t, f64, "neon", "fmla {0:d}, {1:d}, v0.d[0]");
accumulate_element!(
    vfmad_lane_f64<const LANE: 3>, f64, f64, float64x1_t,
    "neon",
    "fmla {0:d}, {1:d}, v0.d[{lane}]"
);
accumulate_element!(
    vfmad_laneq_f64<const LANE: 3>, f64, f64, float64x2_t,
    "neon",
    "fmla {0:d}, {1:d}, v0.d[{lane}]"
);
accumulate_product!(
    vfmaq_f16, float16x8_t, float16x8_t, float16x8_t,
    "neon,fp16",
    "fmla {0:v}.8h, {1:v}.8h, {2:v}.8h"
);
accumulate_element!(
    vfmaq_lane_f16<const LANE: 3>, float16x8_t, float16x8_t, float16x4_t,
    "neon,fp16",
    "fmla {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vfmaq_lane_f64<const LANE: 3>, float64x2_t, float64x2_t, float64x1_t,
    "neon",
    "fmla {0:v}.2d, {1:v}.2d, v0.d[{lane}]"
);
accumulate_element!(
    vfmaq_laneq_f16<const LANE: 3>, float16x8_t, float16x8_t, float16x8_t,
    "neon,fp16",
    "fmla {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(vfmaq_n_f32, float32x4_t, float32x4_t, f32, "neon", "fmla {0:v}.4s, {1:v}.4s, v0.s[0]");
accumulate_element!(vfmaq_n_f64, float64x2_t, float64x2_t, f64, "neon", "fmla {0:v}.2d, {1:v}.2d, v0.d[0]");
accumulate_element!(
    vfmas_lane_f32<const LANE: 3>, f32, f32, float32x2_t,
    "neon",
    "fmla {0:s}, {1:s}, v0.s[{lane}]"
);
accumulate_element!(
    vfmas_laneq_f32<const LANE: 3>, f32, f32, float32x4_t,
    "neon",
    "fmla {0:s}, {1:s}, v0.s[{lane}]"
);

accumulate_product!(
    vfms_f16, float16x4_t, float16x4_t, float16x4_t,
    "neon,fp16",
    "fmls {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
accumulate_product!(
    vfms_f32, float32x2_t, float32x2_t, float32x2_t,
    "neon",
    "fmls {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
combine_product!(vfms_f64, float64x1_t, float64x1_t, float64x1_t, "neon", "fmsub {0:d}, {2:d}, {3:d}, {1:d}");
accumulate_element!(
    vfms_lane_f16<const LANE: 3>, float16x4_t, float16x4_t, float16x4_t,
    "neon,fp16",
    "fmls {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vfms_lane_f32<const LANE: 3>, float32x2_t, float32x2_t, float32x2_t,
    "neon",
    "fmls {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vfms_lane_f64<const LANE: 3>, float64x1_t, float64x1_t, float64x1_t,
    "neon",
    "fmls {0:d}, {1:d}, v0.d[{lane}]"
);
accumulate_element!(
    vfms_laneq_f16<const LANE: 3>, float16x4_t, float16x4_t, float16x8_t,
    "neon,fp16",
    "fmls {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vfms_laneq_f32<const LANE: 3>, float32x2_t, float32x2_t, float32x4_t,
    "neon",
    "fmls {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vfms_laneq_f64<const LANE: 3>, float64x1_t, float64x1_t, float64x2_t,
    "neon",
    "fmls {0:d}, {1:d}, v0.d[{lane}]"
);
accumulate_element!(vfms_n_f32, float32x2_t, float32x2_t, f32, "neon", "fmls {0:v}.2s, {1:v}.2s, v0.s[0]");
accumulate_element!(vfms_n_f64, float64x1_t, float64x1_t, f64, "neon", "fmls {0:d}, {1:d}, v0.d[0]");
accumulate_element!(
    vfmsd_lane_f64<const LANE: 3>, f64, f64, float64x1_t,
    "neon",
    "fmls {0:d}, {1:d}, v0.d[{lane}]"
);
accumulate_element!(
    vfmsd_laneq_f64<const LANE: 3>, f64, f64, float64x2_t,
    "neon",
    "fmls {0:d}, {1:d}, v0.d[{lane}]"
);
accumulate_product!(
    vfmsq_f16, float16x8_t, float16x8_t, float16x8_t,
    "neon,fp16",
    "fmls {0:v}.8h, {1:v}.8h, {2:v}.8h"
);
accumulate_element!(
    vfmsq_lane_f16<const LANE: 3>, float16x8_t, float16x8_t, float16x4_t,
    "neon,fp16",
    "fmls {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vfmsq_lane_f32<const LANE: 3>, float32x4_t, float32x4_t, float32x2_t,
    "neon",
    "fmls {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vfmsq_lane_f64<const LANE: 3>, float64x2_t, float64x2_t, float64x1_t,
    "neon",
    "fmls {0:v}.2d, {1:v}.2d, v0.d[{lane}]"
);
accumulate_element!(
    vfmsq_laneq_f16<const LANE: 3>, float16x8_t, float16x8_t, float16x8_t,
    "neon,fp16",
    "fmls {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vfmsq_laneq_f32<const LANE: 3>, float32x4_t, float32x4_t, float32x4_t,
    "neon",
    "fmls {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vfmsq_laneq_f64<const LANE: 3>, float64x2_t, float64x2_t, float64x2_t,
    "neon",
    "fmls {0:v}.2d, {1:v}.2d, v0.d[{lane}]"
);
accumulate_element!(vfmsq_n_f32, float32x4_t, float32x4_t, f32, "neon", "fmls {0:v}.4s, {1:v}.4s, v0.s[0]");
accumulate_element!(vfmsq_n_f64, float64x2_t, float64x2_t, f64, "neon", "fmls {0:v}.2d, {1:v}.2d, v0.d[0]");
accumulate_element!(
    vfmss_lane_f32<const LANE: 3>, f32, f32, float32x2_t,
    "neon",
    "fmls {0:s}, {1:s}, v0.s[{lane}]"
);
accumulate_element!(
    vfmss_laneq_f32<const LANE: 3>, f32, f32, float32x4_t,
    "neon",
    "fmls {0:s}, {1:s}, v0.s[{lane}]"
);

combine_product!(
    vmla_f32, float32x2_t, float32x2_t, float32x2_t,
    "neon",
    "fmul {0:v}.2s, {2:v}.2s, {3:v}.2s",
    "fadd {0:v}.2s, {1:v}.2s, {0:v}.2s"
);
combine_product!(
    vmla_f64, float64x1_t, float64x1_t, float64x1_t,
    "neon",
    "fmul {0:d}, {2:d}, {3:d}",
    "fadd {0:d}, {1:d}, {0:d}"
);
combine_element!(
    vmla_lane_f32<const LANE: 3>, float32x2_t, float32x2_t, float32x2_t,
    "neon",
    "fmul {0:v}.2s, {2:v}.2s, v0.s[{lane}]",
    "fadd {0:v}.2s, {1:v}.2s, {0:v}.2s"
);
accumulate_element!(
    vmla_lane_s16<const LANE: 3>, int16x4_t, int16x4_t, int16x4_t,
    "neon",
    "mla {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmla_lane_s32<const LANE: 3>, int32x2_t, int32x2_t, int32x2_t,
    "neon",
    "mla {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vmla_lane_u16<const LANE: 3>, uint16x4_t, uint16x4_t, uint16x4_t,
    "neon",
    "mla {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmla_lane_u32<const LANE: 3>, uint32x2_t, uint32x2_t, uint32x2_t,
    "neon",
    "mla {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
combine_element!(
    vmla_laneq_f32<const LANE: 3>, float32x2_t, float32x2_t, float32x4_t,
    "neon",
    "fmul {0:v}.2s, {2:v}.2s, v0.s[{lane}]",
    "fadd {0:v}.2s, {1:v}.2s, {0:v}.2s"
);
accumulate_element!(
    vmla_laneq_s16<const LANE: 3>, int16x4_t, int16x4_t, int16x8_t,
    "neon",
    "mla {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmla_laneq_s32<const LANE: 3>, int32x2_t, int32x2_t, int32x4_t,
    "neon",
    "mla {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vmla_laneq_u16<const LANE: 3>, uint16x4_t, uint16x4_t, uint16x8_t,
    "neon",
    "mla {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmla_laneq_u32<const LANE: 3>, uint32x2_t, uint32x2_t, uint32x4_t,
    "neon",
    "mla {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
combine_element!(
    vmla_n_f32, float32x2_t, float32x2_t, f32,
    "neon",
    "fmul {0:v}.2s, {2:v}.2s, v0.s[0]",
    "fadd {0:v}.2s, {1:v}.2s, {0:v}.2s"
);
accumulate_element!(vmla_n_s16, int16x4_t, int16x4_t, i16, "neon", "mla {0:v}.4h, {1:v}.4h, v0.h[0]");
accumulate_element!(vmla_n_u16, uint16x4_t, uint16x4_t, u16, "neon", "mla {0:v}.4h, {1:v}.4h, v0.h[0]");
accumulate_element!(vmla_n_u32, uint32x2_t, uint32x2_t, u32, "neon", "mla {0:v}.2s, {1:v}.2s, v0.s[0]");
accumulate_product!(vmla_s16, int16x4_t, int16x4_t, int16x4_t, "neon", "mla {0:v}.4h, {1:v}.4h, {2:v}.4h");
accumulate_product!(vmla_s32, int32x2_t, int32x2_t, int32x2_t, "neon", "mla {0:v}.2s, {1:v}.2s, {2:v}.2s");
accumulate_product!(vmla_s8, int8x8_t, int8x8_t, int8x8_t, "neon", "mla {0:v}.8b, {1:v}.8b, {2:v}.8b");
accumulate_product!(vmla_u16, uint16x4_t, uint16x4_t, uint16x4_t, "neon", "mla {0:v}.4h, {1:v}.4h, {2:v}.4h");
accumulate_product!(vmla_u32, uint32x2_t, uint32x2_t, uint32x2_t, "neon", "mla {0:v}.2s, {1:v}.2s, {2:v}.2s");
accumulate_product!(vmla_u8, uint8x8_t, uint8x8_t, uint8x8_t, "neon", "mla {0:v}.8b, {1:v}.8b, {2:v}.8b");
combine_product!(
    vmlaq_f64, float64x2_t, float64x2_t, float64x2_t,
    "neon",
    "fmul {0:v}.2d, {2:v}.2d, {3:v}.2d",
    "fadd {0:v}.2d, {1:v}.2d, {0:v}.2d"
);
accumulate_element!(
    vmlaq_lane_s16<const LANE: 3>, int16x8_t, int16x8_t, int16x4_t,
    "neon",
    "mla {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlaq_lane_s32<const LANE: 3>, int32x4_t, int32x4_t, int32x2_t,
    "neon",
    "mla {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vmlaq_lane_u16<const LANE: 3>, uint16x8_t, uint16x8_t, uint16x4_t,
    "neon",
    "mla {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlaq_lane_u32<const LANE: 3>, uint32x4_t, uint32x4_t, uint32x2_t,
    "neon",
    "mla {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
combine_element!(
    vmlaq_laneq_f32<const LANE: 3>, float32x4_t, float32x4_t, float32x4_t,
    "neon",
    "fmul {0:v}.4s, {2:v}.4s, v0.s[{lane}]",
    "fadd {0:v}.4s, {1:v}.4s, {0:v}.4s"
);
accumulate_element!(
    vmlaq_laneq_s16<const LANE: 3>, int16x8_t, int16x8_t, int16x8_t,
    "neon",
    "mla {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlaq_laneq_s32<const LANE: 3>, int32x4_t, int32x4_t, int32x4_t,
    "neon",
    "mla {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vmlaq_laneq_u16<const LANE: 3>, uint16x8_t, uint16x8_t, uint16x8_t,
    "neon",
    "mla {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlaq_laneq_u32<const LANE: 3>, uint32x4_t, uint32x4_t, uint32x4_t,
    "neon",
    "mla {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
combine_element!(
    vmlaq_n_f32, float32x4_t, float32x4_t, f32,
    "neon",
    "fmul {0:v}.4s, {2:v}.4s, v0.s[0]",
    "fadd {0:v}.4s, {1:v}.4s, {0:v}.4s"
);
accumulate_element!(vmlaq_n_u16, uint16x8_t, uint16x8_t, u16, "neon", "mla {0:v}.8h, {1:v}.8h, v0.h[0]");
accumulate_element!(vmlaq_n_u32, uint32x4_t, uint32x4_t, u32, "neon", "mla {0:v}.4s, {1:v}.4s, v0.s[0]");
accumulate_product!(vmlaq_s16, int16x8_t, int16x8_t, int16x8_t, "neon", "mla {0:v}.8h, {1:v}.8h, {2:v}.8h");
accumulate_product!(vmlaq_s32, int32x4_t, int32x4_t, int32x4_t, "neon", "mla {0:v}.4s, {1:v}.4s, {2:v}.4s");
accumulate_product!(vmlaq_s8, int8x16_t, int8x16_t, int8x16_t, "neon", "mla {0:v}.16b, {1:v}.16b, {2:v}.16b");
accumulate_product!(
    vmlaq_u16, uint16x8_t, uint16x8_t, uint16x8_t,
    "neon",
    "mla {0:v}.8h, {1:v}.8h, {2:v}.8h"
);
accumulate_product!(
    vmlaq_u32, uint32x4_t, uint32x4_t, uint32x4_t,
    "neon",
    "mla {0:v}.4s, {1:v}.4s, {2:v}.4s"
);
accumulate_product!(
    vmlaq_u8, uint8x16_t, uint8x16_t, uint8x16_t,
    "neon",
    "mla {0:v}.16b, {1:v}.16b, {2:v}.16b"
);

accumulate_element!(
    vmlal_high_lane_s16<const LANE: 3>, int32x4_t, int16x8_t, int16x4_t,
    "neon",
    "smlal2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlal_high_lane_s32<const LANE: 3>, int64x2_t, int32x4_t, int32x2_t,
    "neon",
    "smlal2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vmlal_high_lane_u16<const LANE: 3>, uint32x4_t, uint16x8_t, uint16x4_t,
    "neon",
    "umlal2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlal_high_lane_u32<const LANE: 3>, uint64x2_t, uint32x4_t, uint32x2_t,
    "neon",
    "umlal2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vmlal_high_laneq_s32<const LANE: 3>, int64x2_t, int32x4_t, int32x4_t,
    "neon",
    "smlal2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vmlal_high_laneq_u16<const LANE: 3>, uint32x4_t, uint16x8_t, uint16x8_t,
    "neon",
    "umlal2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlal_high_laneq_u32<const LANE: 3>, uint64x2_t, uint32x4_t, uint32x4_t,
    "neon",
    "umlal2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vmlal_high_n_s16, int32x4_t, int16x8_t, i16,
    "neon",
    "smlal2 {0:v}.4s, {1:v}.8h, v0.h[0]"
);
accumulate_element!(
    vmlal_high_n_s32, int64x2_t, int32x4_t, i32,
    "neon",
    "smlal2 {0:v}.2d, {1:v}.4s, v0.s[0]"
);
accumulate_element!(
    vmlal_high_n_u16, uint32x4_t, uint16x8_t, u16,
    "neon",
    "umlal2 {0:v}.4s, {1:v}.8h, v0.h[0]"
);
accumulate_element!(
    vmlal_high_n_u32, uint64x2_t, uint32x4_t, u32,
    "neon",
    "umlal2 {0:v}.2d, {1:v}.4s, v0.s[0]"
);
accumulate_product!(
    vmlal_high_s32, int64x2_t, int32x4_t, int32x4_t,
    "neon",
    "smlal2 {0:v}.2d, {1:v}.4s, {2:v}.4s"
);
accumulate_product!(
    vmlal_high_s8, int16x8_t, int8x16_t, int8x16_t,
    "neon",
    "smlal2 {0:v}.8h, {1:v}.16b, {2:v}.16b"
);
accumulate_product!(
    vmlal_high_u8, uint16x8_t, uint8x16_t, uint8x16_t,
    "neon",
    "umlal2 {0:v}.8h, {1:v}.16b, {2:v}.16b"
);
accumulate_element!(
    vmlal_lane_s16<const LANE: 3>, int32x4_t, int16x4_t, int16x4_t,
    "neon",
    "smlal {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmlal_lane_s32<const LANE: 3>, int64x2_t, int32x2_t, int32x2_t,
    "neon",
    "smlal {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vmlal_lane_u16<const LANE: 3>, uint32x4_t, uint16x4_t, uint16x4_t,
    "neon",
    "umlal {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmlal_lane_u32<const LANE: 3>, uint64x2_t, uint32x2_t, uint32x2_t,
    "neon",
    "umlal {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vmlal_laneq_s32<const LANE: 3>, int64x2_t, int32x2_t, int32x4_t,
    "neon",
    "smlal {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vmlal_laneq_u16<const LANE: 3>, uint32x4_t, uint16x4_t, uint16x8_t,
    "neon",
    "umlal {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmlal_laneq_u32<const LANE: 3>, uint64x2_t, uint32x2_t, uint32x4_t,
    "neon",
    "umlal {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(vmlal_n_s16, int32x4_t, int16x4_t, i16, "neon", "smlal {0:v}.4s, {1:v}.4h, v0.h[0]");
accumulate_element!(vmlal_n_s32, int64x2_t, int32x2_t, i32, "neon", "smlal {0:v}.2d, {1:v}.2s, v0.s[0]");
accumulate_element!(vmlal_n_u16, uint32x4_t, uint16x4_t, u16, "neon", "umlal {0:v}.4s, {1:v}.4h, v0.h[0]");
accumulate_element!(vmlal_n_u32, uint64x2_t, uint32x2_t, u32, "neon", "umlal {0:v}.2d, {1:v}.2s, v0.s[0]");
accumulate_product!(vmlal_s32, int64x2_t, int32x2_t, int32x2_t, "neon", "smlal {0:v}.2d, {1:v}.2s, {2:v}.2s");
accumulate_product!(vmlal_s8, int16x8_t, int8x8_t, int8x8_t, "neon", "smlal {0:v}.8h, {1:v}.8b, {2:v}.8b");
accumulate_product!(vmlal_u8, uint16x8_t, uint8x8_t, uint8x8_t, "neon", "umlal {0:v}.8h, {1:v}.8b, {2:v}.8b");

combine_product!(
    vmls_f32, float32x2_t, float32x2_t, float32x2_t,
    "neon",
    "fmul {0:v}.2s, {2:v}.2s, {3:v}.2s",
    "fsub {0:v}.2s, {1:v}.2s, {0:v}.2s"
);
combine_product!(
    vmls_f64, float64x1_t, float64x1_t, float64x1_t,
    "neon",
    "fmul {0:d}, {2:d}, {3:d}",
    "fsub {0:d}, {1:d}, {0:d}"
);
combine_element!(
    vmls_lane_f32<const LANE: 3>, float32x2_t, float32x2_t, float32x2_t,
    "neon",
    "fmul {0:v}.2s, {2:v}.2s, v0.s[{lane}]",
    "fsub {0:v}.2s, {1:v}.2s, {0:v}.2s"
);
accumulate_element!(
    vmls_lane_s16<const LANE: 3>, int16x4_t, int16x4_t, int16x4_t,
    "neon",
    "mls {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmls_lane_s32<const LANE: 3>, int32x2_t, int32x2_t, int32x2_t,
    "neon",
    "mls {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vmls_lane_u16<const LANE: 3>, uint16x4_t, uint16x4_t, uint16x4_t,
    "neon",
    "mls {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmls_lane_u32<const LANE: 3>, uint32x2_t, uint32x2_t, uint32x2_t,
    "neon",
    "mls {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
combine_element!(
    vmls_laneq_f32<const LANE: 3>, float32x2_t, float32x2_t, float32x4_t,
    "neon",
    "fmul {0:v}.2s, {2:v}.2s, v0.s[{lane}]",
    "fsub {0:v}.2s, {1:v}.2s, {0:v}.2s"
);
accumulate_element!(
    vmls_laneq_s16<const LANE: 3>, int16x4_t, int16x4_t, int16x8_t,
    "neon",
    "mls {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmls_laneq_s32<const LANE: 3>, int32x2_t, int32x2_t, int32x4_t,
    "neon",
    "mls {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vmls_laneq_u16<const LANE: 3>, uint16x4_t, uint16x4_t, uint16x8_t,
    "neon",
    "mls {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmls_laneq_u32<const LANE: 3>, uint32x2_t, uint32x2_t, uint32x4_t,
    "neon",
    "mls {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
combine_element!(
    vmls_n_f32, float32x2_t, float32x2_t, f32,
    "neon",
    "fmul {0:v}.2s, {2:v}.2s, v0.s[0]",
    "fsub {0:v}.2s, {1:v}.2s, {0:v}.2s"
);
accumulate_element!(vmls_n_s16, int16x4_t, int16x4_t, i16, "neon", "mls {0:v}.4h, {1:v}.4h, v0.h[0]");
accumulate_element!(vmls_n_s32, int32x2_t, int32x2_t, i32, "neon", "mls {0:v}.2s, {1:v}.2s, v0.s[0]");
accumulate_element!(vmls_n_u16, uint16x4_t, uint16x4_t, u16, "neon", "mls {0:v}.4h, {1:v}.4h, v0.h[0]");
accumulate_element!(vmls_n_u32, uint32x2_t, uint32x2_t, u32, "neon", "mls {0:v}.2s, {1:v}.2s, v0.s[0]");
accumulate_product!(vmls_s16, int16x4_t, int16x4_t, int16x4_t, "neon", "mls {0:v}.4h, {1:v}.4h, {2:v}.4h");
accumulate_product!(vmls_s32, int32x2_t, int32x2_t, int32x2_t, "neon", "mls {0:v}.2s, {1:v}.2s, {2:v}.2s");
accumulate_product!(vmls_s8, int8x8_t, int8x8_t, int8x8_t, "neon", "mls {0:v}.8b, {1:v}.8b, {2:v}.8b");
accumulate_product!(vmls_u16, uint16x4_t, uint16x4_t, uint16x4_t, "neon", "mls {0:v}.4h, {1:v}.4h, {2:v}.4h");
accumulate_product!(vmls_u32, uint32x2_t, uint32x2_t, uint32x2_t, "neon", "mls {0:v}.2s, {1:v}.2s, {2:v}.2s");
accumulate_product!(vmls_u8, uint8x8_t, uint8x8_t, uint8x8_t, "neon", "mls {0:v}.8b, {1:v}.8b, {2:v}.8b");
combine_product!(
    vmlsq_f64, float64x2_t, float64x2_t, float64x2_t,
    "neon",
    "fmul {0:v}.2d, {2:v}.2d, {3:v}.2d",
    "fsub {0:v}.2d, {1:v}.2d, {0:v}.2d"
);
combine_element!(
    vmlsq_lane_f32<const LANE: 3>, float32x4_t, float32x4_t, float32x2_t,
    "neon",
    "fmul {0:v}.4s, {2:v}.4s, v0.s[{lane}]",
    "fsub {0:v}.4s, {1:v}.4s, {0:v}.4s"
);
accumulate_element!(
    vmlsq_lane_s16<const LANE: 3>, int16x8_t, int16x8_t, int16x4_t,
    "neon",
    "mls {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlsq_lane_s32<const LANE: 3>, int32x4_t, int32x4_t, int32x2_t,
    "neon",
    "mls {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vmlsq_lane_u16<const LANE: 3>, uint16x8_t, uint16x8_t, uint16x4_t,
    "neon",
    "mls {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlsq_lane_u32<const LANE: 3>, uint32x4_t, uint32x4_t, uint32x2_t,
    "neon",
    "mls {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
combine_element!(
    vmlsq_laneq_f32<const LANE: 3>, float32x4_t, float32x4_t, float32x4_t,
    "neon",
    "fmul {0:v}.4s, {2:v}.4s, v0.s[{lane}]",
    "fsub {0:v}.4s, {1:v}.4s, {0:v}.4s"
);
accumulate_element!(
    vmlsq_laneq_s16<const LANE: 3>, int16x8_t, int16x8_t, int16x8_t,
    "neon",
    "mls {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlsq_laneq_s32<const LANE: 3>, int32x4_t, int32x4_t, int32x4_t,
    "neon",
    "mls {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vmlsq_laneq_u16<const LANE: 3>, uint16x8_t, uint16x8_t, uint16x8_t,
    "neon",
    "mls {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlsq_laneq_u32<const LANE: 3>, uint32x4_t, uint32x4_t, uint32x4_t,
    "neon",
    "mls {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
combine_element!(
    vmlsq_n_f32, float32x4_t, float32x4_t, f32,
    "neon",
    "fmul {0:v}.4s, {2:v}.4s, v0.s[0]",
    "fsub {0:v}.4s, {1:v}.4s, {0:v}.4s"
);
accumulate_element!(vmlsq_n_s16, int16x8_t, int16x8_t, i16, "neon", "mls {0:v}.8h, {1:v}.8h, v0.h[0]");
accumulate_element!(vmlsq_n_s32, int32x4_t, int32x4_t, i32, "neon", "mls {0:v}.4s, {1:v}.4s, v0.s[0]");
accumulate_element!(vmlsq_n_u16, uint16x8_t, uint16x8_t, u16, "neon", "mls {0:v}.8h, {1:v}.8h, v0.h[0]");
accumulate_element!(vmlsq_n_u32, uint32x4_t, uint32x4_t, u32, "neon", "mls {0:v}.4s, {1:v}.4s, v0.s[0]");
accumulate_product!(vmlsq_s16, int16x8_t, int16x8_t, int16x8_t, "neon", "mls {0:v}.8h, {1:v}.8h, {2:v}.8h");
accumulate_product!(vmlsq_s32, int32x4_t, int32x4_t, int32x4_t, "neon", "mls {0:v}.4s, {1:v}.4s, {2:v}.4s");
accumulate_product!(vmlsq_s8, int8x16_t, int8x16_t, int8x16_t, "neon", "mls {0:v}.16b, {1:v}.16b, {2:v}.16b");
accumulate_product!(
    vmlsq_u16, uint16x8_t, uint16x8_t, uint16x8_t,
    "neon",
    "mls {0:v}.8h, {1:v}.8h, {2:v}.8h"
);
accumulate_product!(
    vmlsq_u32, uint32x4_t, uint32x4_t, uint32x4_t,
    "neon",
    "mls {0:v}.4s, {1:v}.4s, {2:v}.4s"
);
accumulate_product!(
    vmlsq_u8, uint8x16_t, uint8x16_t, uint8x16_t,
    "neon",
    "mls {0:v}.16b, {1:v}.16b, {2:v}.16b"
);

accumulate_element!(
    vmlsl_high_lane_s16<const LANE: 3>, int32x4_t, int16x8_t, int16x4_t,
    "neon",
    "smlsl2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlsl_high_lane_s32<const LANE: 3>, int64x2_t, int32x4_t, int32x2_t,
    "neon",
    "smlsl2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vmlsl_high_lane_u16<const LANE: 3>, uint32x4_t, uint16x8_t, uint16x4_t,
    "neon",
    "umlsl2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlsl_high_lane_u32<const LANE: 3>, uint64x2_t, uint32x4_t, uint32x2_t,
    "neon",
    "umlsl2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vmlsl_high_laneq_s16<const LANE: 3>, int32x4_t, int16x8_t, int16x8_t,
    "neon",
    "smlsl2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlsl_high_laneq_s32<const LANE: 3>, int64x2_t, int32x4_t, int32x4_t,
    "neon",
    "smlsl2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vmlsl_high_laneq_u16<const LANE: 3>, uint32x4_t, uint16x8_t, uint16x8_t,
    "neon",
    "umlsl2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vmlsl_high_laneq_u32<const LANE: 3>, uint64x2_t, uint32x4_t, uint32x4_t,
    "neon",
    "umlsl2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vmlsl_high_n_s16, int32x4_t, int16x8_t, i16,
    "neon",
    "smlsl2 {0:v}.4s, {1:v}.8h, v0.h[0]"
);
accumulate_element!(
    vmlsl_high_n_s32, int64x2_t, int32x4_t, i32,
    "neon",
    "smlsl2 {0:v}.2d, {1:v}.4s, v0.s[0]"
);
accumulate_element!(
    vmlsl_high_n_u16, uint32x4_t, uint16x8_t, u16,
    "neon",
    "umlsl2 {0:v}.4s, {1:v}.8h, v0.h[0]"
);
accumulate_element!(
    vmlsl_high_n_u32, uint64x2_t, uint32x4_t, u32,
    "neon",
    "umlsl2 {0:v}.2d, {1:v}.4s, v0.s[0]"
);
accumulate_product!(
    vmlsl_high_s16, int32x4_t, int16x8_t, int16x8_t,
    "neon",
    "smlsl2 {0:v}.4s, {1:v}.8h, {2:v}.8h"
);
accumulate_product!(
    vmlsl_high_s32, int64x2_t, int32x4_t, int32x4_t,
    "neon",
    "smlsl2 {0:v}.2d, {1:v}.4s, {2:v}.4s"
);
accumulate_product!(
    vmlsl_high_s8, int16x8_t, int8x16_t, int8x16_t,
    "neon",
    "smlsl2 {0:v}.8h, {1:v}.16b, {2:v}.16b"
);
accumulate_product!(
    vmlsl_high_u16, uint32x4_t, uint16x8_t, uint16x8_t,
    "neon",
    "umlsl2 {0:v}.4s, {1:v}.8h, {2:v}.8h"
);
accumulate_product!(
    vmlsl_high_u32, uint64x2_t, uint32x4_t, uint32x4_t,
    "neon",
    "umlsl2 {0:v}.2d, {1:v}.4s, {2:v}.4s"
);
accumulate_product!(
    vmlsl_high_u8, uint16x8_t, uint8x16_t, uint8x16_t,
    "neon",
    "umlsl2 {0:v}.8h, {1:v}.16b, {2:v}.16b"
);
accumulate_element!(
    vmlsl_lane_s16<const LANE: 3>, int32x4_t, int16x4_t, int16x4_t,
    "neon",
    "smlsl {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmlsl_lane_s32<const LANE: 3>, int64x2_t, int32x2_t, int32x2_t,
    "neon",
    "smlsl {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vmlsl_lane_u16<const LANE: 3>, uint32x4_t, uint16x4_t, uint16x4_t,
    "neon",
    "umlsl {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmlsl_lane_u32<const LANE: 3>, uint64x2_t, uint32x2_t, uint32x2_t,
    "neon",
    "umlsl {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vmlsl_laneq_s16<const LANE: 3>, int32x4_t, int16x4_t, int16x8_t,
    "neon",
    "smlsl {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmlsl_laneq_s32<const LANE: 3>, int64x2_t, int32x2_t, int32x4_t,
    "neon",
    "smlsl {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vmlsl_laneq_u16<const LANE: 3>, uint32x4_t, uint16x4_t, uint16x8_t,
    "neon",
    "umlsl {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vmlsl_laneq_u32<const LANE: 3>, uint64x2_t, uint32x2_t, uint32x4_t,
    "neon",
    "umlsl {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(vmlsl_n_s16, int32x4_t, int16x4_t, i16, "neon", "smlsl {0:v}.4s, {1:v}.4h, v0.h[0]");
accumulate_element!(vmlsl_n_s32, int64x2_t, int32x2_t, i32, "neon", "smlsl {0:v}.2d, {1:v}.2s, v0.s[0]");
accumulate_element!(vmlsl_n_u16, uint32x4_t, uint16x4_t, u16, "neon", "umlsl {0:v}.4s, {1:v}.4h, v0.h[0]");
accumulate_element!(vmlsl_n_u32, uint64x2_t, uint32x2_t, u32, "neon", "umlsl {0:v}.2d, {1:v}.2s, v0.s[0]");
accumulate_product!(vmlsl_s16, int32x4_t, int16x4_t, int16x4_t, "neon", "smlsl {0:v}.4s, {1:v}.4h, {2:v}.4h");
accumulate_product!(vmlsl_s32, int64x2_t, int32x2_t, int32x2_t, "neon", "smlsl {0:v}.2d, {1:v}.2s, {2:v}.2s");
accumulate_product!(vmlsl_s8, int16x8_t, int8x8_t, int8x8_t, "neon", "smlsl {0:v}.8h, {1:v}.8b, {2:v}.8b");
accumulate_product!(
    vmlsl_u16, uint32x4_t, uint16x4_t, uint16x4_t,
    "neon",
    "umlsl {0:v}.4s, {1:v}.4h, {2:v}.4h"
);
accumulate_product!(
    vmlsl_u32, uint64x2_t, uint32x2_t, uint32x2_t,
    "neon",
    "umlsl {0:v}.2d, {1:v}.2s, {2:v}.2s"
);
accumulate_product!(vmlsl_u8, uint16x8_t, uint8x8_t, uint8x8_t, "neon", "umlsl {0:v}.8h, {1:v}.8b, {2:v}.8b");

multiply_element!(
    vmul_lane_f16<const LANE: 2>, float16x4_t, float16x4_t, float16x4_t,
    "neon,fp16",
    "fmul {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vmul_lane_f64<const LANE: 2>, float64x1_t, float64x1_t, float64x1_t,
    "neon",
    "fmul {0:d}, {1:d}, v0.d[{lane}]"
);
multiply_element!(
    vmul_lane_s16<const LANE: 2>, int16x4_t, int16x4_t, int16x4_t,
    "neon",
    "mul {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vmul_lane_s32<const LANE: 2>, int32x2_t, int32x2_t, int32x2_t,
    "neon",
    "mul {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(
    vmul_lane_u16<const LANE: 2>, uint16x4_t, uint16x4_t, uint16x4_t,
    "neon",
    "mul {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vmul_lane_u32<const LANE: 2>, uint32x2_t, uint32x2_t, uint32x2_t,
    "neon",
    "mul {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(
    vmul_laneq_f16<const LANE: 2>, float16x4_t, float16x8_t, float16x4_t,
    "neon,fp16",
    "fmul {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vmul_laneq_f32<const LANE: 2>, float32x2_t, float32x4_t, float32x2_t,
    "neon",
    "fmul {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(
    vmul_laneq_f64<const LANE: 2>, float64x1_t, float64x2_t, float64x1_t,
    "neon",
    "fmul {0:d}, {1:d}, v0.d[{lane}]"
);
multiply_element!(
    vmul_laneq_s16<const LANE: 2>, int16x4_t, int16x8_t, int16x4_t,
    "neon",
    "mul {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vmul_laneq_s32<const LANE: 2>, int32x2_t, int32x4_t, int32x2_t,
    "neon",
    "mul {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(
    vmul_laneq_u16<const LANE: 2>, uint16x4_t, uint16x8_t, uint16x4_t,
    "neon",
    "mul {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vmul_laneq_u32<const LANE: 2>, uint32x2_t, uint32x4_t, uint32x2_t,
    "neon",
    "mul {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(vmul_n_f32, float32x2_t, f32, float32x2_t, "neon", "fmul {0:v}.2s, {1:v}.2s, v0.s[0]");
multiply_element!(vmul_n_f64, float64x1_t, f64, float64x1_t, "neon", "fmul {0:d}, {1:d}, v0.d[0]");
multiply_element!(vmul_n_s16, int16x4_t, i16, int16x4_t, "neon", "mul {0:v}.4h, {1:v}.4h, v0.h[0]");
multiply_element!(vmul_n_s32, int32x2_t, i32, int32x2_t, "neon", "mul {0:v}.2s, {1:v}.2s, v0.s[0]");
multiply_element!(vmul_n_u16, uint16x4_t, u16, uint16x4_t, "neon", "mul {0:v}.4h, {1:v}.4h, v0.h[0]");
multiply_element!(vmul_n_u32, uint32x2_t, u32, uint32x2_t, "neon", "mul {0:v}.2s, {1:v}.2s, v0.s[0]");
multiply_element!(
    vmuld_lane_f64<const LANE: 2>, f64, float64x1_t, f64,
    "neon",
    "fmul {0:d}, {1:d}, v0.d[{lane}]"
);
multiply_element!(
    vmuld_laneq_f64<const LANE: 2>, f64, float64x2_t, f64,
    "neon",
    "fmul {0:d}, {1:d}, v0.d[{lane}]"
);
multiply_element!(
    vmulq_lane_f16<const LANE: 2>, float16x8_t, float16x4_t, float16x8_t,
    "neon,fp16",
    "fmul {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vmulq_lane_f32<const LANE: 2>, float32x4_t, float32x2_t, float32x4_t,
    "neon",
    "fmul {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vmulq_lane_f64<const LANE: 2>, float64x2_t, float64x1_t, float64x2_t,
    "neon",
    "fmul {0:v}.2d, {1:v}.2d, v0.d[{lane}]"
);
multiply_element!(
    vmulq_lane_s16<const LANE: 2>, int16x8_t, int16x4_t, int16x8_t,
    "neon",
    "mul {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vmulq_lane_s32<const LANE: 2>, int32x4_t, int32x2_t, int32x4_t,
    "neon",
    "mul {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vmulq_lane_u16<const LANE: 2>, uint16x8_t, uint16x4_t, uint16x8_t,
    "neon",
    "mul {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vmulq_lane_u32<const LANE: 2>, uint32x4_t, uint32x2_t, uint32x4_t,
    "neon",
    "mul {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vmulq_laneq_f16<const LANE: 2>, float16x8_t, float16x8_t, float16x8_t,
    "neon,fp16",
    "fmul {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vmulq_laneq_f32<const LANE: 2>, float32x4_t, float32x4_t, float32x4_t,
    "neon",
    "fmul {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vmulq_laneq_f64<const LANE: 2>, float64x2_t, float64x2_t, float64x2_t,
    "neon",
    "fmul {0:v}.2d, {1:v}.2d, v0.d[{lane}]"
);
multiply_element!(
    vmulq_laneq_s16<const LANE: 2>, int16x8_t, int16x8_t, int16x8_t,
    "neon",
    "mul {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vmulq_laneq_s32<const LANE: 2>, int32x4_t, int32x4_t, int32x4_t,
    "neon",
    "mul {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vmulq_laneq_u16<const LANE: 2>, uint16x8_t, uint16x8_t, uint16x8_t,
    "neon",
    "mul {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vmulq_laneq_u32<const LANE: 2>, uint32x4_t, uint32x4_t, uint32x4_t,
    "neon",
    "mul {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(vmulq_n_s16, int16x8_t, i16, int16x8_t, "neon", "mul {0:v}.8h, {1:v}.8h, v0.h[0]");
multiply_element!(vmulq_n_s32, int32x4_t, i32, int32x4_t, "neon", "mul {0:v}.4s, {1:v}.4s, v0.s[0]");
multiply_element!(vmulq_n_u16, uint16x8_t, u16, uint16x8_t, "neon", "mul {0:v}.8h, {1:v}.8h, v0.h[0]");
multiply_element!(vmulq_n_u32, uint32x4_t, u32, uint32x4_t, "neon", "mul {0:v}.4s, {1:v}.4s, v0.s[0]");
multiply_element!(
    vmuls_lane_f32<const LANE: 2>, f32, float32x2_t, f32,
    "neon",
    "fmul {0:s}, {1:s}, v0.s[{lane}]"
);

multiply_element!(
    vmull_high_lane_s16<const LANE: 2>, int16x8_t, int16x4_t, int32x4_t,
    "neon",
    "smull2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vmull_high_lane_s32<const LANE: 2>, int32x4_t, int32x2_t, int64x2_t,
    "neon",
    "smull2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vmull_high_lane_u16<const LANE: 2>, uint16x8_t, uint16x4_t, uint32x4_t,
    "neon",
    "umull2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vmull_high_lane_u32<const LANE: 2>, uint32x4_t, uint32x2_t, uint64x2_t,
    "neon",
    "umull2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vmull_high_laneq_s16<const LANE: 2>, int16x8_t, int16x8_t, int32x4_t,
    "neon",
    "smull2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vmull_high_laneq_s32<const LANE: 2>, int32x4_t, int32x4_t, int64x2_t,
    "neon",
    "smull2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vmull_high_laneq_u16<const LANE: 2>, uint16x8_t, uint16x8_t, uint32x4_t,
    "neon",
    "umull2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vmull_high_laneq_u32<const LANE: 2>, uint32x4_t, uint32x4_t, uint64x2_t,
    "neon",
    "umull2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(vmull_high_n_s16, int16x8_t, i16, int32x4_t, "neon", "smull2 {0:v}.4s, {1:v}.8h, v0.h[0]");
multiply_element!(vmull_high_n_s32, int32x4_t, i32, int64x2_t, "neon", "smull2 {0:v}.2d, {1:v}.4s, v0.s[0]");
multiply_element!(
    vmull_high_n_u16, uint16x8_t, u16, uint32x4_t,
    "neon",
    "umull2 {0:v}.4s, {1:v}.8h, v0.h[0]"
);
multiply_element!(
    vmull_high_n_u32, uint32x4_t, u32, uint64x2_t,
    "neon",
    "umull2 {0:v}.2d, {1:v}.4s, v0.s[0]"
);
neon_binary!(vmull_high_p8, poly8x16_t, poly8x16_t, poly16x8_t, "pmull2 {0:v}.8h, {1:v}.16b, {2:v}.16b");
neon_binary!(vmull_high_s32, int32x4_t, int32x4_t, int64x2_t, "smull2 {0:v}.2d, {1:v}.4s, {2:v}.4s");
neon_binary!(vmull_high_s8, int8x16_t, int8x16_t, int16x8_t, "smull2 {0:v}.8h, {1:v}.16b, {2:v}.16b");
neon_binary!(vmull_high_u16, uint16x8_t, uint16x8_t, uint32x4_t, "umull2 {0:v}.4s, {1:v}.8h, {2:v}.8h");
neon_binary!(vmull_high_u32, uint32x4_t, uint32x4_t, uint64x2_t, "umull2 {0:v}.2d, {1:v}.4s, {2:v}.4s");
neon_binary!(vmull_high_u8, uint8x16_t, uint8x16_t, uint16x8_t, "umull2 {0:v}.8h, {1:v}.16b, {2:v}.16b");
multiply_element!(
    vmull_lane_s16<const LANE: 2>, int16x4_t, int16x4_t, int32x4_t,
    "neon",
    "smull {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vmull_lane_s32<const LANE: 2>, int32x2_t, int32x2_t, int64x2_t,
    "neon",
    "smull {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(
    vmull_lane_u16<const LANE: 2>, uint16x4_t, uint16x4_t, uint32x4_t,
    "neon",
    "umull {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vmull_lane_u32<const LANE: 2>, uint32x2_t, uint32x2_t, uint64x2_t,
    "neon",
    "umull {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(
    vmull_laneq_s16<const LANE: 2>, int16x4_t, int16x8_t, int32x4_t,
    "neon",
    "smull {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vmull_laneq_s32<const LANE: 2>, int32x2_t, int32x4_t, int64x2_t,
    "neon",
    "smull {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(
    vmull_laneq_u16<const LANE: 2>, uint16x4_t, uint16x8_t, uint32x4_t,
    "neon",
    "umull {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vmull_laneq_u32<const LANE: 2>, uint32x2_t, uint32x4_t, uint64x2_t,
    "neon",
    "umull {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(vmull_n_s16, int16x4_t, i16, int32x4_t, "neon", "smull {0:v}.4s, {1:v}.4h, v0.h[0]");
multiply_element!(vmull_n_s32, int32x2_t, i32, int64x2_t, "neon", "smull {0:v}.2d, {1:v}.2s, v0.s[0]");
multiply_element!(vmull_n_u16, uint16x4_t, u16, uint32x4_t, "neon", "umull {0:v}.4s, {1:v}.4h, v0.h[0]");
multiply_element!(vmull_n_u32, uint32x2_t, u32, uint64x2_t, "neon", "umull {0:v}.2d, {1:v}.2s, v0.s[0]");
neon_binary!(vmull_p8, poly8x8_t, poly8x8_t, poly16x8_t, "pmull {0:v}.8h, {1:v}.8b, {2:v}.8b");

neon_binary!(vmulx_f16, float16x4_t, float16x4_t, float16x4_t, "fmulx {0:v}.4h, {1:v}.4h, {2:v}.4h", "fp16");
neon_binary!(vmulx_f32, float32x2_t, float32x2_t, float32x2_t, "fmulx {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vmulx_f64, float64x1_t, float64x1_t, float64x1_t, "fmulx {0:d}, {1:d}, {2:d}");
multiply_element!(
    vmulx_lane_f16<const LANE: 2>, float16x4_t, float16x4_t, float16x4_t,
    "neon,fp16",
    "fmulx {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vmulx_lane_f32<const LANE: 2>, float32x2_t, float32x2_t, float32x2_t,
    "neon",
    "fmulx {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(
    vmulx_lane_f64<const LANE: 2>, float64x1_t, float64x1_t, float64x1_t,
    "neon",
    "fmulx {0:d}, {1:d}, v0.d[{lane}]"
);
multiply_element!(
    vmulx_laneq_f16<const LANE: 2>, float16x4_t, float16x8_t, float16x4_t,
    "neon,fp16",
    "fmulx {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vmulx_laneq_f32<const LANE: 2>, float32x2_t, float32x4_t, float32x2_t,
    "neon",
    "fmulx {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(
    vmulx_laneq_f64<const LANE: 2>, float64x1_t, float64x2_t, float64x1_t,
    "neon",
    "fmulx {0:d}, {1:d}, v0.d[{lane}]"
);
neon_binary!(vmulxd_f64, f64, f64, f64, "fmulx {0:d}, {1:d}, {2:d}");
multiply_element!(
    vmulxd_lane_f64<const LANE: 2>, f64, float64x1_t, f64,
    "neon",
    "fmulx {0:d}, {1:d}, v0.d[{lane}]"
);
multiply_element!(
    vmulxd_laneq_f64<const LANE: 2>, f64, float64x2_t, f64,
    "neon",
    "fmulx {0:d}, {1:d}, v0.d[{lane}]"
);
neon_binary!(vmulxq_f16, float16x8_t, float16x8_t, float16x8_t, "fmulx {0:v}.8h, {1:v}.8h, {2:v}.8h", "fp16");
neon_binary!(vmulxq_f32, float32x4_t, float32x4_t, float32x4_t, "fmulx {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vmulxq_f64, float64x2_t, float64x2_t, float64x2_t, "fmulx {0:v}.2d, {1:v}.2d, {2:v}.2d");
multiply_element!(
    vmulxq_lane_f16<const LANE: 2>, float16x8_t, float16x4_t, float16x8_t,
    "neon,fp16",
    "fmulx {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vmulxq_lane_f32<const LANE: 2>, float32x4_t, float32x2_t, float32x4_t,
    "neon",
    "fmulx {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vmulxq_lane_f64<const LANE: 2>, float64x2_t, float64x1_t, float64x2_t,
    "neon",
    "fmulx {0:v}.2d, {1:v}.2d, v0.d[{lane}]"
);
multiply_element!(
    vmulxq_laneq_f16<const LANE: 2>, float16x8_t, float16x8_t, float16x8_t,
    "neon,fp16",
    "fmulx {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vmulxq_laneq_f32<const LANE: 2>, float32x4_t, float32x4_t, float32x4_t,
    "neon",
    "fmulx {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vmulxq_laneq_f64<const LANE: 2>, float64x2_t, float64x2_t, float64x2_t,
    "neon",
    "fmulx {0:v}.2d, {1:v}.2d, v0.d[{lane}]"
);
neon_binary!(vmulxs_f32, f32, f32, f32, "fmulx {0:s}, {1:s}, {2:s}");
multiply_element!(
    vmulxs_lane_f32<const LANE: 2>, f32, float32x2_t, f32,
    "neon",
    "fmulx {0:s}, {1:s}, v0.s[{lane}]"
);
multiply_element!(
    vmulxs_laneq_f32<const LANE: 2>, f32, float32x4_t, f32,
    "neon",
    "fmulx {0:s}, {1:s}, v0.s[{lane}]"
);

accumulate_element!(
    vqdmlal_high_lane_s16<const LANE: 3>, int32x4_t, int16x8_t, int16x4_t,
    "neon",
    "sqdmlal2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vqdmlal_high_lane_s32<const LANE: 3>, int64x2_t, int32x4_t, int32x2_t,
    "neon",
    "sqdmlal2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vqdmlal_high_laneq_s16<const LANE: 3>, int32x4_t, int16x8_t, int16x8_t,
    "neon",
    "sqdmlal2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vqdmlal_high_laneq_s32<const LANE: 3>, int64x2_t, int32x4_t, int32x4_t,
    "neon",
    "sqdmlal2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vqdmlal_high_n_s16, int32x4_t, int16x8_t, i16,
    "neon",
    "sqdmlal2 {0:v}.4s, {1:v}.8h, v0.h[0]"
);
accumulate_element!(
    vqdmlal_high_n_s32, int64x2_t, int32x4_t, i32,
    "neon",
    "sqdmlal2 {0:v}.2d, {1:v}.4s, v0.s[0]"
);
accumulate_product!(
    vqdmlal_high_s16, int32x4_t, int16x8_t, int16x8_t,
    "neon",
    "sqdmlal2 {0:v}.4s, {1:v}.8h, {2:v}.8h"
);
accumulate_product!(
    vqdmlal_high_s32, int64x2_t, int32x4_t, int32x4_t,
    "neon",
    "sqdmlal2 {0:v}.2d, {1:v}.4s, {2:v}.4s"
);
accumulate_element!(
    vqdmlal_lane_s16<const LANE: 3>, int32x4_t, int16x4_t, int16x4_t,
    "neon",
    "sqdmlal {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vqdmlal_lane_s32<const LANE: 3>, int64x2_t, int32x2_t, int32x2_t,
    "neon",
    "sqdmlal {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vqdmlal_laneq_s16<const LANE: 3>, int32x4_t, int16x4_t, int16x8_t,
    "neon",
    "sqdmlal {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vqdmlal_laneq_s32<const LANE: 3>, int64x2_t, int32x2_t, int32x4_t,
    "neon",
    "sqdmlal {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(vqdmlal_n_s16, int32x4_t, int16x4_t, i16, "neon", "sqdmlal {0:v}.4s, {1:v}.4h, v0.h[0]");
accumulate_element!(vqdmlal_n_s32, int64x2_t, int32x2_t, i32, "neon", "sqdmlal {0:v}.2d, {1:v}.2s, v0.s[0]");
accumulate_product!(
    vqdmlal_s16, int32x4_t, int16x4_t, int16x4_t,
    "neon",
    "sqdmlal {0:v}.4s, {1:v}.4h, {2:v}.4h"
);
accumulate_product!(
    vqdmlal_s32, int64x2_t, int32x2_t, int32x2_t,
    "neon",
    "sqdmlal {0:v}.2d, {1:v}.2s, {2:v}.2s"
);
accumulate_element!(
    vqdmlalh_lane_s16<const LANE: 3>, i32, i16, int16x4_t,
    "neon",
    "sqdmlal {0:s}, {1:h}, v0.h[{lane}]"
);
accumulate_element!(
    vqdmlalh_laneq_s16<const LANE: 3>, i32, i16, int16x8_t,
    "neon",
    "sqdmlal {0:s}, {1:h}, v0.h[{lane}]"
);
accumulate_product!(vqdmlalh_s16, i32, i16, i16, "neon", "sqdmlal {0:s}, {1:h}, {2:h}");
accumulate_element!(
    vqdmlals_lane_s32<const LANE: 3>, i64, i32, int32x2_t,
    "neon",
    "sqdmlal {0:d}, {1:s}, v0.s[{lane}]"
);
accumulate_element!(
    vqdmlals_laneq_s32<const LANE: 3>, i64, i32, int32x4_t,
    "neon",
    "sqdmlal {0:d}, {1:s}, v0.s[{lane}]"
);
accumulate_product!(vqdmlals_s32, i64, i32, i32, "neon", "sqdmlal {0:d}, {1:s}, {2:s}");

accumulate_element!(
    vqdmlsl_high_lane_s16<const LANE: 3>, int32x4_t, int16x8_t, int16x4_t,
    "neon",
    "sqdmlsl2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vqdmlsl_high_lane_s32<const LANE: 3>, int64x2_t, int32x4_t, int32x2_t,
    "neon",
    "sqdmlsl2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vqdmlsl_high_laneq_s16<const LANE: 3>, int32x4_t, int16x8_t, int16x8_t,
    "neon",
    "sqdmlsl2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vqdmlsl_high_laneq_s32<const LANE: 3>, int64x2_t, int32x4_t, int32x4_t,
    "neon",
    "sqdmlsl2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vqdmlsl_high_n_s16, int32x4_t, int16x8_t, i16,
    "neon",
    "sqdmlsl2 {0:v}.4s, {1:v}.8h, v0.h[0]"
);
accumulate_element!(
    vqdmlsl_high_n_s32, int64x2_t, int32x4_t, i32,
    "neon",
    "sqdmlsl2 {0:v}.2d, {1:v}.4s, v0.s[0]"
);
accumulate_product!(
    vqdmlsl_high_s16, int32x4_t, int16x8_t, int16x8_t,
    "neon",
    "sqdmlsl2 {0:v}.4s, {1:v}.8h, {2:v}.8h"
);
accumulate_product!(
    vqdmlsl_high_s32, int64x2_t, int32x4_t, int32x4_t,
    "neon",
    "sqdmlsl2 {0:v}.2d, {1:v}.4s, {2:v}.4s"
);
accumulate_element!(
    vqdmlsl_lane_s16<const LANE: 3>, int32x4_t, int16x4_t, int16x4_t,
    "neon",
    "sqdmlsl {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vqdmlsl_lane_s32<const LANE: 3>, int64x2_t, int32x2_t, int32x2_t,
    "neon",
    "sqdmlsl {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vqdmlsl_laneq_s16<const LANE: 3>, int32x4_t, int16x4_t, int16x8_t,
    "neon",
    "sqdmlsl {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vqdmlsl_laneq_s32<const LANE: 3>, int64x2_t, int32x2_t, int32x4_t,
    "neon",
    "sqdmlsl {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(vqdmlsl_n_s16, int32x4_t, int16x4_t, i16, "neon", "sqdmlsl {0:v}.4s, {1:v}.4h, v0.h[0]");
accumulate_element!(vqdmlsl_n_s32, int64x2_t, int32x2_t, i32, "neon", "sqdmlsl {0:v}.2d, {1:v}.2s, v0.s[0]");
accumulate_product!(
    vqdmlsl_s16, int32x4_t, int16x4_t, int16x4_t,
    "neon",
    "sqdmlsl {0:v}.4s, {1:v}.4h, {2:v}.4h"
);
accumulate_product!(
    vqdmlsl_s32, int64x2_t, int32x2_t, int32x2_t,
    "neon",
    "sqdmlsl {0:v}.2d, {1:v}.2s, {2:v}.2s"
);
accumulate_element!(
    vqdmlslh_lane_s16<const LANE: 3>, i32, i16, int16x4_t,
    "neon",
    "sqdmlsl {0:s}, {1:h}, v0.h[{lane}]"
);
accumulate_element!(
    vqdmlslh_laneq_s16<const LANE: 3>, i32, i16, int16x8_t,
    "neon",
    "sqdmlsl {0:s}, {1:h}, v0.h[{lane}]"
);
accumulate_product!(vqdmlslh_s16, i32, i16, i16, "neon", "sqdmlsl {0:s}, {1:h}, {2:h}");
accumulate_element!(
    vqdmlsls_lane_s32<const LANE: 3>, i64, i32, int32x2_t,
    "neon",
    "sqdmlsl {0:d}, {1:s}, v0.s[{lane}]"
);
accumulate_element!(
    vqdmlsls_laneq_s32<const LANE: 3>, i64, i32, int32x4_t,
    "neon",
    "sqdmlsl {0:d}, {1:s}, v0.s[{lane}]"
);
accumulate_product!(vqdmlsls_s32, i64, i32, i32, "neon", "sqdmlsl {0:d}, {1:s}, {2:s}");

multiply_element!(
    vqdmulh_lane_s16<const LANE: 2>, int16x4_t, int16x4_t, int16x4_t,
    "neon",
    "sqdmulh {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vqdmulh_lane_s32<const LANE: 2>, int32x2_t, int32x2_t, int32x2_t,
    "neon",
    "sqdmulh {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(
    vqdmulh_laneq_s16<const LANE: 2>, int16x4_t, int16x8_t, int16x4_t,
    "neon",
    "sqdmulh {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vqdmulh_laneq_s32<const LANE: 2>, int32x2_t, int32x4_t, int32x2_t,
    "neon",
    "sqdmulh {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(vqdmulh_n_s16, int16x4_t, i16, int16x4_t, "neon", "sqdmulh {0:v}.4h, {1:v}.4h, v0.h[0]");
neon_binary!(vqdmulh_s16, int16x4_t, int16x4_t, int16x4_t, "sqdmulh {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vqdmulh_s32, int32x2_t, int32x2_t, int32x2_t, "sqdmulh {0:v}.2s, {1:v}.2s, {2:v}.2s");
multiply_element!(
    vqdmulhh_lane_s16<const LANE: 2>, i16, int16x4_t, i16,
    "neon",
    "sqdmulh {0:h}, {1:h}, v0.h[{lane}]"
);
multiply_element!(
    vqdmulhh_laneq_s16<const LANE: 2>, i16, int16x8_t, i16,
    "neon",
    "sqdmulh {0:h}, {1:h}, v0.h[{lane}]"
);
neon_binary!(vqdmulhh_s16, i16, i16, i16, "sqdmulh {0:h}, {1:h}, {2:h}");
multiply_element!(
    vqdmulhq_lane_s16<const LANE: 2>, int16x8_t, int16x4_t, int16x8_t,
    "neon",
    "sqdmulh {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vqdmulhq_lane_s32<const LANE: 2>, int32x4_t, int32x2_t, int32x4_t,
    "neon",
    "sqdmulh {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vqdmulhq_laneq_s16<const LANE: 2>, int16x8_t, int16x8_t, int16x8_t,
    "neon",
    "sqdmulh {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vqdmulhq_laneq_s32<const LANE: 2>, int32x4_t, int32x4_t, int32x4_t,
    "neon",
    "sqdmulh {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
neon_binary!(vqdmulhq_s16, int16x8_t, int16x8_t, int16x8_t, "sqdmulh {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vqdmulhq_s32, int32x4_t, int32x4_t, int32x4_t, "sqdmulh {0:v}.4s, {1:v}.4s, {2:v}.4s");
multiply_element!(
    vqdmulhs_lane_s32<const LANE: 2>, i32, int32x2_t, i32,
    "neon",
    "sqdmulh {0:s}, {1:s}, v0.s[{lane}]"
);
multiply_element!(
    vqdmulhs_laneq_s32<const LANE: 2>, i32, int32x4_t, i32,
    "neon",
    "sqdmulh {0:s}, {1:s}, v0.s[{lane}]"
);
neon_binary!(vqdmulhs_s32, i32, i32, i32, "sqdmulh {0:s}, {1:s}, {2:s}");

multiply_element!(
    vqdmull_high_lane_s16<const LANE: 2>, int16x8_t, int16x4_t, int32x4_t,
    "neon",
    "sqdmull2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vqdmull_high_lane_s32<const LANE: 2>, int32x4_t, int32x2_t, int64x2_t,
    "neon",
    "sqdmull2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vqdmull_high_laneq_s16<const LANE: 2>, int16x8_t, int16x8_t, int32x4_t,
    "neon",
    "sqdmull2 {0:v}.4s, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vqdmull_high_laneq_s32<const LANE: 2>, int32x4_t, int32x4_t, int64x2_t,
    "neon",
    "sqdmull2 {0:v}.2d, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vqdmull_high_n_s16, int16x8_t, i16, int32x4_t,
    "neon",
    "sqdmull2 {0:v}.4s, {1:v}.8h, v0.h[0]"
);
multiply_element!(
    vqdmull_high_n_s32, int32x4_t, i32, int64x2_t,
    "neon",
    "sqdmull2 {0:v}.2d, {1:v}.4s, v0.s[0]"
);
neon_binary!(vqdmull_high_s16, int16x8_t, int16x8_t, int32x4_t, "sqdmull2 {0:v}.4s, {1:v}.8h, {2:v}.8h");
neon_binary!(vqdmull_high_s32, int32x4_t, int32x4_t, int64x2_t, "sqdmull2 {0:v}.2d, {1:v}.4s, {2:v}.4s");
multiply_element!(
    vqdmull_lane_s16<const LANE: 2>, int16x4_t, int16x4_t, int32x4_t,
    "neon",
    "sqdmull {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vqdmull_lane_s32<const LANE: 2>, int32x2_t, int32x2_t, int64x2_t,
    "neon",
    "sqdmull {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(
    vqdmull_laneq_s16<const LANE: 2>, int16x4_t, int16x8_t, int32x4_t,
    "neon",
    "sqdmull {0:v}.4s, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vqdmull_laneq_s32<const LANE: 2>, int32x2_t, int32x4_t, int64x2_t,
    "neon",
    "sqdmull {0:v}.2d, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(vqdmull_n_s16, int16x4_t, i16, int32x4_t, "neon", "sqdmull {0:v}.4s, {1:v}.4h, v0.h[0]");
multiply_element!(vqdmull_n_s32, int32x2_t, i32, int64x2_t, "neon", "sqdmull {0:v}.2d, {1:v}.2s, v0.s[0]");
neon_binary!(vqdmull_s16, int16x4_t, int16x4_t, int32x4_t, "sqdmull {0:v}.4s, {1:v}.4h, {2:v}.4h");
neon_binary!(vqdmull_s32, int32x2_t, int32x2_t, int64x2_t, "sqdmull {0:v}.2d, {1:v}.2s, {2:v}.2s");
multiply_element!(
    vqdmullh_lane_s16<const LANE: 2>, i16, int16x4_t, i32,
    "neon",
    "sqdmull {0:s}, {1:h}, v0.h[{lane}]"
);
multiply_element!(
    vqdmullh_laneq_s16<const LANE: 2>, i16, int16x8_t, i32,
    "neon",
    "sqdmull {0:s}, {1:h}, v0.h[{lane}]"
);
neon_binary!(vqdmullh_s16, i16, i16, i32, "sqdmull {0:s}, {1:h}, {2:h}");
multiply_element!(
    vqdmulls_lane_s32<const LANE: 2>, i32, int32x2_t, i64,
    "neon",
    "sqdmull {0:d}, {1:s}, v0.s[{lane}]"
);
multiply_element!(
    vqdmulls_laneq_s32<const LANE: 2>, i32, int32x4_t, i64,
    "neon",
    "sqdmull {0:d}, {1:s}, v0.s[{lane}]"
);
neon_binary!(vqdmulls_s32, i32, i32, i64, "sqdmull {0:d}, {1:s}, {2:s}");

accumulate_element!(
    vqrdmlah_lane_s16<const LANE: 3>, int16x4_t, int16x4_t, int16x4_t,
    "rdm",
    "sqrdmlah {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vqrdmlah_lane_s32<const LANE: 3>, int32x2_t, int32x2_t, int32x2_t,
    "rdm",
    "sqrdmlah {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vqrdmlah_laneq_s16<const LANE: 3>, int16x4_t, int16x4_t, int16x8_t,
    "rdm",
    "sqrdmlah {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vqrdmlah_laneq_s32<const LANE: 3>, int32x2_t, int32x2_t, int32x4_t,
    "rdm",
    "sqrdmlah {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vqrdmlahh_lane_s16<const LANE: 3>, i16, i16, int16x4_t,
    "rdm",
    "sqrdmlah {0:h}, {1:h}, v0.h[{lane}]"
);
accumulate_element!(
    vqrdmlahh_laneq_s16<const LANE: 3>, i16, i16, int16x8_t,
    "rdm",
    "sqrdmlah {0:h}, {1:h}, v0.h[{lane}]"
);
accumulate_product!(vqrdmlahh_s16, i16, i16, i16, "rdm", "sqrdmlah {0:h}, {1:h}, {2:h}");
accumulate_element!(
    vqrdmlahq_lane_s16<const LANE: 3>, int16x8_t, int16x8_t, int16x4_t,
    "rdm",
    "sqrdmlah {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vqrdmlahq_lane_s32<const LANE: 3>, int32x4_t, int32x4_t, int32x2_t,
    "rdm",
    "sqrdmlah {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vqrdmlahq_laneq_s16<const LANE: 3>, int16x8_t, int16x8_t, int16x8_t,
    "rdm",
    "sqrdmlah {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vqrdmlahq_laneq_s32<const LANE: 3>, int32x4_t, int32x4_t, int32x4_t,
    "rdm",
    "sqrdmlah {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vqrdmlahs_lane_s32<const LANE: 3>, i32, i32, int32x2_t,
    "rdm",
    "sqrdmlah {0:s}, {1:s}, v0.s[{lane}]"
);
accumulate_element!(
    vqrdmlahs_laneq_s32<const LANE: 3>, i32, i32, int32x4_t,
    "rdm",
    "sqrdmlah {0:s}, {1:s}, v0.s[{lane}]"
);
accumulate_product!(vqrdmlahs_s32, i32, i32, i32, "rdm", "sqrdmlah {0:s}, {1:s}, {2:s}");

accumulate_element!(
    vqrdmlsh_lane_s16<const LANE: 3>, int16x4_t, int16x4_t, int16x4_t,
    "rdm",
    "sqrdmlsh {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vqrdmlsh_lane_s32<const LANE: 3>, int32x2_t, int32x2_t, int32x2_t,
    "rdm",
    "sqrdmlsh {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vqrdmlsh_laneq_s16<const LANE: 3>, int16x4_t, int16x4_t, int16x8_t,
    "rdm",
    "sqrdmlsh {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
accumulate_element!(
    vqrdmlsh_laneq_s32<const LANE: 3>, int32x2_t, int32x2_t, int32x4_t,
    "rdm",
    "sqrdmlsh {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
accumulate_element!(
    vqrdmlshh_lane_s16<const LANE: 3>, i16, i16, int16x4_t,
    "rdm",
    "sqrdmlsh {0:h}, {1:h}, v0.h[{lane}]"
);
accumulate_element!(
    vqrdmlshh_laneq_s16<const LANE: 3>, i16, i16, int16x8_t,
    "rdm",
    "sqrdmlsh {0:h}, {1:h}, v0.h[{lane}]"
);
accumulate_product!(vqrdmlshh_s16, i16, i16, i16, "rdm", "sqrdmlsh {0:h}, {1:h}, {2:h}");
accumulate_element!(
    vqrdmlshq_lane_s16<const LANE: 3>, int16x8_t, int16x8_t, int16x4_t,
    "rdm",
    "sqrdmlsh {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vqrdmlshq_lane_s32<const LANE: 3>, int32x4_t, int32x4_t, int32x2_t,
    "rdm",
    "sqrdmlsh {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vqrdmlshq_laneq_s16<const LANE: 3>, int16x8_t, int16x8_t, int16x8_t,
    "rdm",
    "sqrdmlsh {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
accumulate_element!(
    vqrdmlshq_laneq_s32<const LANE: 3>, int32x4_t, int32x4_t, int32x4_t,
    "rdm",
    "sqrdmlsh {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
accumulate_element!(
    vqrdmlshs_lane_s32<const LANE: 3>, i32, i32, int32x2_t,
    "rdm",
    "sqrdmlsh {0:s}, {1:s}, v0.s[{lane}]"
);
accumulate_element!(
    vqrdmlshs_laneq_s32<const LANE: 3>, i32, i32, int32x4_t,
    "rdm",
    "sqrdmlsh {0:s}, {1:s}, v0.s[{lane}]"
);
accumulate_product!(vqrdmlshs_s32, i32, i32, i32, "rdm", "sqrdmlsh {0:s}, {1:s}, {2:s}");

multiply_element!(
    vqrdmulh_lane_s16<const LANE: 2>, int16x4_t, int16x4_t, int16x4_t,
    "neon",
    "sqrdmulh {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vqrdmulh_lane_s32<const LANE: 2>, int32x2_t, int32x2_t, int32x2_t,
    "neon",
    "sqrdmulh {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(
    vqrdmulh_laneq_s16<const LANE: 2>, int16x4_t, int16x8_t, int16x4_t,
    "neon",
    "sqrdmulh {0:v}.4h, {1:v}.4h, v0.h[{lane}]"
);
multiply_element!(
    vqrdmulh_laneq_s32<const LANE: 2>, int32x2_t, int32x4_t, int32x2_t,
    "neon",
    "sqrdmulh {0:v}.2s, {1:v}.2s, v0.s[{lane}]"
);
multiply_element!(vqrdmulh_n_s16, int16x4_t, i16, int16x4_t, "neon", "sqrdmulh {0:v}.4h, {1:v}.4h, v0.h[0]");
multiply_element!(vqrdmulh_n_s32, int32x2_t, i32, int32x2_t, "neon", "sqrdmulh {0:v}.2s, {1:v}.2s, v0.s[0]");
multiply_element!(
    vqrdmulhh_lane_s16<const LANE: 2>, i16, int16x4_t, i16,
    "neon",
    "sqrdmulh {0:h}, {1:h}, v0.h[{lane}]"
);
multiply_element!(
    vqrdmulhh_laneq_s16<const LANE: 2>, i16, int16x8_t, i16,
    "neon",
    "sqrdmulh {0:h}, {1:h}, v0.h[{lane}]"
);
neon_binary!(vqrdmulhh_s16, i16, i16, i16, "sqrdmulh {0:h}, {1:h}, {2:h}");
multiply_element!(
    vqrdmulhq_lane_s16<const LANE: 2>, int16x8_t, int16x4_t, int16x8_t,
    "neon",
    "sqrdmulh {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vqrdmulhq_lane_s32<const LANE: 2>, int32x4_t, int32x2_t, int32x4_t,
    "neon",
    "sqrdmulh {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(
    vqrdmulhq_laneq_s16<const LANE: 2>, int16x8_t, int16x8_t, int16x8_t,
    "neon",
    "sqrdmulh {0:v}.8h, {1:v}.8h, v0.h[{lane}]"
);
multiply_element!(
    vqrdmulhq_laneq_s32<const LANE: 2>, int32x4_t, int32x4_t, int32x4_t,
    "neon",
    "sqrdmulh {0:v}.4s, {1:v}.4s, v0.s[{lane}]"
);
multiply_element!(vqrdmulhq_n_s32, int32x4_t, i32, int32x4_t, "neon", "sqrdmulh {0:v}.4s, {1:v}.4s, v0.s[0]");
multiply_element!(
    vqrdmulhs_lane_s32<const LANE: 2>, i32, int32x2_t, i32,
    "neon",
    "sqrdmulh {0:s}, {1:s}, v0.s[{lane}]"
);
multiply_element!(
    vqrdmulhs_laneq_s32<const LANE: 2>, i32, int32x4_t, i32,
    "neon",
    "sqrdmulh {0:s}, {1:s}, v0.s[{lane}]"
);
neon_binary!(vqrdmulhs_s32, i32, i32, i32, "sqrdmulh {0:s}, {1:s}, {2:s}");
