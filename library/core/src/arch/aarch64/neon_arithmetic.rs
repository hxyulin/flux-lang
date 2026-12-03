//! AArch64 vector arithmetic and comparison instructions.
use super::*;

neon_unary!(
    vabs_f16,
    float16x4_t,
    float16x4_t,
    "fabs {0:v}.4h, {1:v}.4h",
    "fp16"
);
neon_unary!(
    vabs_f32,
    float32x2_t,
    float32x2_t,
    "fabs {0:v}.2s, {1:v}.2s"
);
neon_unary!(vabs_f64, float64x1_t, float64x1_t, "fabs {0:d}, {1:d}");
neon_unary!(vabs_s16, int16x4_t, int16x4_t, "abs {0:v}.4h, {1:v}.4h");
neon_unary!(vabs_s32, int32x2_t, int32x2_t, "abs {0:v}.2s, {1:v}.2s");
neon_unary!(vabs_s64, int64x1_t, int64x1_t, "abs {0:d}, {1:d}");
neon_unary!(vabs_s8, int8x8_t, int8x8_t, "abs {0:v}.8b, {1:v}.8b");
neon_unary!(
    vabsq_f16,
    float16x8_t,
    float16x8_t,
    "fabs {0:v}.8h, {1:v}.8h",
    "fp16"
);

