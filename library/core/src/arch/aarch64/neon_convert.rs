//! AArch64 floating-point and fixed-point conversions.
use super::*;

macro_rules! convert_registers {
    ($name:ident, $input:ty, $output:ty, $src:ident, $dst:ident, $instruction:literal, $features:literal) => {
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name(value: $input) -> $output {
            let result;
            // SAFETY: the conversion accesses only the given registers.
            unsafe {
                crate::arch::asm!($instruction, lateout($dst) result, in($src) value,
                                  options(nomem, nostack));
            }
            result
        }
    };
}

macro_rules! convert_scaled {
    ($name:ident, $input:ty, $output:ty, $src:ident, $dst:ident, $instruction:literal, $features:literal) => {
        #[rustc_legacy_const_generics(1)]
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name<const N: i32>(value: $input) -> $output {
            let result;
            // SAFETY: monomorphization checks N against the integer operand width.
            unsafe {
                crate::arch::asm!($instruction, lateout($dst) result, in($src) value,
                                  const N, options(nomem, nostack));
            }
            result
        }
    };
}

macro_rules! convert_narrow_high {
    ($name:ident, $low:ty, $input:ty, $output:ty, $instruction:literal, $features:literal) => {
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name(low: $low, value: $input) -> $output {
            let result;
            // SAFETY: the two writes target a separate register, preserving
            // the low half across the conversion of the high half.
            unsafe {
                crate::arch::asm!("fmov {0:d}, {1:d}", $instruction,
                                  out(vreg) result, in(vreg) low, in(vreg) value,
                                  options(nomem, nostack));
            }
            result
        }
    };
}

