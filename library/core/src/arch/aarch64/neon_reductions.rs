//! AArch64 horizontal operations, comparisons, rounding, and estimates.
use super::*;

neon_unary!(vaddv_f32, float32x2_t, f32, "faddp {0:s}, {1:v}.2s");
neon_unary!(vaddv_s16, int16x4_t, i16, "addv {0:h}, {1:v}.4h");
neon_unary!(vaddv_s32, int32x2_t, i32, "addp {0:v}.2s, {1:v}.2s, {1:v}.2s");
neon_unary!(vaddv_s8, int8x8_t, i8, "addv {0:b}, {1:v}.8b");
neon_unary!(vaddv_u16, uint16x4_t, u16, "addv {0:h}, {1:v}.4h");
neon_unary!(vaddv_u32, uint32x2_t, u32, "addp {0:v}.2s, {1:v}.2s, {1:v}.2s");
neon_unary!(vaddv_u8, uint8x8_t, u8, "addv {0:b}, {1:v}.8b");
neon_unary!(vaddvq_f64, float64x2_t, f64, "faddp {0:d}, {1:v}.2d");
neon_unary!(vaddvq_s32, int32x4_t, i32, "addv {0:s}, {1:v}.4s");
neon_unary!(vaddvq_s64, int64x2_t, i64, "addp {0:d}, {1:v}.2d");
neon_unary!(vaddvq_s8, int8x16_t, i8, "addv {0:b}, {1:v}.16b");
neon_unary!(vaddvq_u8, uint8x16_t, u8, "addv {0:b}, {1:v}.16b");