neon_binary!(
    vadd_f16,
    float16x4_t,
    float16x4_t,
    float16x4_t,
    "fadd {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(
    vadd_f32,
    float32x2_t,
    float32x2_t,
    float32x2_t,
    "fadd {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vadd_f64,
    float64x1_t,
    float64x1_t,
    float64x1_t,
    "fadd {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vadd_p16,
    poly16x4_t,
    poly16x4_t,
    poly16x4_t,
    "eor {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vadd_p64,
    poly64x1_t,
    poly64x1_t,
    poly64x1_t,
    "eor {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vadd_p8,
    poly8x8_t,
    poly8x8_t,
    poly8x8_t,
    "eor {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vadd_s32,
    int32x2_t,
    int32x2_t,
    int32x2_t,
    "add {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vadd_s64,
    int64x1_t,
    int64x1_t,
    int64x1_t,
    "add {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vadd_s8,
    int8x8_t,
    int8x8_t,
    int8x8_t,
    "add {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vadd_u16,
    uint16x4_t,
    uint16x4_t,
    uint16x4_t,
    "add {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
neon_binary!(
    vadd_u32,
    uint32x2_t,
    uint32x2_t,
    uint32x2_t,
    "add {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vadd_u64,
    uint64x1_t,
    uint64x1_t,
    uint64x1_t,
    "add {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vadd_u8,
    uint8x8_t,
    uint8x8_t,
    uint8x8_t,
    "add {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vaddq_f16,
    float16x8_t,
    float16x8_t,
    float16x8_t,
    "fadd {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
#[inline]
#[target_feature(enable = "neon")]
pub fn vaddq_p128(a: u128, b: u128) -> u128 {
    a ^ b
}
neon_binary!(
    vaddq_p16,
    poly16x8_t,
    poly16x8_t,
    poly16x8_t,
    "eor {0:v}.16b, {1:v}.16b, {2:v}.16b"
);
neon_binary!(
    vaddq_p64,
    poly64x2_t,
    poly64x2_t,
    poly64x2_t,
    "eor {0:v}.16b, {1:v}.16b, {2:v}.16b"
);
neon_binary!(
    vaddq_p8,
    poly8x16_t,
    poly8x16_t,
    poly8x16_t,
    "eor {0:v}.16b, {1:v}.16b, {2:v}.16b"
);

neon_binary!(
    vceq_f16,
    float16x4_t,
    float16x4_t,
    uint16x4_t,
    "fcmeq {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(
    vceq_f32,
    float32x2_t,
    float32x2_t,
    uint32x2_t,
    "fcmeq {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vceq_f64,
    float64x1_t,
    float64x1_t,
    uint64x1_t,
    "fcmeq {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vceq_p64,
    poly64x1_t,
    poly64x1_t,
    uint64x1_t,
    "cmeq {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vceq_p8,
    poly8x8_t,
    poly8x8_t,
    uint8x8_t,
    "cmeq {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vceq_s16,
    int16x4_t,
    int16x4_t,
    uint16x4_t,
    "cmeq {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
neon_binary!(
    vceq_s32,
    int32x2_t,
    int32x2_t,
    uint32x2_t,
    "cmeq {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vceq_s64,
    int64x1_t,
    int64x1_t,
    uint64x1_t,
    "cmeq {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vceq_s8,
    int8x8_t,
    int8x8_t,
    uint8x8_t,
    "cmeq {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vceq_u16,
    uint16x4_t,
    uint16x4_t,
    uint16x4_t,
    "cmeq {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
neon_binary!(
    vceq_u32,
    uint32x2_t,
    uint32x2_t,
    uint32x2_t,
    "cmeq {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vceq_u64,
    uint64x1_t,
    uint64x1_t,
    uint64x1_t,
    "cmeq {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vceqq_f16,
    float16x8_t,
    float16x8_t,
    uint16x8_t,
    "fcmeq {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
neon_binary!(
    vceqq_p64,
    poly64x2_t,
    poly64x2_t,
    uint64x2_t,
    "cmeq {0:v}.2d, {1:v}.2d, {2:v}.2d"
);
neon_binary!(
    vceqq_p8,
    poly8x16_t,
    poly8x16_t,
    uint8x16_t,
    "cmeq {0:v}.16b, {1:v}.16b, {2:v}.16b"
);

neon_unary!(
    vceqz_f16,
    float16x4_t,
    uint16x4_t,
    "fcmeq {0:v}.4h, {1:v}.4h, #0.0",
    "fp16"
);
neon_unary!(
    vceqz_f32,
    float32x2_t,
    uint32x2_t,
    "fcmeq {0:v}.2s, {1:v}.2s, #0.0"
);
neon_unary!(
    vceqz_f64,
    float64x1_t,
    uint64x1_t,
    "fcmeq {0:d}, {1:d}, #0.0"
);
neon_unary!(vceqz_p64, poly64x1_t, uint64x1_t, "cmeq {0:d}, {1:d}, #0");
neon_unary!(
    vceqz_p8,
    poly8x8_t,
    uint8x8_t,
    "cmeq {0:v}.8b, {1:v}.8b, #0"
);
neon_unary!(
    vceqz_s16,
    int16x4_t,
    uint16x4_t,
    "cmeq {0:v}.4h, {1:v}.4h, #0"
);
neon_unary!(
    vceqz_s32,
    int32x2_t,
    uint32x2_t,
    "cmeq {0:v}.2s, {1:v}.2s, #0"
);
neon_unary!(vceqz_s64, int64x1_t, uint64x1_t, "cmeq {0:d}, {1:d}, #0");
neon_unary!(vceqz_s8, int8x8_t, uint8x8_t, "cmeq {0:v}.8b, {1:v}.8b, #0");
neon_unary!(
    vceqz_u16,
    uint16x4_t,
    uint16x4_t,
    "cmeq {0:v}.4h, {1:v}.4h, #0"
);
neon_unary!(
    vceqz_u32,
    uint32x2_t,
    uint32x2_t,
    "cmeq {0:v}.2s, {1:v}.2s, #0"
);
neon_unary!(vceqz_u64, uint64x1_t, uint64x1_t, "cmeq {0:d}, {1:d}, #0");
neon_unary!(
    vceqz_u8,
    uint8x8_t,
    uint8x8_t,
    "cmeq {0:v}.8b, {1:v}.8b, #0"
);
neon_unary!(
    vceqzq_f16,
    float16x8_t,
    uint16x8_t,
    "fcmeq {0:v}.8h, {1:v}.8h, #0.0",
    "fp16"
);
neon_unary!(
    vceqzq_f32,
    float32x4_t,
    uint32x4_t,
    "fcmeq {0:v}.4s, {1:v}.4s, #0.0"
);
neon_unary!(
    vceqzq_f64,
    float64x2_t,
    uint64x2_t,
    "fcmeq {0:v}.2d, {1:v}.2d, #0.0"
);
neon_unary!(
    vceqzq_p64,
    poly64x2_t,
    uint64x2_t,
    "cmeq {0:v}.2d, {1:v}.2d, #0"
);
neon_unary!(
    vceqzq_p8,
    poly8x16_t,
    uint8x16_t,
    "cmeq {0:v}.16b, {1:v}.16b, #0"
);
neon_unary!(
    vceqzq_s16,
    int16x8_t,
    uint16x8_t,
    "cmeq {0:v}.8h, {1:v}.8h, #0"
);
neon_unary!(
    vceqzq_s32,
    int32x4_t,
    uint32x4_t,
    "cmeq {0:v}.4s, {1:v}.4s, #0"
);
neon_unary!(
    vceqzq_s64,
    int64x2_t,
    uint64x2_t,
    "cmeq {0:v}.2d, {1:v}.2d, #0"
);
neon_unary!(
    vceqzq_s8,
    int8x16_t,
    uint8x16_t,
    "cmeq {0:v}.16b, {1:v}.16b, #0"
);
neon_unary!(
    vceqzq_u16,
    uint16x8_t,
    uint16x8_t,
    "cmeq {0:v}.8h, {1:v}.8h, #0"
);
neon_unary!(
    vceqzq_u32,
    uint32x4_t,
    uint32x4_t,
    "cmeq {0:v}.4s, {1:v}.4s, #0"
);
neon_unary!(
    vceqzq_u64,
    uint64x2_t,
    uint64x2_t,
    "cmeq {0:v}.2d, {1:v}.2d, #0"
);
neon_unary!(
    vceqzq_u8,
    uint8x16_t,
    uint8x16_t,
    "cmeq {0:v}.16b, {1:v}.16b, #0"
);

neon_binary!(
    vcge_f16,
    float16x4_t,
    float16x4_t,
    uint16x4_t,
    "fcmge {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(
    vcge_f32,
    float32x2_t,
    float32x2_t,
    uint32x2_t,
    "fcmge {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vcge_f64,
    float64x1_t,
    float64x1_t,
    uint64x1_t,
    "fcmge {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vcge_s16,
    int16x4_t,
    int16x4_t,
    uint16x4_t,
    "cmge {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
neon_binary!(
    vcge_s32,
    int32x2_t,
    int32x2_t,
    uint32x2_t,
    "cmge {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vcge_s64,
    int64x1_t,
    int64x1_t,
    uint64x1_t,
    "cmge {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vcge_s8,
    int8x8_t,
    int8x8_t,
    uint8x8_t,
    "cmge {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vcge_u16,
    uint16x4_t,
    uint16x4_t,
    uint16x4_t,
    "cmhs {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
neon_binary!(
    vcge_u32,
    uint32x2_t,
    uint32x2_t,
    uint32x2_t,
    "cmhs {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vcge_u64,
    uint64x1_t,
    uint64x1_t,
    uint64x1_t,
    "cmhs {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vcge_u8,
    uint8x8_t,
    uint8x8_t,
    uint8x8_t,
    "cmhs {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vcgeq_f16,
    float16x8_t,
    float16x8_t,
    uint16x8_t,
    "fcmge {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
neon_binary!(
    vcgeq_s16,
    int16x8_t,
    int16x8_t,
    uint16x8_t,
    "cmge {0:v}.8h, {1:v}.8h, {2:v}.8h"
);
neon_binary!(
    vcgeq_s32,
    int32x4_t,
    int32x4_t,
    uint32x4_t,
    "cmge {0:v}.4s, {1:v}.4s, {2:v}.4s"
);
neon_binary!(
    vcgeq_s64,
    int64x2_t,
    int64x2_t,
    uint64x2_t,
    "cmge {0:v}.2d, {1:v}.2d, {2:v}.2d"
);
neon_binary!(
    vcgeq_s8,
    int8x16_t,
    int8x16_t,
    uint8x16_t,
    "cmge {0:v}.16b, {1:v}.16b, {2:v}.16b"
);
neon_binary!(
    vcgeq_u16,
    uint16x8_t,
    uint16x8_t,
    uint16x8_t,
    "cmhs {0:v}.8h, {1:v}.8h, {2:v}.8h"
);
neon_binary!(
    vcgeq_u64,
    uint64x2_t,
    uint64x2_t,
    uint64x2_t,
    "cmhs {0:v}.2d, {1:v}.2d, {2:v}.2d"
);

neon_binary!(
    vcgt_f16,
    float16x4_t,
    float16x4_t,
    uint16x4_t,
    "fcmgt {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(
    vcgt_f32,
    float32x2_t,
    float32x2_t,
    uint32x2_t,
    "fcmgt {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vcgt_f64,
    float64x1_t,
    float64x1_t,
    uint64x1_t,
    "fcmgt {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vcgt_s16,
    int16x4_t,
    int16x4_t,
    uint16x4_t,
    "cmgt {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
neon_binary!(
    vcgt_s32,
    int32x2_t,
    int32x2_t,
    uint32x2_t,
    "cmgt {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vcgt_s64,
    int64x1_t,
    int64x1_t,
    uint64x1_t,
    "cmgt {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vcgt_s8,
    int8x8_t,
    int8x8_t,
    uint8x8_t,
    "cmgt {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vcgt_u16,
    uint16x4_t,
    uint16x4_t,
    uint16x4_t,
    "cmhi {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
neon_binary!(
    vcgt_u32,
    uint32x2_t,
    uint32x2_t,
    uint32x2_t,
    "cmhi {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vcgt_u64,
    uint64x1_t,
    uint64x1_t,
    uint64x1_t,
    "cmhi {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vcgt_u8,
    uint8x8_t,
    uint8x8_t,
    uint8x8_t,
    "cmhi {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vcgtq_f16,
    float16x8_t,
    float16x8_t,
    uint16x8_t,
    "fcmgt {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);

neon_binary!(
    vcle_f16,
    float16x4_t,
    float16x4_t,
    uint16x4_t,
    "fcmge {0:v}.4h, {2:v}.4h, {1:v}.4h",
    "fp16"
);
neon_binary!(
    vcle_f32,
    float32x2_t,
    float32x2_t,
    uint32x2_t,
    "fcmge {0:v}.2s, {2:v}.2s, {1:v}.2s"
);
neon_binary!(
    vcle_f64,
    float64x1_t,
    float64x1_t,
    uint64x1_t,
    "fcmge {0:d}, {2:d}, {1:d}"
);
neon_binary!(
    vcle_s16,
    int16x4_t,
    int16x4_t,
    uint16x4_t,
    "cmge {0:v}.4h, {2:v}.4h, {1:v}.4h"
);
neon_binary!(
    vcle_s32,
    int32x2_t,
    int32x2_t,
    uint32x2_t,
    "cmge {0:v}.2s, {2:v}.2s, {1:v}.2s"
);
neon_binary!(
    vcle_s64,
    int64x1_t,
    int64x1_t,
    uint64x1_t,
    "cmge {0:d}, {2:d}, {1:d}"
);
neon_binary!(
    vcle_s8,
    int8x8_t,
    int8x8_t,
    uint8x8_t,
    "cmge {0:v}.8b, {2:v}.8b, {1:v}.8b"
);
neon_binary!(
    vcle_u16,
    uint16x4_t,
    uint16x4_t,
    uint16x4_t,
    "cmhs {0:v}.4h, {2:v}.4h, {1:v}.4h"
);
neon_binary!(
    vcle_u32,
    uint32x2_t,
    uint32x2_t,
    uint32x2_t,
    "cmhs {0:v}.2s, {2:v}.2s, {1:v}.2s"
);
neon_binary!(
    vcle_u64,
    uint64x1_t,
    uint64x1_t,
    uint64x1_t,
    "cmhs {0:d}, {2:d}, {1:d}"
);
neon_binary!(
    vcle_u8,
    uint8x8_t,
    uint8x8_t,
    uint8x8_t,
    "cmhs {0:v}.8b, {2:v}.8b, {1:v}.8b"
);
neon_binary!(
    vcleq_f16,
    float16x8_t,
    float16x8_t,
    uint16x8_t,
    "fcmge {0:v}.8h, {2:v}.8h, {1:v}.8h",
    "fp16"
);
neon_binary!(
    vcleq_s16,
    int16x8_t,
    int16x8_t,
    uint16x8_t,
    "cmge {0:v}.8h, {2:v}.8h, {1:v}.8h"
);
neon_binary!(
    vcleq_s32,
    int32x4_t,
    int32x4_t,
    uint32x4_t,
    "cmge {0:v}.4s, {2:v}.4s, {1:v}.4s"
);
neon_binary!(
    vcleq_s64,
    int64x2_t,
    int64x2_t,
    uint64x2_t,
    "cmge {0:v}.2d, {2:v}.2d, {1:v}.2d"
);
neon_binary!(
    vcleq_s8,
    int8x16_t,
    int8x16_t,
    uint8x16_t,
    "cmge {0:v}.16b, {2:v}.16b, {1:v}.16b"
);
neon_binary!(
    vcleq_u64,
    uint64x2_t,
    uint64x2_t,
    uint64x2_t,
    "cmhs {0:v}.2d, {2:v}.2d, {1:v}.2d"
);

neon_binary!(
    vclt_f16,
    float16x4_t,
    float16x4_t,
    uint16x4_t,
    "fcmgt {0:v}.4h, {2:v}.4h, {1:v}.4h",
    "fp16"
);
neon_binary!(
    vclt_f32,
    float32x2_t,
    float32x2_t,
    uint32x2_t,
    "fcmgt {0:v}.2s, {2:v}.2s, {1:v}.2s"
);
neon_binary!(
    vclt_f64,
    float64x1_t,
    float64x1_t,
    uint64x1_t,
    "fcmgt {0:d}, {2:d}, {1:d}"
);
neon_binary!(
    vclt_s16,
    int16x4_t,
    int16x4_t,
    uint16x4_t,
    "cmgt {0:v}.4h, {2:v}.4h, {1:v}.4h"
);
neon_binary!(
    vclt_s32,
    int32x2_t,
    int32x2_t,
    uint32x2_t,
    "cmgt {0:v}.2s, {2:v}.2s, {1:v}.2s"
);
neon_binary!(
    vclt_s64,
    int64x1_t,
    int64x1_t,
    uint64x1_t,
    "cmgt {0:d}, {2:d}, {1:d}"
);
neon_binary!(
    vclt_s8,
    int8x8_t,
    int8x8_t,
    uint8x8_t,
    "cmgt {0:v}.8b, {2:v}.8b, {1:v}.8b"
);
neon_binary!(
    vclt_u16,
    uint16x4_t,
    uint16x4_t,
    uint16x4_t,
    "cmhi {0:v}.4h, {2:v}.4h, {1:v}.4h"
);
neon_binary!(
    vclt_u32,
    uint32x2_t,
    uint32x2_t,
    uint32x2_t,
    "cmhi {0:v}.2s, {2:v}.2s, {1:v}.2s"
);
neon_binary!(
    vclt_u64,
    uint64x1_t,
    uint64x1_t,
    uint64x1_t,
    "cmhi {0:d}, {2:d}, {1:d}"
);
neon_binary!(
    vclt_u8,
    uint8x8_t,
    uint8x8_t,
    uint8x8_t,
    "cmhi {0:v}.8b, {2:v}.8b, {1:v}.8b"
);
neon_binary!(
    vcltq_f16,
    float16x8_t,
    float16x8_t,
    uint16x8_t,
    "fcmgt {0:v}.8h, {2:v}.8h, {1:v}.8h",
    "fp16"
);
neon_binary!(
    vcltq_u16,
    uint16x8_t,
    uint16x8_t,
    uint16x8_t,
    "cmhi {0:v}.8h, {2:v}.8h, {1:v}.8h"
);
neon_binary!(
    vcltq_u64,
    uint64x2_t,
    uint64x2_t,
    uint64x2_t,
    "cmhi {0:v}.2d, {2:v}.2d, {1:v}.2d"
);

neon_binary!(
    vmax_f16,
    float16x4_t,
    float16x4_t,
    float16x4_t,
    "fmax {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(
    vmax_f32,
    float32x2_t,
    float32x2_t,
    float32x2_t,
    "fmax {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vmax_f64,
    float64x1_t,
    float64x1_t,
    float64x1_t,
    "fmax {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vmax_s32,
    int32x2_t,
    int32x2_t,
    int32x2_t,
    "smax {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vmax_s8,
    int8x8_t,
    int8x8_t,
    int8x8_t,
    "smax {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vmax_u16,
    uint16x4_t,
    uint16x4_t,
    uint16x4_t,
    "umax {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
neon_binary!(
    vmax_u32,
    uint32x2_t,
    uint32x2_t,
    uint32x2_t,
    "umax {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vmax_u8,
    uint8x8_t,
    uint8x8_t,
    uint8x8_t,
    "umax {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vmaxq_f16,
    float16x8_t,
    float16x8_t,
    float16x8_t,
    "fmax {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);

neon_binary!(
    vmin_f16,
    float16x4_t,
    float16x4_t,
    float16x4_t,
    "fmin {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(
    vmin_f32,
    float32x2_t,
    float32x2_t,
    float32x2_t,
    "fmin {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vmin_f64,
    float64x1_t,
    float64x1_t,
    float64x1_t,
    "fmin {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vmin_s32,
    int32x2_t,
    int32x2_t,
    int32x2_t,
    "smin {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vmin_s8,
    int8x8_t,
    int8x8_t,
    int8x8_t,
    "smin {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vmin_u32,
    uint32x2_t,
    uint32x2_t,
    uint32x2_t,
    "umin {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vmin_u8,
    uint8x8_t,
    uint8x8_t,
    uint8x8_t,
    "umin {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vminq_f16,
    float16x8_t,
    float16x8_t,
    float16x8_t,
    "fmin {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);

neon_binary!(
    vmul_f16,
    float16x4_t,
    float16x4_t,
    float16x4_t,
    "fmul {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(
    vmul_f32,
    float32x2_t,
    float32x2_t,
    float32x2_t,
    "fmul {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vmul_f64,
    float64x1_t,
    float64x1_t,
    float64x1_t,
    "fmul {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vmul_p8,
    poly8x8_t,
    poly8x8_t,
    poly8x8_t,
    "pmul {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vmul_s16,
    int16x4_t,
    int16x4_t,
    int16x4_t,
    "mul {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
neon_binary!(
    vmul_s32,
    int32x2_t,
    int32x2_t,
    int32x2_t,
    "mul {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vmul_s8,
    int8x8_t,
    int8x8_t,
    int8x8_t,
    "mul {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vmul_u16,
    uint16x4_t,
    uint16x4_t,
    uint16x4_t,
    "mul {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
neon_binary!(
    vmul_u32,
    uint32x2_t,
    uint32x2_t,
    uint32x2_t,
    "mul {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vmul_u8,
    uint8x8_t,
    uint8x8_t,
    uint8x8_t,
    "mul {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vmulq_f16,
    float16x8_t,
    float16x8_t,
    float16x8_t,
    "fmul {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
neon_binary!(
    vmulq_p8,
    poly8x16_t,
    poly8x16_t,
    poly8x16_t,
    "pmul {0:v}.16b, {1:v}.16b, {2:v}.16b"
);
neon_binary!(
    vmulq_s8,
    int8x16_t,
    int8x16_t,
    int8x16_t,
    "mul {0:v}.16b, {1:v}.16b, {2:v}.16b"
);

neon_unary!(
    vneg_f16,
    float16x4_t,
    float16x4_t,
    "fneg {0:v}.4h, {1:v}.4h",
    "fp16"
);
neon_unary!(
    vneg_f32,
    float32x2_t,
    float32x2_t,
    "fneg {0:v}.2s, {1:v}.2s"
);
neon_unary!(vneg_f64, float64x1_t, float64x1_t, "fneg {0:d}, {1:d}");
neon_unary!(vneg_s16, int16x4_t, int16x4_t, "neg {0:v}.4h, {1:v}.4h");
neon_unary!(vneg_s32, int32x2_t, int32x2_t, "neg {0:v}.2s, {1:v}.2s");
neon_unary!(vneg_s64, int64x1_t, int64x1_t, "neg {0:d}, {1:d}");
neon_unary!(vneg_s8, int8x8_t, int8x8_t, "neg {0:v}.8b, {1:v}.8b");
neon_unary!(
    vnegq_f16,
    float16x8_t,
    float16x8_t,
    "fneg {0:v}.8h, {1:v}.8h",
    "fp16"
);

neon_unary!(vqabs_s16, int16x4_t, int16x4_t, "sqabs {0:v}.4h, {1:v}.4h");
neon_unary!(vqabs_s32, int32x2_t, int32x2_t, "sqabs {0:v}.2s, {1:v}.2s");
neon_unary!(vqabs_s64, int64x1_t, int64x1_t, "sqabs {0:d}, {1:d}");
neon_unary!(vqabs_s8, int8x8_t, int8x8_t, "sqabs {0:v}.8b, {1:v}.8b");
neon_unary!(vqabsq_s16, int16x8_t, int16x8_t, "sqabs {0:v}.8h, {1:v}.8h");
neon_unary!(vqabsq_s32, int32x4_t, int32x4_t, "sqabs {0:v}.4s, {1:v}.4s");
neon_unary!(vqabsq_s64, int64x2_t, int64x2_t, "sqabs {0:v}.2d, {1:v}.2d");
neon_unary!(
    vqabsq_s8,
    int8x16_t,
    int8x16_t,
    "sqabs {0:v}.16b, {1:v}.16b"
);

neon_unary!(vqneg_s16, int16x4_t, int16x4_t, "sqneg {0:v}.4h, {1:v}.4h");
neon_unary!(vqneg_s32, int32x2_t, int32x2_t, "sqneg {0:v}.2s, {1:v}.2s");
neon_unary!(vqneg_s64, int64x1_t, int64x1_t, "sqneg {0:d}, {1:d}");
neon_unary!(vqneg_s8, int8x8_t, int8x8_t, "sqneg {0:v}.8b, {1:v}.8b");
neon_unary!(vqnegq_s16, int16x8_t, int16x8_t, "sqneg {0:v}.8h, {1:v}.8h");
neon_unary!(vqnegq_s32, int32x4_t, int32x4_t, "sqneg {0:v}.4s, {1:v}.4s");
neon_unary!(vqnegq_s64, int64x2_t, int64x2_t, "sqneg {0:v}.2d, {1:v}.2d");
neon_unary!(
    vqnegq_s8,
    int8x16_t,
    int8x16_t,
    "sqneg {0:v}.16b, {1:v}.16b"
);

neon_binary!(
    vsub_f16,
    float16x4_t,
    float16x4_t,
    float16x4_t,
    "fsub {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(
    vsub_f64,
    float64x1_t,
    float64x1_t,
    float64x1_t,
    "fsub {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vsub_s32,
    int32x2_t,
    int32x2_t,
    int32x2_t,
    "sub {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vsub_s64,
    int64x1_t,
    int64x1_t,
    int64x1_t,
    "sub {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vsub_s8,
    int8x8_t,
    int8x8_t,
    int8x8_t,
    "sub {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vsub_u16,
    uint16x4_t,
    uint16x4_t,
    uint16x4_t,
    "sub {0:v}.4h, {1:v}.4h, {2:v}.4h"
);
neon_binary!(
    vsub_u32,
    uint32x2_t,
    uint32x2_t,
    uint32x2_t,
    "sub {0:v}.2s, {1:v}.2s, {2:v}.2s"
);
neon_binary!(
    vsub_u64,
    uint64x1_t,
    uint64x1_t,
    uint64x1_t,
    "sub {0:d}, {1:d}, {2:d}"
);
neon_binary!(
    vsub_u8,
    uint8x8_t,
    uint8x8_t,
    uint8x8_t,
    "sub {0:v}.8b, {1:v}.8b, {2:v}.8b"
);
neon_binary!(
    vsubq_f16,
    float16x8_t,
    float16x8_t,
    float16x8_t,
    "fsub {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