neon_unary!(vcvt_f16_f32, float32x4_t, float16x4_t, "fcvtn {0:v}.4h, {1:v}.4s");
neon_unary!(vcvt_f16_s16, int16x4_t, float16x4_t, "scvtf {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vcvt_f16_u16, uint16x4_t, float16x4_t, "ucvtf {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vcvt_f32_f16, float16x4_t, float32x4_t, "fcvtl {0:v}.4s, {1:v}.4h");
neon_unary!(vcvt_f32_f64, float64x2_t, float32x2_t, "fcvtn {0:v}.2s, {1:v}.2d");
neon_unary!(vcvt_f32_s32, int32x2_t, float32x2_t, "scvtf {0:v}.2s, {1:v}.2s");
neon_unary!(vcvt_f32_u32, uint32x2_t, float32x2_t, "ucvtf {0:v}.2s, {1:v}.2s");
neon_unary!(vcvt_f64_f32, float32x2_t, float64x2_t, "fcvtl {0:v}.2d, {1:v}.2s");
neon_unary!(vcvt_f64_s64, int64x1_t, float64x1_t, "scvtf {0:d}, {1:d}");
neon_unary!(vcvt_f64_u64, uint64x1_t, float64x1_t, "ucvtf {0:d}, {1:d}");
convert_narrow_high!(
    vcvt_high_f16_f32, float16x4_t, float32x4_t, float16x8_t,
    "fcvtn2 {0:v}.8h, {2:v}.4s", "neon"
);
neon_unary!(vcvt_high_f32_f16, float16x8_t, float32x4_t, "fcvtl2 {0:v}.4s, {1:v}.8h");
convert_narrow_high!(
    vcvt_high_f32_f64, float32x2_t, float64x2_t, float32x4_t,
    "fcvtn2 {0:v}.4s, {2:v}.2d", "neon"
);
neon_unary!(vcvt_high_f64_f32, float32x4_t, float64x2_t, "fcvtl2 {0:v}.2d, {1:v}.4s");
convert_scaled!(
    vcvt_n_f16_s16, int16x4_t, float16x4_t, vreg, vreg,
    "scvtf {0:v}.4h, {1:v}.4h, #{2}", "neon,fp16"
);
convert_scaled!(
    vcvt_n_f16_u16, uint16x4_t, float16x4_t, vreg, vreg,
    "ucvtf {0:v}.4h, {1:v}.4h, #{2}", "neon,fp16"
);
convert_scaled!(
    vcvt_n_f32_s32, int32x2_t, float32x2_t, vreg, vreg,
    "scvtf {0:v}.2s, {1:v}.2s, #{2}", "neon"
);
convert_scaled!(
    vcvt_n_f32_u32, uint32x2_t, float32x2_t, vreg, vreg,
    "ucvtf {0:v}.2s, {1:v}.2s, #{2}", "neon"
);
convert_scaled!(vcvt_n_f64_s64, int64x1_t, float64x1_t, vreg, vreg, "scvtf {0:d}, {1:d}, #{2}", "neon");
convert_scaled!(vcvt_n_f64_u64, uint64x1_t, float64x1_t, vreg, vreg, "ucvtf {0:d}, {1:d}, #{2}", "neon");
convert_scaled!(
    vcvt_n_s16_f16, float16x4_t, int16x4_t, vreg, vreg,
    "fcvtzs {0:v}.4h, {1:v}.4h, #{2}", "neon,fp16"
);
convert_scaled!(
    vcvt_n_s32_f32, float32x2_t, int32x2_t, vreg, vreg,
    "fcvtzs {0:v}.2s, {1:v}.2s, #{2}", "neon"
);
convert_scaled!(vcvt_n_s64_f64, float64x1_t, int64x1_t, vreg, vreg, "fcvtzs {0:d}, {1:d}, #{2}", "neon");
convert_scaled!(
    vcvt_n_u16_f16, float16x4_t, uint16x4_t, vreg, vreg,
    "fcvtzu {0:v}.4h, {1:v}.4h, #{2}", "neon,fp16"
);
convert_scaled!(
    vcvt_n_u32_f32, float32x2_t, uint32x2_t, vreg, vreg,
    "fcvtzu {0:v}.2s, {1:v}.2s, #{2}", "neon"
);
convert_scaled!(vcvt_n_u64_f64, float64x1_t, uint64x1_t, vreg, vreg, "fcvtzu {0:d}, {1:d}, #{2}", "neon");
neon_unary!(vcvt_s16_f16, float16x4_t, int16x4_t, "fcvtzs {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vcvt_s32_f32, float32x2_t, int32x2_t, "fcvtzs {0:v}.2s, {1:v}.2s");
neon_unary!(vcvt_s64_f64, float64x1_t, int64x1_t, "fcvtzs {0:d}, {1:d}");
neon_unary!(vcvt_u16_f16, float16x4_t, uint16x4_t, "fcvtzu {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vcvt_u32_f32, float32x2_t, uint32x2_t, "fcvtzu {0:v}.2s, {1:v}.2s");
neon_unary!(vcvt_u64_f64, float64x1_t, uint64x1_t, "fcvtzu {0:d}, {1:d}");
convert_registers!(vcvtd_f64_s64, i64, f64, reg, vreg, "scvtf {0:d}, {1:x}", "neon");
convert_registers!(vcvtd_f64_u64, u64, f64, reg, vreg, "ucvtf {0:d}, {1:x}", "neon");
convert_scaled!(vcvtd_n_f64_s64, i64, f64, reg, vreg, "scvtf {0:d}, {1:x}, #{2}", "neon");
convert_scaled!(vcvtd_n_f64_u64, u64, f64, reg, vreg, "ucvtf {0:d}, {1:x}, #{2}", "neon");
convert_scaled!(vcvtd_n_s64_f64, f64, i64, vreg, reg, "fcvtzs {0:x}, {1:d}, #{2}", "neon");
convert_scaled!(vcvtd_n_u64_f64, f64, u64, vreg, reg, "fcvtzu {0:x}, {1:d}, #{2}", "neon");
convert_registers!(vcvtd_s64_f64, f64, i64, vreg, reg, "fcvtzs {0:x}, {1:d}", "neon");
convert_registers!(vcvtd_u64_f64, f64, u64, vreg, reg, "fcvtzu {0:x}, {1:d}", "neon");
neon_unary!(vcvtq_f16_s16, int16x8_t, float16x8_t, "scvtf {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vcvtq_f16_u16, uint16x8_t, float16x8_t, "ucvtf {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vcvtq_f32_u32, uint32x4_t, float32x4_t, "ucvtf {0:v}.4s, {1:v}.4s");
neon_unary!(vcvtq_f64_u64, uint64x2_t, float64x2_t, "ucvtf {0:v}.2d, {1:v}.2d");
convert_scaled!(
    vcvtq_n_f16_s16, int16x8_t, float16x8_t, vreg, vreg,
    "scvtf {0:v}.8h, {1:v}.8h, #{2}", "neon,fp16"
);
convert_scaled!(
    vcvtq_n_f16_u16, uint16x8_t, float16x8_t, vreg, vreg,
    "ucvtf {0:v}.8h, {1:v}.8h, #{2}", "neon,fp16"
);
convert_scaled!(
    vcvtq_n_f32_s32, int32x4_t, float32x4_t, vreg, vreg,
    "scvtf {0:v}.4s, {1:v}.4s, #{2}", "neon"
);
convert_scaled!(
    vcvtq_n_f32_u32, uint32x4_t, float32x4_t, vreg, vreg,
    "ucvtf {0:v}.4s, {1:v}.4s, #{2}", "neon"
);
convert_scaled!(
    vcvtq_n_f64_s64, int64x2_t, float64x2_t, vreg, vreg,
    "scvtf {0:v}.2d, {1:v}.2d, #{2}", "neon"
);
convert_scaled!(
    vcvtq_n_f64_u64, uint64x2_t, float64x2_t, vreg, vreg,
    "ucvtf {0:v}.2d, {1:v}.2d, #{2}", "neon"
);
convert_scaled!(
    vcvtq_n_s16_f16, float16x8_t, int16x8_t, vreg, vreg,
    "fcvtzs {0:v}.8h, {1:v}.8h, #{2}", "neon,fp16"
);
convert_scaled!(
    vcvtq_n_s32_f32, float32x4_t, int32x4_t, vreg, vreg,
    "fcvtzs {0:v}.4s, {1:v}.4s, #{2}", "neon"
);
convert_scaled!(
    vcvtq_n_s64_f64, float64x2_t, int64x2_t, vreg, vreg,
    "fcvtzs {0:v}.2d, {1:v}.2d, #{2}", "neon"
);
convert_scaled!(
    vcvtq_n_u16_f16, float16x8_t, uint16x8_t, vreg, vreg,
    "fcvtzu {0:v}.8h, {1:v}.8h, #{2}", "neon,fp16"
);
convert_scaled!(
    vcvtq_n_u32_f32, float32x4_t, uint32x4_t, vreg, vreg,
    "fcvtzu {0:v}.4s, {1:v}.4s, #{2}", "neon"
);
convert_scaled!(
    vcvtq_n_u64_f64, float64x2_t, uint64x2_t, vreg, vreg,
    "fcvtzu {0:v}.2d, {1:v}.2d, #{2}", "neon"
);
neon_unary!(vcvtq_s16_f16, float16x8_t, int16x8_t, "fcvtzs {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vcvtq_u16_f16, float16x8_t, uint16x8_t, "fcvtzu {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vcvtq_u32_f32, float32x4_t, uint32x4_t, "fcvtzu {0:v}.4s, {1:v}.4s");
neon_unary!(vcvtq_u64_f64, float64x2_t, uint64x2_t, "fcvtzu {0:v}.2d, {1:v}.2d");
convert_registers!(vcvts_f32_s32, i32, f32, reg, vreg, "scvtf {0:s}, {1:w}", "neon");
convert_registers!(vcvts_f32_u32, u32, f32, reg, vreg, "ucvtf {0:s}, {1:w}", "neon");
convert_scaled!(vcvts_n_f32_s32, i32, f32, reg, vreg, "scvtf {0:s}, {1:w}, #{2}", "neon");
convert_scaled!(vcvts_n_f32_u32, u32, f32, reg, vreg, "ucvtf {0:s}, {1:w}, #{2}", "neon");
convert_scaled!(vcvts_n_s32_f32, f32, i32, vreg, reg, "fcvtzs {0:w}, {1:s}, #{2}", "neon");
convert_scaled!(vcvts_n_u32_f32, f32, u32, vreg, reg, "fcvtzu {0:w}, {1:s}, #{2}", "neon");
convert_registers!(vcvts_s32_f32, f32, i32, vreg, reg, "fcvtzs {0:w}, {1:s}", "neon");
convert_registers!(vcvts_u32_f32, f32, u32, vreg, reg, "fcvtzu {0:w}, {1:s}", "neon");

neon_unary!(vcvta_s16_f16, float16x4_t, int16x4_t, "fcvtas {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vcvta_s32_f32, float32x2_t, int32x2_t, "fcvtas {0:v}.2s, {1:v}.2s");
neon_unary!(vcvta_s64_f64, float64x1_t, int64x1_t, "fcvtas {0:d}, {1:d}");
neon_unary!(vcvta_u16_f16, float16x4_t, uint16x4_t, "fcvtau {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vcvta_u32_f32, float32x2_t, uint32x2_t, "fcvtau {0:v}.2s, {1:v}.2s");
neon_unary!(vcvta_u64_f64, float64x1_t, uint64x1_t, "fcvtau {0:d}, {1:d}");
convert_registers!(vcvtad_s64_f64, f64, i64, vreg, reg, "fcvtas {0:x}, {1:d}", "neon");
convert_registers!(vcvtad_u64_f64, f64, u64, vreg, reg, "fcvtau {0:x}, {1:d}", "neon");
neon_unary!(vcvtaq_s16_f16, float16x8_t, int16x8_t, "fcvtas {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vcvtaq_s32_f32, float32x4_t, int32x4_t, "fcvtas {0:v}.4s, {1:v}.4s");
neon_unary!(vcvtaq_s64_f64, float64x2_t, int64x2_t, "fcvtas {0:v}.2d, {1:v}.2d");
neon_unary!(vcvtaq_u16_f16, float16x8_t, uint16x8_t, "fcvtau {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vcvtaq_u64_f64, float64x2_t, uint64x2_t, "fcvtau {0:v}.2d, {1:v}.2d");
convert_registers!(vcvtas_s32_f32, f32, i32, vreg, reg, "fcvtas {0:w}, {1:s}", "neon");
convert_registers!(vcvtas_u32_f32, f32, u32, vreg, reg, "fcvtau {0:w}, {1:s}", "neon");

neon_unary!(vcvtm_s16_f16, float16x4_t, int16x4_t, "fcvtms {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vcvtm_s32_f32, float32x2_t, int32x2_t, "fcvtms {0:v}.2s, {1:v}.2s");
neon_unary!(vcvtm_s64_f64, float64x1_t, int64x1_t, "fcvtms {0:d}, {1:d}");
neon_unary!(vcvtm_u16_f16, float16x4_t, uint16x4_t, "fcvtmu {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vcvtm_u32_f32, float32x2_t, uint32x2_t, "fcvtmu {0:v}.2s, {1:v}.2s");
neon_unary!(vcvtm_u64_f64, float64x1_t, uint64x1_t, "fcvtmu {0:d}, {1:d}");
convert_registers!(vcvtmd_s64_f64, f64, i64, vreg, reg, "fcvtms {0:x}, {1:d}", "neon");
convert_registers!(vcvtmd_u64_f64, f64, u64, vreg, reg, "fcvtmu {0:x}, {1:d}", "neon");
neon_unary!(vcvtmq_s16_f16, float16x8_t, int16x8_t, "fcvtms {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vcvtmq_s32_f32, float32x4_t, int32x4_t, "fcvtms {0:v}.4s, {1:v}.4s");
neon_unary!(vcvtmq_s64_f64, float64x2_t, int64x2_t, "fcvtms {0:v}.2d, {1:v}.2d");
neon_unary!(vcvtmq_u16_f16, float16x8_t, uint16x8_t, "fcvtmu {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vcvtmq_u32_f32, float32x4_t, uint32x4_t, "fcvtmu {0:v}.4s, {1:v}.4s");
neon_unary!(vcvtmq_u64_f64, float64x2_t, uint64x2_t, "fcvtmu {0:v}.2d, {1:v}.2d");
convert_registers!(vcvtms_s32_f32, f32, i32, vreg, reg, "fcvtms {0:w}, {1:s}", "neon");
convert_registers!(vcvtms_u32_f32, f32, u32, vreg, reg, "fcvtmu {0:w}, {1:s}", "neon");

neon_unary!(vcvtn_s16_f16, float16x4_t, int16x4_t, "fcvtns {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vcvtn_s32_f32, float32x2_t, int32x2_t, "fcvtns {0:v}.2s, {1:v}.2s");
neon_unary!(vcvtn_s64_f64, float64x1_t, int64x1_t, "fcvtns {0:d}, {1:d}");
neon_unary!(vcvtn_u16_f16, float16x4_t, uint16x4_t, "fcvtnu {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vcvtn_u32_f32, float32x2_t, uint32x2_t, "fcvtnu {0:v}.2s, {1:v}.2s");
neon_unary!(vcvtn_u64_f64, float64x1_t, uint64x1_t, "fcvtnu {0:d}, {1:d}");
convert_registers!(vcvtnd_s64_f64, f64, i64, vreg, reg, "fcvtns {0:x}, {1:d}", "neon");
convert_registers!(vcvtnd_u64_f64, f64, u64, vreg, reg, "fcvtnu {0:x}, {1:d}", "neon");
neon_unary!(vcvtnq_s16_f16, float16x8_t, int16x8_t, "fcvtns {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vcvtnq_u16_f16, float16x8_t, uint16x8_t, "fcvtnu {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vcvtnq_u32_f32, float32x4_t, uint32x4_t, "fcvtnu {0:v}.4s, {1:v}.4s");
neon_unary!(vcvtnq_u64_f64, float64x2_t, uint64x2_t, "fcvtnu {0:v}.2d, {1:v}.2d");
convert_registers!(vcvtns_s32_f32, f32, i32, vreg, reg, "fcvtns {0:w}, {1:s}", "neon");
convert_registers!(vcvtns_u32_f32, f32, u32, vreg, reg, "fcvtnu {0:w}, {1:s}", "neon");

neon_unary!(vcvtp_s16_f16, float16x4_t, int16x4_t, "fcvtps {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vcvtp_s32_f32, float32x2_t, int32x2_t, "fcvtps {0:v}.2s, {1:v}.2s");
neon_unary!(vcvtp_s64_f64, float64x1_t, int64x1_t, "fcvtps {0:d}, {1:d}");
neon_unary!(vcvtp_u16_f16, float16x4_t, uint16x4_t, "fcvtpu {0:v}.4h, {1:v}.4h", "fp16");
neon_unary!(vcvtp_u32_f32, float32x2_t, uint32x2_t, "fcvtpu {0:v}.2s, {1:v}.2s");
neon_unary!(vcvtp_u64_f64, float64x1_t, uint64x1_t, "fcvtpu {0:d}, {1:d}");
convert_registers!(vcvtpd_s64_f64, f64, i64, vreg, reg, "fcvtps {0:x}, {1:d}", "neon");
convert_registers!(vcvtpd_u64_f64, f64, u64, vreg, reg, "fcvtpu {0:x}, {1:d}", "neon");
neon_unary!(vcvtpq_s16_f16, float16x8_t, int16x8_t, "fcvtps {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vcvtpq_s32_f32, float32x4_t, int32x4_t, "fcvtps {0:v}.4s, {1:v}.4s");
neon_unary!(vcvtpq_s64_f64, float64x2_t, int64x2_t, "fcvtps {0:v}.2d, {1:v}.2d");
neon_unary!(vcvtpq_u16_f16, float16x8_t, uint16x8_t, "fcvtpu {0:v}.8h, {1:v}.8h", "fp16");
neon_unary!(vcvtpq_u32_f32, float32x4_t, uint32x4_t, "fcvtpu {0:v}.4s, {1:v}.4s");
neon_unary!(vcvtpq_u64_f64, float64x2_t, uint64x2_t, "fcvtpu {0:v}.2d, {1:v}.2d");
convert_registers!(vcvtps_s32_f32, f32, i32, vreg, reg, "fcvtps {0:w}, {1:s}", "neon");
convert_registers!(vcvtps_u32_f32, f32, u32, vreg, reg, "fcvtpu {0:w}, {1:s}", "neon");

neon_unary!(vcvtx_f32_f64, float64x2_t, float32x2_t, "fcvtxn {0:v}.2s, {1:v}.2d");
convert_narrow_high!(
    vcvtx_high_f32_f64, float32x2_t, float64x2_t, float32x4_t,
    "fcvtxn2 {0:v}.4s, {2:v}.2d", "neon"
);
neon_unary!(vcvtxd_f32_f64, f64, f32, "fcvtxn {0:s}, {1:d}");