neon_binary!(vcage_f16, float16x4_t, float16x4_t, uint16x4_t, "facge {0:v}.4h, {1:v}.4h, {2:v}.4h", "fp16");
neon_binary!(vcage_f32, float32x2_t, float32x2_t, uint32x2_t, "facge {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vcage_f64, float64x1_t, float64x1_t, uint64x1_t, "facge {0:d}, {1:d}, {2:d}");
neon_binary!(vcaged_f64, f64, f64, u64, "facge {0:d}, {1:d}, {2:d}");
neon_binary!(
    vcageq_f16, float16x8_t, float16x8_t, uint16x8_t,
    "facge {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
neon_binary!(vcageq_f32, float32x4_t, float32x4_t, uint32x4_t, "facge {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vcageq_f64, float64x2_t, float64x2_t, uint64x2_t, "facge {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vcages_f32, f32, f32, u32, "facge {0:s}, {1:s}, {2:s}");

neon_binary!(vcagt_f16, float16x4_t, float16x4_t, uint16x4_t, "facgt {0:v}.4h, {1:v}.4h, {2:v}.4h", "fp16");
neon_binary!(vcagt_f32, float32x2_t, float32x2_t, uint32x2_t, "facgt {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vcagt_f64, float64x1_t, float64x1_t, uint64x1_t, "facgt {0:d}, {1:d}, {2:d}");
neon_binary!(vcagtd_f64, f64, f64, u64, "facgt {0:d}, {1:d}, {2:d}");
neon_binary!(
    vcagtq_f16, float16x8_t, float16x8_t, uint16x8_t,
    "facgt {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
neon_binary!(vcagtq_f32, float32x4_t, float32x4_t, uint32x4_t, "facgt {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vcagtq_f64, float64x2_t, float64x2_t, uint64x2_t, "facgt {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vcagts_f32, f32, f32, u32, "facgt {0:s}, {1:s}, {2:s}");

neon_binary!(vcale_f16, float16x4_t, float16x4_t, uint16x4_t, "facge {0:v}.4h, {2:v}.4h, {1:v}.4h", "fp16");
neon_binary!(vcale_f32, float32x2_t, float32x2_t, uint32x2_t, "facge {0:v}.2s, {2:v}.2s, {1:v}.2s");
neon_binary!(vcale_f64, float64x1_t, float64x1_t, uint64x1_t, "facge {0:d}, {2:d}, {1:d}");
neon_binary!(vcaled_f64, f64, f64, u64, "facge {0:d}, {2:d}, {1:d}");
neon_binary!(
    vcaleq_f16, float16x8_t, float16x8_t, uint16x8_t,
    "facge {0:v}.8h, {2:v}.8h, {1:v}.8h",
    "fp16"
);
neon_binary!(vcaleq_f32, float32x4_t, float32x4_t, uint32x4_t, "facge {0:v}.4s, {2:v}.4s, {1:v}.4s");
neon_binary!(vcaleq_f64, float64x2_t, float64x2_t, uint64x2_t, "facge {0:v}.2d, {2:v}.2d, {1:v}.2d");
neon_binary!(vcales_f32, f32, f32, u32, "facge {0:s}, {2:s}, {1:s}");

neon_binary!(vcalt_f16, float16x4_t, float16x4_t, uint16x4_t, "facgt {0:v}.4h, {2:v}.4h, {1:v}.4h", "fp16");
neon_binary!(vcalt_f32, float32x2_t, float32x2_t, uint32x2_t, "facgt {0:v}.2s, {2:v}.2s, {1:v}.2s");
neon_binary!(vcalt_f64, float64x1_t, float64x1_t, uint64x1_t, "facgt {0:d}, {2:d}, {1:d}");
neon_binary!(vcaltd_f64, f64, f64, u64, "facgt {0:d}, {2:d}, {1:d}");
neon_binary!(
    vcaltq_f16, float16x8_t, float16x8_t, uint16x8_t,
    "facgt {0:v}.8h, {2:v}.8h, {1:v}.8h",
    "fp16"
);
neon_binary!(vcaltq_f32, float32x4_t, float32x4_t, uint32x4_t, "facgt {0:v}.4s, {2:v}.4s, {1:v}.4s");
neon_binary!(vcaltq_f64, float64x2_t, float64x2_t, uint64x2_t, "facgt {0:v}.2d, {2:v}.2d, {1:v}.2d");
neon_binary!(vcalts_f32, f32, f32, u32, "facgt {0:s}, {2:s}, {1:s}");

neon_unary!(vceqzd_f64, f64, u64, "fcmeq {0:d}, {1:d}, #0.0");
neon_unary!(vceqzd_s64, i64, u64, "cmeq {0:d}, {1:d}, #0");
neon_unary!(vceqzd_u64, u64, u64, "cmeq {0:d}, {1:d}, #0");
neon_unary!(vceqzs_f32, f32, u32, "fcmeq {0:s}, {1:s}, #0.0");

neon_unary!(vcgez_f16, float16x4_t, uint16x4_t, "fcmge {0:v}.4h, {1:v}.4h, #0.0", "fp16");
neon_unary!(vcgez_f32, float32x2_t, uint32x2_t, "fcmge {0:v}.2s, {1:v}.2s, #0.0");
neon_unary!(vcgez_f64, float64x1_t, uint64x1_t, "fcmge {0:d}, {1:d}, #0.0");
neon_unary!(vcgez_s16, int16x4_t, uint16x4_t, "cmge {0:v}.4h, {1:v}.4h, #0");
neon_unary!(vcgez_s32, int32x2_t, uint32x2_t, "cmge {0:v}.2s, {1:v}.2s, #0");
neon_unary!(vcgez_s64, int64x1_t, uint64x1_t, "cmge {0:d}, {1:d}, #0");
neon_unary!(vcgezd_f64, f64, u64, "fcmge {0:d}, {1:d}, #0.0");
neon_unary!(vcgezd_s64, i64, u64, "cmge {0:d}, {1:d}, #0");
neon_unary!(vcgezq_f16, float16x8_t, uint16x8_t, "fcmge {0:v}.8h, {1:v}.8h, #0.0", "fp16");
neon_unary!(vcgezq_f32, float32x4_t, uint32x4_t, "fcmge {0:v}.4s, {1:v}.4s, #0.0");
neon_unary!(vcgezq_f64, float64x2_t, uint64x2_t, "fcmge {0:v}.2d, {1:v}.2d, #0.0");
neon_unary!(vcgezq_s16, int16x8_t, uint16x8_t, "cmge {0:v}.8h, {1:v}.8h, #0");
neon_unary!(vcgezq_s32, int32x4_t, uint32x4_t, "cmge {0:v}.4s, {1:v}.4s, #0");
neon_unary!(vcgezq_s64, int64x2_t, uint64x2_t, "cmge {0:v}.2d, {1:v}.2d, #0");
neon_unary!(vcgezq_s8, int8x16_t, uint8x16_t, "cmge {0:v}.16b, {1:v}.16b, #0");
neon_unary!(vcgezs_f32, f32, u32, "fcmge {0:s}, {1:s}, #0.0");

neon_unary!(vcgtz_f16, float16x4_t, uint16x4_t, "fcmgt {0:v}.4h, {1:v}.4h, #0.0", "fp16");
neon_unary!(vcgtz_f32, float32x2_t, uint32x2_t, "fcmgt {0:v}.2s, {1:v}.2s, #0.0");
neon_unary!(vcgtz_f64, float64x1_t, uint64x1_t, "fcmgt {0:d}, {1:d}, #0.0");
neon_unary!(vcgtz_s16, int16x4_t, uint16x4_t, "cmgt {0:v}.4h, {1:v}.4h, #0");
neon_unary!(vcgtz_s32, int32x2_t, uint32x2_t, "cmgt {0:v}.2s, {1:v}.2s, #0");
neon_unary!(vcgtz_s64, int64x1_t, uint64x1_t, "cmgt {0:d}, {1:d}, #0");
neon_unary!(vcgtz_s8, int8x8_t, uint8x8_t, "cmgt {0:v}.8b, {1:v}.8b, #0");
neon_unary!(vcgtzd_f64, f64, u64, "fcmgt {0:d}, {1:d}, #0.0");
neon_unary!(vcgtzd_s64, i64, u64, "cmgt {0:d}, {1:d}, #0");
neon_unary!(vcgtzq_f16, float16x8_t, uint16x8_t, "fcmgt {0:v}.8h, {1:v}.8h, #0.0", "fp16");
neon_unary!(vcgtzq_f32, float32x4_t, uint32x4_t, "fcmgt {0:v}.4s, {1:v}.4s, #0.0");
neon_unary!(vcgtzq_f64, float64x2_t, uint64x2_t, "fcmgt {0:v}.2d, {1:v}.2d, #0.0");
neon_unary!(vcgtzs_f32, f32, u32, "fcmgt {0:s}, {1:s}, #0.0");

neon_unary!(vclez_f16, float16x4_t, uint16x4_t, "fcmle {0:v}.4h, {1:v}.4h, #0.0", "fp16");
neon_unary!(vclez_f32, float32x2_t, uint32x2_t, "fcmle {0:v}.2s, {1:v}.2s, #0.0");
neon_unary!(vclez_f64, float64x1_t, uint64x1_t, "fcmle {0:d}, {1:d}, #0.0");
neon_unary!(vclez_s16, int16x4_t, uint16x4_t, "cmle {0:v}.4h, {1:v}.4h, #0");
neon_unary!(vclez_s32, int32x2_t, uint32x2_t, "cmle {0:v}.2s, {1:v}.2s, #0");
neon_unary!(vclez_s64, int64x1_t, uint64x1_t, "cmle {0:d}, {1:d}, #0");
neon_unary!(vclez_s8, int8x8_t, uint8x8_t, "cmle {0:v}.8b, {1:v}.8b, #0");
neon_unary!(vclezd_f64, f64, u64, "fcmle {0:d}, {1:d}, #0.0");
neon_unary!(vclezd_s64, i64, u64, "cmle {0:d}, {1:d}, #0");
neon_unary!(vclezq_f16, float16x8_t, uint16x8_t, "fcmle {0:v}.8h, {1:v}.8h, #0.0", "fp16");
neon_unary!(vclezq_f32, float32x4_t, uint32x4_t, "fcmle {0:v}.4s, {1:v}.4s, #0.0");
neon_unary!(vclezq_f64, float64x2_t, uint64x2_t, "fcmle {0:v}.2d, {1:v}.2d, #0.0");
neon_unary!(vclezq_s16, int16x8_t, uint16x8_t, "cmle {0:v}.8h, {1:v}.8h, #0");
neon_unary!(vclezq_s32, int32x4_t, uint32x4_t, "cmle {0:v}.4s, {1:v}.4s, #0");
neon_unary!(vclezq_s64, int64x2_t, uint64x2_t, "cmle {0:v}.2d, {1:v}.2d, #0");
neon_unary!(vclezq_s8, int8x16_t, uint8x16_t, "cmle {0:v}.16b, {1:v}.16b, #0");
neon_unary!(vclezs_f32, f32, u32, "fcmle {0:s}, {1:s}, #0.0");

neon_unary!(vcltz_f16, float16x4_t, uint16x4_t, "fcmlt {0:v}.4h, {1:v}.4h, #0.0", "fp16");
neon_unary!(vcltz_f32, float32x2_t, uint32x2_t, "fcmlt {0:v}.2s, {1:v}.2s, #0.0");
neon_unary!(vcltz_f64, float64x1_t, uint64x1_t, "fcmlt {0:d}, {1:d}, #0.0");
neon_unary!(vcltz_s16, int16x4_t, uint16x4_t, "cmlt {0:v}.4h, {1:v}.4h, #0");
neon_unary!(vcltz_s32, int32x2_t, uint32x2_t, "cmlt {0:v}.2s, {1:v}.2s, #0");
neon_unary!(vcltz_s64, int64x1_t, uint64x1_t, "cmlt {0:d}, {1:d}, #0");
neon_unary!(vcltzd_f64, f64, u64, "fcmlt {0:d}, {1:d}, #0.0");
neon_unary!(vcltzd_s64, i64, u64, "cmlt {0:d}, {1:d}, #0");
neon_unary!(vcltzq_f16, float16x8_t, uint16x8_t, "fcmlt {0:v}.8h, {1:v}.8h, #0.0", "fp16");
neon_unary!(vcltzq_f32, float32x4_t, uint32x4_t, "fcmlt {0:v}.4s, {1:v}.4s, #0.0");
neon_unary!(vcltzq_f64, float64x2_t, uint64x2_t, "fcmlt {0:v}.2d, {1:v}.2d, #0.0");
neon_unary!(vcltzs_f32, f32, u32, "fcmlt {0:s}, {1:s}, #0.0");

neon_binary!(
    vmaxnm_f16, float16x4_t, float16x4_t, float16x4_t,
    "fmaxnm {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(vmaxnm_f32, float32x2_t, float32x2_t, float32x2_t, "fmaxnm {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vmaxnm_f64, float64x1_t, float64x1_t, float64x1_t, "fmaxnm {0:d}, {1:d}, {2:d}");
neon_binary!(
    vmaxnmq_f16, float16x8_t, float16x8_t, float16x8_t,
    "fmaxnm {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);

neon_unary!(vmaxnmv_f32, float32x2_t, f32, "fmaxnmp {0:s}, {1:v}.2s");
neon_unary!(vmaxnmvq_f64, float64x2_t, f64, "fmaxnmp {0:d}, {1:v}.2d");

neon_unary!(vmaxv_f32, float32x2_t, f32, "fmaxp {0:s}, {1:v}.2s");
neon_unary!(vmaxv_s16, int16x4_t, i16, "smaxv {0:h}, {1:v}.4h");
neon_unary!(vmaxv_s32, int32x2_t, i32, "smaxp {0:v}.2s, {1:v}.2s, {1:v}.2s");
neon_unary!(vmaxv_s8, int8x8_t, i8, "smaxv {0:b}, {1:v}.8b");
neon_unary!(vmaxv_u16, uint16x4_t, u16, "umaxv {0:h}, {1:v}.4h");
neon_unary!(vmaxv_u32, uint32x2_t, u32, "umaxp {0:v}.2s, {1:v}.2s, {1:v}.2s");
neon_unary!(vmaxv_u8, uint8x8_t, u8, "umaxv {0:b}, {1:v}.8b");
neon_unary!(vmaxvq_f32, float32x4_t, f32, "fmaxv {0:s}, {1:v}.4s");
neon_unary!(vmaxvq_f64, float64x2_t, f64, "fmaxp {0:d}, {1:v}.2d");

neon_binary!(
    vminnm_f16, float16x4_t, float16x4_t, float16x4_t,
    "fminnm {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(vminnm_f32, float32x2_t, float32x2_t, float32x2_t, "fminnm {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vminnm_f64, float64x1_t, float64x1_t, float64x1_t, "fminnm {0:d}, {1:d}, {2:d}");
neon_binary!(
    vminnmq_f16, float16x8_t, float16x8_t, float16x8_t,
    "fminnm {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);

neon_unary!(vminnmv_f32, float32x2_t, f32, "fminnmp {0:s}, {1:v}.2s");
neon_unary!(vminnmvq_f64, float64x2_t, f64, "fminnmp {0:d}, {1:v}.2d");

neon_unary!(vminv_f32, float32x2_t, f32, "fminp {0:s}, {1:v}.2s");
neon_unary!(vminv_s16, int16x4_t, i16, "sminv {0:h}, {1:v}.4h");
neon_unary!(vminv_s32, int32x2_t, i32, "sminp {0:v}.2s, {1:v}.2s, {1:v}.2s");
neon_unary!(vminv_s8, int8x8_t, i8, "sminv {0:b}, {1:v}.8b");
neon_unary!(vminv_u16, uint16x4_t, u16, "uminv {0:h}, {1:v}.4h");
neon_unary!(vminv_u32, uint32x2_t, u32, "uminp {0:v}.2s, {1:v}.2s, {1:v}.2s");
neon_unary!(vminv_u8, uint8x8_t, u8, "uminv {0:b}, {1:v}.8b");
neon_unary!(vminvq_f32, float32x4_t, f32, "fminv {0:s}, {1:v}.4s");
neon_unary!(vminvq_f64, float64x2_t, f64, "fminp {0:d}, {1:v}.2d");

neon_binary!(
    vpadd_f16, float16x4_t, float16x4_t, float16x4_t,
    "faddp {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(vpadd_f32, float32x2_t, float32x2_t, float32x2_t, "faddp {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vpadd_s16, int16x4_t, int16x4_t, int16x4_t, "addp {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vpadd_s32, int32x2_t, int32x2_t, int32x2_t, "addp {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vpadd_s8, int8x8_t, int8x8_t, int8x8_t, "addp {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vpadd_u16, uint16x4_t, uint16x4_t, uint16x4_t, "addp {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vpadd_u8, uint8x8_t, uint8x8_t, uint8x8_t, "addp {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_unary!(vpaddd_f64, float64x2_t, f64, "faddp {0:d}, {1:v}.2d");
neon_unary!(vpaddd_s64, int64x2_t, i64, "addp {0:d}, {1:v}.2d");
neon_unary!(vpaddd_u64, uint64x2_t, u64, "addp {0:d}, {1:v}.2d");
neon_binary!(
    vpaddq_f16, float16x8_t, float16x8_t, float16x8_t,
    "faddp {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
neon_binary!(vpaddq_f32, float32x4_t, float32x4_t, float32x4_t, "faddp {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vpaddq_f64, float64x2_t, float64x2_t, float64x2_t, "faddp {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vpaddq_s16, int16x8_t, int16x8_t, int16x8_t, "addp {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vpaddq_s64, int64x2_t, int64x2_t, int64x2_t, "addp {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vpaddq_s8, int8x16_t, int8x16_t, int8x16_t, "addp {0:v}.16b, {1:v}.16b, {2:v}.16b");
neon_binary!(vpaddq_u16, uint16x8_t, uint16x8_t, uint16x8_t, "addp {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vpaddq_u32, uint32x4_t, uint32x4_t, uint32x4_t, "addp {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vpaddq_u64, uint64x2_t, uint64x2_t, uint64x2_t, "addp {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vpaddq_u8, uint8x16_t, uint8x16_t, uint8x16_t, "addp {0:v}.16b, {1:v}.16b, {2:v}.16b");
neon_unary!(vpadds_f32, float32x2_t, f32, "faddp {0:s}, {1:v}.2s");

neon_binary!(
    vpmax_f16, float16x4_t, float16x4_t, float16x4_t,
    "fmaxp {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(vpmax_f32, float32x2_t, float32x2_t, float32x2_t, "fmaxp {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vpmax_s16, int16x4_t, int16x4_t, int16x4_t, "smaxp {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vpmax_s32, int32x2_t, int32x2_t, int32x2_t, "smaxp {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vpmax_s8, int8x8_t, int8x8_t, int8x8_t, "smaxp {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vpmax_u16, uint16x4_t, uint16x4_t, uint16x4_t, "umaxp {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vpmax_u32, uint32x2_t, uint32x2_t, uint32x2_t, "umaxp {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vpmax_u8, uint8x8_t, uint8x8_t, uint8x8_t, "umaxp {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(
    vpmaxq_f16, float16x8_t, float16x8_t, float16x8_t,
    "fmaxp {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
neon_binary!(vpmaxq_f32, float32x4_t, float32x4_t, float32x4_t, "fmaxp {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vpmaxq_f64, float64x2_t, float64x2_t, float64x2_t, "fmaxp {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vpmaxq_s16, int16x8_t, int16x8_t, int16x8_t, "smaxp {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vpmaxq_s32, int32x4_t, int32x4_t, int32x4_t, "smaxp {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vpmaxq_s8, int8x16_t, int8x16_t, int8x16_t, "smaxp {0:v}.16b, {1:v}.16b, {2:v}.16b");
neon_binary!(vpmaxq_u16, uint16x8_t, uint16x8_t, uint16x8_t, "umaxp {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vpmaxq_u32, uint32x4_t, uint32x4_t, uint32x4_t, "umaxp {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_unary!(vpmaxs_f32, float32x2_t, f32, "fmaxp {0:s}, {1:v}.2s");

neon_binary!(
    vpmaxnm_f16, float16x4_t, float16x4_t, float16x4_t,
    "fmaxnmp {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(vpmaxnm_f32, float32x2_t, float32x2_t, float32x2_t, "fmaxnmp {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(
    vpmaxnmq_f16, float16x8_t, float16x8_t, float16x8_t,
    "fmaxnmp {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
neon_binary!(vpmaxnmq_f32, float32x4_t, float32x4_t, float32x4_t, "fmaxnmp {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vpmaxnmq_f64, float64x2_t, float64x2_t, float64x2_t, "fmaxnmp {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_unary!(vpmaxnms_f32, float32x2_t, f32, "fmaxnmp {0:s}, {1:v}.2s");

neon_binary!(
    vpmin_f16, float16x4_t, float16x4_t, float16x4_t,
    "fminp {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(vpmin_f32, float32x2_t, float32x2_t, float32x2_t, "fminp {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vpmin_s16, int16x4_t, int16x4_t, int16x4_t, "sminp {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vpmin_s32, int32x2_t, int32x2_t, int32x2_t, "sminp {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vpmin_s8, int8x8_t, int8x8_t, int8x8_t, "sminp {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(vpmin_u16, uint16x4_t, uint16x4_t, uint16x4_t, "uminp {0:v}.4h, {1:v}.4h, {2:v}.4h");
neon_binary!(vpmin_u32, uint32x2_t, uint32x2_t, uint32x2_t, "uminp {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vpmin_u8, uint8x8_t, uint8x8_t, uint8x8_t, "uminp {0:v}.8b, {1:v}.8b, {2:v}.8b");
neon_binary!(
    vpminq_f16, float16x8_t, float16x8_t, float16x8_t,
    "fminp {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
neon_binary!(vpminq_f32, float32x4_t, float32x4_t, float32x4_t, "fminp {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vpminq_f64, float64x2_t, float64x2_t, float64x2_t, "fminp {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vpminq_s16, int16x8_t, int16x8_t, int16x8_t, "sminp {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vpminq_s32, int32x4_t, int32x4_t, int32x4_t, "sminp {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vpminq_s8, int8x16_t, int8x16_t, int8x16_t, "sminp {0:v}.16b, {1:v}.16b, {2:v}.16b");
neon_binary!(vpminq_u16, uint16x8_t, uint16x8_t, uint16x8_t, "uminp {0:v}.8h, {1:v}.8h, {2:v}.8h");
neon_binary!(vpminq_u32, uint32x4_t, uint32x4_t, uint32x4_t, "uminp {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vpminq_u8, uint8x16_t, uint8x16_t, uint8x16_t, "uminp {0:v}.16b, {1:v}.16b, {2:v}.16b");
neon_unary!(vpmins_f32, float32x2_t, f32, "fminp {0:s}, {1:v}.2s");

neon_binary!(
    vpminnm_f16, float16x4_t, float16x4_t, float16x4_t,
    "fminnmp {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(vpminnm_f32, float32x2_t, float32x2_t, float32x2_t, "fminnmp {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(
    vpminnmq_f16, float16x8_t, float16x8_t, float16x8_t,
    "fminnmp {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
neon_binary!(vpminnmq_f32, float32x4_t, float32x4_t, float32x4_t, "fminnmp {0:v}.4s, {1:v}.4s, {2:v}.4s");
neon_binary!(vpminnmq_f64, float64x2_t, float64x2_t, float64x2_t, "fminnmp {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_unary!(vpminnms_f32, float32x2_t, f32, "fminnmp {0:s}, {1:v}.2s");

neon_unary!(vrecpe_f16, float16x4_t, float16x4_t, "frecpe {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vrecpe_f32, float32x2_t, float32x2_t, "frecpe {0:v}.2s, {1:v}.2s");
neon_unary!(vrecpe_f64, float64x1_t, float64x1_t, "frecpe {0:d}, {1:d}");
neon_unary!(vrecpe_u32, uint32x2_t, uint32x2_t, "urecpe {0:v}.2s, {1:v}.2s");
neon_unary!(vrecped_f64, f64, f64, "frecpe {0:d}, {1:d}");
neon_unary!(vrecpeq_f16, float16x8_t, float16x8_t, "frecpe {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vrecpeq_f64, float64x2_t, float64x2_t, "frecpe {0:v}.2d, {1:v}.2d");
neon_unary!(vrecpeq_u32, uint32x4_t, uint32x4_t, "urecpe {0:v}.4s, {1:v}.4s");
neon_unary!(vrecpes_f32, f32, f32, "frecpe {0:s}, {1:s}");

neon_binary!(
    vrecps_f16, float16x4_t, float16x4_t, float16x4_t,
    "frecps {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(vrecps_f32, float32x2_t, float32x2_t, float32x2_t, "frecps {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vrecps_f64, float64x1_t, float64x1_t, float64x1_t, "frecps {0:d}, {1:d}, {2:d}");
neon_binary!(vrecpsd_f64, f64, f64, f64, "frecps {0:d}, {1:d}, {2:d}");
neon_binary!(
    vrecpsq_f16, float16x8_t, float16x8_t, float16x8_t,
    "frecps {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
neon_binary!(vrecpsq_f64, float64x2_t, float64x2_t, float64x2_t, "frecps {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vrecpss_f32, f32, f32, f32, "frecps {0:s}, {1:s}, {2:s}");

neon_unary!(vrecpxd_f64, f64, f64, "frecpx {0:d}, {1:d}");
neon_unary!(vrecpxs_f32, f32, f32, "frecpx {0:s}, {1:s}");

neon_unary!(vrnd_f16, float16x4_t, float16x4_t, "frintz {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vrnd_f32, float32x2_t, float32x2_t, "frintz {0:v}.2s, {1:v}.2s");
neon_unary!(vrnd_f64, float64x1_t, float64x1_t, "frintz {0:d}, {1:d}");
neon_unary!(vrndq_f16, float16x8_t, float16x8_t, "frintz {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vrndq_f64, float64x2_t, float64x2_t, "frintz {0:v}.2d, {1:v}.2d");

neon_unary!(vrnda_f16, float16x4_t, float16x4_t, "frinta {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vrnda_f32, float32x2_t, float32x2_t, "frinta {0:v}.2s, {1:v}.2s");
neon_unary!(vrnda_f64, float64x1_t, float64x1_t, "frinta {0:d}, {1:d}");
neon_unary!(vrndaq_f16, float16x8_t, float16x8_t, "frinta {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vrndaq_f64, float64x2_t, float64x2_t, "frinta {0:v}.2d, {1:v}.2d");

neon_unary!(vrndi_f16, float16x4_t, float16x4_t, "frinti {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vrndi_f32, float32x2_t, float32x2_t, "frinti {0:v}.2s, {1:v}.2s");
#[inline]
#[target_feature(enable = "neon")]
pub fn vrndi_f64(value: float64x1_t) -> float64x1_t {
    let result;
    // SAFETY: this encodes FRINTI D0, D1 and only accesses these registers.
    // Use the encoding until the assembler accepts the scalar form.
    unsafe {
        crate::arch::asm!(".long 0x1e67c020", lateout("v0") result, in("v1") value,
                         options(nomem, nostack));
    }
    result
}
neon_unary!(vrndiq_f16, float16x8_t, float16x8_t, "frinti {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vrndiq_f32, float32x4_t, float32x4_t, "frinti {0:v}.4s, {1:v}.4s");
neon_unary!(vrndiq_f64, float64x2_t, float64x2_t, "frinti {0:v}.2d, {1:v}.2d");

neon_unary!(vrndm_f16, float16x4_t, float16x4_t, "frintm {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vrndm_f32, float32x2_t, float32x2_t, "frintm {0:v}.2s, {1:v}.2s");
neon_unary!(vrndm_f64, float64x1_t, float64x1_t, "frintm {0:d}, {1:d}");
neon_unary!(vrndmq_f16, float16x8_t, float16x8_t, "frintm {0:v}.8h, {1:v}.8h", "fp16");

neon_unary!(vrndn_f16, float16x4_t, float16x4_t, "frintn {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vrndn_f32, float32x2_t, float32x2_t, "frintn {0:v}.2s, {1:v}.2s");
neon_unary!(vrndn_f64, float64x1_t, float64x1_t, "frintn {0:d}, {1:d}");
neon_unary!(vrndnq_f16, float16x8_t, float16x8_t, "frintn {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vrndnq_f64, float64x2_t, float64x2_t, "frintn {0:v}.2d, {1:v}.2d");
neon_unary!(vrndns_f32, f32, f32, "frintn {0:s}, {1:s}");

neon_unary!(vrndp_f16, float16x4_t, float16x4_t, "frintp {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vrndp_f32, float32x2_t, float32x2_t, "frintp {0:v}.2s, {1:v}.2s");
neon_unary!(vrndp_f64, float64x1_t, float64x1_t, "frintp {0:d}, {1:d}");
neon_unary!(vrndpq_f16, float16x8_t, float16x8_t, "frintp {0:v}.8h, {1:v}.8h", "fp16");

neon_unary!(vrndx_f16, float16x4_t, float16x4_t, "frintx {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vrndx_f32, float32x2_t, float32x2_t, "frintx {0:v}.2s, {1:v}.2s");
neon_unary!(vrndx_f64, float64x1_t, float64x1_t, "frintx {0:d}, {1:d}");
neon_unary!(vrndxq_f16, float16x8_t, float16x8_t, "frintx {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vrndxq_f32, float32x4_t, float32x4_t, "frintx {0:v}.4s, {1:v}.4s");
neon_unary!(vrndxq_f64, float64x2_t, float64x2_t, "frintx {0:v}.2d, {1:v}.2d");

neon_unary!(vrsqrte_f16, float16x4_t, float16x4_t, "frsqrte {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vrsqrte_f32, float32x2_t, float32x2_t, "frsqrte {0:v}.2s, {1:v}.2s");
neon_unary!(vrsqrte_f64, float64x1_t, float64x1_t, "frsqrte {0:d}, {1:d}");
neon_unary!(vrsqrte_u32, uint32x2_t, uint32x2_t, "ursqrte {0:v}.2s, {1:v}.2s");
neon_unary!(vrsqrted_f64, f64, f64, "frsqrte {0:d}, {1:d}");
neon_unary!(vrsqrteq_f16, float16x8_t, float16x8_t, "frsqrte {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vrsqrteq_f64, float64x2_t, float64x2_t, "frsqrte {0:v}.2d, {1:v}.2d");
neon_unary!(vrsqrteq_u32, uint32x4_t, uint32x4_t, "ursqrte {0:v}.4s, {1:v}.4s");
neon_unary!(vrsqrtes_f32, f32, f32, "frsqrte {0:s}, {1:s}");

neon_binary!(
    vrsqrts_f16, float16x4_t, float16x4_t, float16x4_t,
    "frsqrts {0:v}.4h, {1:v}.4h, {2:v}.4h",
    "fp16"
);
neon_binary!(vrsqrts_f32, float32x2_t, float32x2_t, float32x2_t, "frsqrts {0:v}.2s, {1:v}.2s, {2:v}.2s");
neon_binary!(vrsqrts_f64, float64x1_t, float64x1_t, float64x1_t, "frsqrts {0:d}, {1:d}, {2:d}");
neon_binary!(vrsqrtsd_f64, f64, f64, f64, "frsqrts {0:d}, {1:d}, {2:d}");
neon_binary!(
    vrsqrtsq_f16, float16x8_t, float16x8_t, float16x8_t,
    "frsqrts {0:v}.8h, {1:v}.8h, {2:v}.8h",
    "fp16"
);
neon_binary!(vrsqrtsq_f64, float64x2_t, float64x2_t, float64x2_t, "frsqrts {0:v}.2d, {1:v}.2d, {2:v}.2d");
neon_binary!(vrsqrtss_f32, f32, f32, f32, "frsqrts {0:s}, {1:s}, {2:s}");
