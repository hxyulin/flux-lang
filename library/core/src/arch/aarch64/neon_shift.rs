//! AArch64 shifts with compile-time immediates.
use super::*;

macro_rules! shift {
    ($name:ident, $input:ty, $output:ty, $operation:literal, $features:literal) => {
        #[rustc_legacy_const_generics(1)]
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name<const N: i32>(value: $input) -> $output {
            let result;
            // SAFETY: monomorphization checks the immediate for this operation.
            unsafe {
                crate::arch::asm!($operation, lateout(vreg) result, in(vreg) value, const N,
                                  options(nomem, nostack));
            }
            result
        }
    };
}

macro_rules! shift_accumulate {
    ($name:ident, $acc:ty, $input:ty, $operation:literal, $features:literal) => {
        #[rustc_legacy_const_generics(2)]
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name<const N: i32>(mut acc: $acc, value: $input) -> $acc {
            // SAFETY: the immediate is checked before emitting the instruction.
            unsafe {
                crate::arch::asm!($operation, inout(vreg) acc, in(vreg) value, const N,
                                  options(nomem, nostack));
            }
            acc
        }
    };
}

macro_rules! shift_narrow_high {
    ($name:ident, $low:ty, $input:ty, $output:ty, $operation:literal, $features:literal) => {
        #[rustc_legacy_const_generics(2)]
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name<const N: i32>(low: $low, value: $input) -> $output {
            let result;
            // SAFETY: the separate output keeps the narrowing input live
            // after copying the low half. The immediate is checked.
            unsafe {
                crate::arch::asm!("fmov {0:d}, {1:d}", $operation,
                                  out(vreg) result, in(vreg) low, in(vreg) value, const N,
                                  options(nomem, nostack));
            }
            result
        }
    };
}

macro_rules! shift_widen {
    ($name:ident, $input:ty, $output:ty, $widen:literal, $shift:literal, $features:literal) => {
        #[rustc_legacy_const_generics(1)]
        #[inline]
        #[target_feature(enable = $features)]
        pub fn $name<const N: i32>(value: $input) -> $output {
            let result;
            // SAFETY: widening first makes every permitted immediate fit
            // the destination lane width, even at the full source width.
            unsafe {
                crate::arch::asm!($widen, $shift, out(vreg) result, in(vreg) value,
                                  const N, options(nomem, nostack));
            }
            result
        }
    };
}

shift_narrow_high!(
    vqrshrn_high_n_s16, int8x8_t, int16x8_t, int8x16_t,
    "sqrshrn2 {0:v}.16b, {2:v}.8h, #{3}",
    "neon"
);
shift_narrow_high!(
    vqrshrn_high_n_s32, int16x4_t, int32x4_t, int16x8_t,
    "sqrshrn2 {0:v}.8h, {2:v}.4s, #{3}",
    "neon"
);
shift_narrow_high!(
    vqrshrn_high_n_s64, int32x2_t, int64x2_t, int32x4_t,
    "sqrshrn2 {0:v}.4s, {2:v}.2d, #{3}",
    "neon"
);
shift_narrow_high!(
    vqrshrn_high_n_u16, uint8x8_t, uint16x8_t, uint8x16_t,
    "uqrshrn2 {0:v}.16b, {2:v}.8h, #{3}",
    "neon"
);
shift_narrow_high!(
    vqrshrn_high_n_u32, uint16x4_t, uint32x4_t, uint16x8_t,
    "uqrshrn2 {0:v}.8h, {2:v}.4s, #{3}",
    "neon"
);
shift_narrow_high!(
    vqrshrn_high_n_u64, uint32x2_t, uint64x2_t, uint32x4_t,
    "uqrshrn2 {0:v}.4s, {2:v}.2d, #{3}",
    "neon"
);
shift!(vqrshrn_n_s16, int16x8_t, int8x8_t, "sqrshrn {0:v}.8b, {1:v}.8h, #{2}", "neon");
shift!(vqrshrn_n_s32, int32x4_t, int16x4_t, "sqrshrn {0:v}.4h, {1:v}.4s, #{2}", "neon");
shift!(vqrshrn_n_s64, int64x2_t, int32x2_t, "sqrshrn {0:v}.2s, {1:v}.2d, #{2}", "neon");
shift!(vqrshrn_n_u16, uint16x8_t, uint8x8_t, "uqrshrn {0:v}.8b, {1:v}.8h, #{2}", "neon");
shift!(vqrshrn_n_u32, uint32x4_t, uint16x4_t, "uqrshrn {0:v}.4h, {1:v}.4s, #{2}", "neon");
shift!(vqrshrn_n_u64, uint64x2_t, uint32x2_t, "uqrshrn {0:v}.2s, {1:v}.2d, #{2}", "neon");
shift!(vqrshrnd_n_s64, i64, i32, "sqrshrn {0:s}, {1:d}, #{2}", "neon");
shift!(vqrshrnd_n_u64, u64, u32, "uqrshrn {0:s}, {1:d}, #{2}", "neon");
shift!(vqrshrnh_n_s16, i16, i8, "sqrshrn {0:b}, {1:h}, #{2}", "neon");
shift!(vqrshrnh_n_u16, u16, u8, "uqrshrn {0:b}, {1:h}, #{2}", "neon");
shift!(vqrshrns_n_s32, i32, i16, "sqrshrn {0:h}, {1:s}, #{2}", "neon");
shift!(vqrshrns_n_u32, u32, u16, "uqrshrn {0:h}, {1:s}, #{2}", "neon");

shift_narrow_high!(
    vqrshrun_high_n_s16, uint8x8_t, int16x8_t, uint8x16_t,
    "sqrshrun2 {0:v}.16b, {2:v}.8h, #{3}",
    "neon"
);
shift_narrow_high!(
    vqrshrun_high_n_s32, uint16x4_t, int32x4_t, uint16x8_t,
    "sqrshrun2 {0:v}.8h, {2:v}.4s, #{3}",
    "neon"
);
shift_narrow_high!(
    vqrshrun_high_n_s64, uint32x2_t, int64x2_t, uint32x4_t,
    "sqrshrun2 {0:v}.4s, {2:v}.2d, #{3}",
    "neon"
);
shift!(vqrshrun_n_s16, int16x8_t, uint8x8_t, "sqrshrun {0:v}.8b, {1:v}.8h, #{2}", "neon");
shift!(vqrshrun_n_s32, int32x4_t, uint16x4_t, "sqrshrun {0:v}.4h, {1:v}.4s, #{2}", "neon");
shift!(vqrshrun_n_s64, int64x2_t, uint32x2_t, "sqrshrun {0:v}.2s, {1:v}.2d, #{2}", "neon");
shift!(vqrshrund_n_s64, i64, u32, "sqrshrun {0:s}, {1:d}, #{2}", "neon");
shift!(vqrshrunh_n_s16, i16, u8, "sqrshrun {0:b}, {1:h}, #{2}", "neon");
shift!(vqrshruns_n_s32, i32, u16, "sqrshrun {0:h}, {1:s}, #{2}", "neon");

shift!(vqshl_n_s16, int16x4_t, int16x4_t, "sqshl {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift!(vqshl_n_s32, int32x2_t, int32x2_t, "sqshl {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift!(vqshl_n_s64, int64x1_t, int64x1_t, "sqshl {0:d}, {1:d}, #{2}", "neon");
shift!(vqshl_n_s8, int8x8_t, int8x8_t, "sqshl {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift!(vqshl_n_u16, uint16x4_t, uint16x4_t, "uqshl {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift!(vqshl_n_u32, uint32x2_t, uint32x2_t, "uqshl {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift!(vqshl_n_u64, uint64x1_t, uint64x1_t, "uqshl {0:d}, {1:d}, #{2}", "neon");
shift!(vqshl_n_u8, uint8x8_t, uint8x8_t, "uqshl {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift!(vqshlb_n_s8, i8, i8, "sqshl {0:b}, {1:b}, #{2}", "neon");
shift!(vqshlb_n_u8, u8, u8, "uqshl {0:b}, {1:b}, #{2}", "neon");
shift!(vqshld_n_s64, i64, i64, "sqshl {0:d}, {1:d}, #{2}", "neon");
shift!(vqshld_n_u64, u64, u64, "uqshl {0:d}, {1:d}, #{2}", "neon");
shift!(vqshlh_n_s16, i16, i16, "sqshl {0:h}, {1:h}, #{2}", "neon");
shift!(vqshlh_n_u16, u16, u16, "uqshl {0:h}, {1:h}, #{2}", "neon");
shift!(vqshlq_n_s16, int16x8_t, int16x8_t, "sqshl {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift!(vqshlq_n_s32, int32x4_t, int32x4_t, "sqshl {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift!(vqshlq_n_s64, int64x2_t, int64x2_t, "sqshl {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift!(vqshlq_n_s8, int8x16_t, int8x16_t, "sqshl {0:v}.16b, {1:v}.16b, #{2}", "neon");
shift!(vqshlq_n_u16, uint16x8_t, uint16x8_t, "uqshl {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift!(vqshlq_n_u32, uint32x4_t, uint32x4_t, "uqshl {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift!(vqshlq_n_u64, uint64x2_t, uint64x2_t, "uqshl {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift!(vqshlq_n_u8, uint8x16_t, uint8x16_t, "uqshl {0:v}.16b, {1:v}.16b, #{2}", "neon");
shift!(vqshls_n_s32, i32, i32, "sqshl {0:s}, {1:s}, #{2}", "neon");
shift!(vqshls_n_u32, u32, u32, "uqshl {0:s}, {1:s}, #{2}", "neon");

shift!(vqshlu_n_s16, int16x4_t, uint16x4_t, "sqshlu {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift!(vqshlu_n_s32, int32x2_t, uint32x2_t, "sqshlu {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift!(vqshlu_n_s64, int64x1_t, uint64x1_t, "sqshlu {0:d}, {1:d}, #{2}", "neon");
shift!(vqshlu_n_s8, int8x8_t, uint8x8_t, "sqshlu {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift!(vqshlub_n_s8, i8, u8, "sqshlu {0:b}, {1:b}, #{2}", "neon");
shift!(vqshlud_n_s64, i64, u64, "sqshlu {0:d}, {1:d}, #{2}", "neon");
shift!(vqshluh_n_s16, i16, u16, "sqshlu {0:h}, {1:h}, #{2}", "neon");
shift!(vqshluq_n_s16, int16x8_t, uint16x8_t, "sqshlu {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift!(vqshluq_n_s32, int32x4_t, uint32x4_t, "sqshlu {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift!(vqshluq_n_s64, int64x2_t, uint64x2_t, "sqshlu {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift!(vqshluq_n_s8, int8x16_t, uint8x16_t, "sqshlu {0:v}.16b, {1:v}.16b, #{2}", "neon");
shift!(vqshlus_n_s32, i32, u32, "sqshlu {0:s}, {1:s}, #{2}", "neon");

shift_narrow_high!(
    vqshrn_high_n_s16, int8x8_t, int16x8_t, int8x16_t,
    "sqshrn2 {0:v}.16b, {2:v}.8h, #{3}",
    "neon"
);
shift_narrow_high!(
    vqshrn_high_n_s32, int16x4_t, int32x4_t, int16x8_t,
    "sqshrn2 {0:v}.8h, {2:v}.4s, #{3}",
    "neon"
);
shift_narrow_high!(
    vqshrn_high_n_s64, int32x2_t, int64x2_t, int32x4_t,
    "sqshrn2 {0:v}.4s, {2:v}.2d, #{3}",
    "neon"
);
shift_narrow_high!(
    vqshrn_high_n_u16, uint8x8_t, uint16x8_t, uint8x16_t,
    "uqshrn2 {0:v}.16b, {2:v}.8h, #{3}",
    "neon"
);
shift_narrow_high!(
    vqshrn_high_n_u32, uint16x4_t, uint32x4_t, uint16x8_t,
    "uqshrn2 {0:v}.8h, {2:v}.4s, #{3}",
    "neon"
);
shift_narrow_high!(
    vqshrn_high_n_u64, uint32x2_t, uint64x2_t, uint32x4_t,
    "uqshrn2 {0:v}.4s, {2:v}.2d, #{3}",
    "neon"
);
shift!(vqshrn_n_s16, int16x8_t, int8x8_t, "sqshrn {0:v}.8b, {1:v}.8h, #{2}", "neon");
shift!(vqshrn_n_s32, int32x4_t, int16x4_t, "sqshrn {0:v}.4h, {1:v}.4s, #{2}", "neon");
shift!(vqshrn_n_s64, int64x2_t, int32x2_t, "sqshrn {0:v}.2s, {1:v}.2d, #{2}", "neon");
shift!(vqshrn_n_u16, uint16x8_t, uint8x8_t, "uqshrn {0:v}.8b, {1:v}.8h, #{2}", "neon");
shift!(vqshrn_n_u32, uint32x4_t, uint16x4_t, "uqshrn {0:v}.4h, {1:v}.4s, #{2}", "neon");
shift!(vqshrn_n_u64, uint64x2_t, uint32x2_t, "uqshrn {0:v}.2s, {1:v}.2d, #{2}", "neon");
shift!(vqshrnd_n_s64, i64, i32, "sqshrn {0:s}, {1:d}, #{2}", "neon");
shift!(vqshrnd_n_u64, u64, u32, "uqshrn {0:s}, {1:d}, #{2}", "neon");
shift!(vqshrnh_n_s16, i16, i8, "sqshrn {0:b}, {1:h}, #{2}", "neon");
shift!(vqshrnh_n_u16, u16, u8, "uqshrn {0:b}, {1:h}, #{2}", "neon");
shift!(vqshrns_n_s32, i32, i16, "sqshrn {0:h}, {1:s}, #{2}", "neon");
shift!(vqshrns_n_u32, u32, u16, "uqshrn {0:h}, {1:s}, #{2}", "neon");

shift_narrow_high!(
    vqshrun_high_n_s16, uint8x8_t, int16x8_t, uint8x16_t,
    "sqshrun2 {0:v}.16b, {2:v}.8h, #{3}",
    "neon"
);
shift_narrow_high!(
    vqshrun_high_n_s32, uint16x4_t, int32x4_t, uint16x8_t,
    "sqshrun2 {0:v}.8h, {2:v}.4s, #{3}",
    "neon"
);
shift_narrow_high!(
    vqshrun_high_n_s64, uint32x2_t, int64x2_t, uint32x4_t,
    "sqshrun2 {0:v}.4s, {2:v}.2d, #{3}",
    "neon"
);
shift!(vqshrun_n_s16, int16x8_t, uint8x8_t, "sqshrun {0:v}.8b, {1:v}.8h, #{2}", "neon");
shift!(vqshrun_n_s64, int64x2_t, uint32x2_t, "sqshrun {0:v}.2s, {1:v}.2d, #{2}", "neon");
shift!(vqshrund_n_s64, i64, u32, "sqshrun {0:s}, {1:d}, #{2}", "neon");
shift!(vqshrunh_n_s16, i16, u8, "sqshrun {0:b}, {1:h}, #{2}", "neon");
shift!(vqshruns_n_s32, i32, u16, "sqshrun {0:h}, {1:s}, #{2}", "neon");

shift!(vrshr_n_s16, int16x4_t, int16x4_t, "srshr {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift!(vrshr_n_s32, int32x2_t, int32x2_t, "srshr {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift!(vrshr_n_s64, int64x1_t, int64x1_t, "srshr {0:d}, {1:d}, #{2}", "neon");
shift!(vrshr_n_s8, int8x8_t, int8x8_t, "srshr {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift!(vrshr_n_u16, uint16x4_t, uint16x4_t, "urshr {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift!(vrshr_n_u32, uint32x2_t, uint32x2_t, "urshr {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift!(vrshr_n_u64, uint64x1_t, uint64x1_t, "urshr {0:d}, {1:d}, #{2}", "neon");
shift!(vrshr_n_u8, uint8x8_t, uint8x8_t, "urshr {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift!(vrshrd_n_s64, i64, i64, "srshr {0:d}, {1:d}, #{2}", "neon");
shift!(vrshrd_n_u64, u64, u64, "urshr {0:d}, {1:d}, #{2}", "neon");
shift!(vrshrq_n_s16, int16x8_t, int16x8_t, "srshr {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift!(vrshrq_n_s32, int32x4_t, int32x4_t, "srshr {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift!(vrshrq_n_s64, int64x2_t, int64x2_t, "srshr {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift!(vrshrq_n_s8, int8x16_t, int8x16_t, "srshr {0:v}.16b, {1:v}.16b, #{2}", "neon");
shift!(vrshrq_n_u16, uint16x8_t, uint16x8_t, "urshr {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift!(vrshrq_n_u32, uint32x4_t, uint32x4_t, "urshr {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift!(vrshrq_n_u64, uint64x2_t, uint64x2_t, "urshr {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift!(vrshrq_n_u8, uint8x16_t, uint8x16_t, "urshr {0:v}.16b, {1:v}.16b, #{2}", "neon");

shift_narrow_high!(
    vrshrn_high_n_s16, int8x8_t, int16x8_t, int8x16_t,
    "rshrn2 {0:v}.16b, {2:v}.8h, #{3}",
    "neon"
);
shift_narrow_high!(
    vrshrn_high_n_s32, int16x4_t, int32x4_t, int16x8_t,
    "rshrn2 {0:v}.8h, {2:v}.4s, #{3}",
    "neon"
);
shift_narrow_high!(
    vrshrn_high_n_s64, int32x2_t, int64x2_t, int32x4_t,
    "rshrn2 {0:v}.4s, {2:v}.2d, #{3}",
    "neon"
);
shift_narrow_high!(
    vrshrn_high_n_u16, uint8x8_t, uint16x8_t, uint8x16_t,
    "rshrn2 {0:v}.16b, {2:v}.8h, #{3}",
    "neon"
);
shift_narrow_high!(
    vrshrn_high_n_u32, uint16x4_t, uint32x4_t, uint16x8_t,
    "rshrn2 {0:v}.8h, {2:v}.4s, #{3}",
    "neon"
);
shift_narrow_high!(
    vrshrn_high_n_u64, uint32x2_t, uint64x2_t, uint32x4_t,
    "rshrn2 {0:v}.4s, {2:v}.2d, #{3}",
    "neon"
);
shift!(vrshrn_n_s16, int16x8_t, int8x8_t, "rshrn {0:v}.8b, {1:v}.8h, #{2}", "neon");
shift!(vrshrn_n_s32, int32x4_t, int16x4_t, "rshrn {0:v}.4h, {1:v}.4s, #{2}", "neon");
shift!(vrshrn_n_s64, int64x2_t, int32x2_t, "rshrn {0:v}.2s, {1:v}.2d, #{2}", "neon");
shift!(vrshrn_n_u16, uint16x8_t, uint8x8_t, "rshrn {0:v}.8b, {1:v}.8h, #{2}", "neon");
shift!(vrshrn_n_u32, uint32x4_t, uint16x4_t, "rshrn {0:v}.4h, {1:v}.4s, #{2}", "neon");
shift!(vrshrn_n_u64, uint64x2_t, uint32x2_t, "rshrn {0:v}.2s, {1:v}.2d, #{2}", "neon");

shift_accumulate!(vrsra_n_s16, int16x4_t, int16x4_t, "srsra {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift_accumulate!(vrsra_n_s32, int32x2_t, int32x2_t, "srsra {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift_accumulate!(vrsra_n_s64, int64x1_t, int64x1_t, "srsra {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vrsra_n_s8, int8x8_t, int8x8_t, "srsra {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift_accumulate!(vrsra_n_u16, uint16x4_t, uint16x4_t, "ursra {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift_accumulate!(vrsra_n_u32, uint32x2_t, uint32x2_t, "ursra {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift_accumulate!(vrsra_n_u64, uint64x1_t, uint64x1_t, "ursra {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vrsra_n_u8, uint8x8_t, uint8x8_t, "ursra {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift_accumulate!(vrsrad_n_s64, i64, i64, "srsra {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vrsrad_n_u64, u64, u64, "ursra {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vrsraq_n_s16, int16x8_t, int16x8_t, "srsra {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift_accumulate!(vrsraq_n_s32, int32x4_t, int32x4_t, "srsra {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift_accumulate!(vrsraq_n_s64, int64x2_t, int64x2_t, "srsra {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift_accumulate!(vrsraq_n_s8, int8x16_t, int8x16_t, "srsra {0:v}.16b, {1:v}.16b, #{2}", "neon");
shift_accumulate!(vrsraq_n_u16, uint16x8_t, uint16x8_t, "ursra {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift_accumulate!(vrsraq_n_u32, uint32x4_t, uint32x4_t, "ursra {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift_accumulate!(vrsraq_n_u64, uint64x2_t, uint64x2_t, "ursra {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift_accumulate!(vrsraq_n_u8, uint8x16_t, uint8x16_t, "ursra {0:v}.16b, {1:v}.16b, #{2}", "neon");

shift!(vshl_n_s16, int16x4_t, int16x4_t, "shl {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift!(vshl_n_s32, int32x2_t, int32x2_t, "shl {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift!(vshl_n_s64, int64x1_t, int64x1_t, "shl {0:d}, {1:d}, #{2}", "neon");
shift!(vshl_n_s8, int8x8_t, int8x8_t, "shl {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift!(vshl_n_u16, uint16x4_t, uint16x4_t, "shl {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift!(vshl_n_u32, uint32x2_t, uint32x2_t, "shl {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift!(vshl_n_u64, uint64x1_t, uint64x1_t, "shl {0:d}, {1:d}, #{2}", "neon");
shift!(vshl_n_u8, uint8x8_t, uint8x8_t, "shl {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift!(vshld_n_s64, i64, i64, "shl {0:d}, {1:d}, #{2}", "neon");
shift!(vshld_n_u64, u64, u64, "shl {0:d}, {1:d}, #{2}", "neon");
shift!(vshlq_n_s16, int16x8_t, int16x8_t, "shl {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift!(vshlq_n_s32, int32x4_t, int32x4_t, "shl {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift!(vshlq_n_s64, int64x2_t, int64x2_t, "shl {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift!(vshlq_n_s8, int8x16_t, int8x16_t, "shl {0:v}.16b, {1:v}.16b, #{2}", "neon");
shift!(vshlq_n_u64, uint64x2_t, uint64x2_t, "shl {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift!(vshlq_n_u8, uint8x16_t, uint8x16_t, "shl {0:v}.16b, {1:v}.16b, #{2}", "neon");

shift_widen!(
    vshll_high_n_s16, int16x8_t, int32x4_t,
    "sshll2 {0:v}.4s, {1:v}.8h, #0",
    "shl {0:v}.4s, {0:v}.4s, #{2}",
    "neon"
);
shift_widen!(
    vshll_high_n_s32, int32x4_t, int64x2_t,
    "sshll2 {0:v}.2d, {1:v}.4s, #0",
    "shl {0:v}.2d, {0:v}.2d, #{2}",
    "neon"
);
shift_widen!(
    vshll_high_n_s8, int8x16_t, int16x8_t,
    "sshll2 {0:v}.8h, {1:v}.16b, #0",
    "shl {0:v}.8h, {0:v}.8h, #{2}",
    "neon"
);
shift_widen!(
    vshll_high_n_u16, uint16x8_t, uint32x4_t,
    "ushll2 {0:v}.4s, {1:v}.8h, #0",
    "shl {0:v}.4s, {0:v}.4s, #{2}",
    "neon"
);
shift_widen!(
    vshll_high_n_u32, uint32x4_t, uint64x2_t,
    "ushll2 {0:v}.2d, {1:v}.4s, #0",
    "shl {0:v}.2d, {0:v}.2d, #{2}",
    "neon"
);
shift_widen!(
    vshll_high_n_u8, uint8x16_t, uint16x8_t,
    "ushll2 {0:v}.8h, {1:v}.16b, #0",
    "shl {0:v}.8h, {0:v}.8h, #{2}",
    "neon"
);
shift_widen!(
    vshll_n_s16, int16x4_t, int32x4_t,
    "sshll {0:v}.4s, {1:v}.4h, #0",
    "shl {0:v}.4s, {0:v}.4s, #{2}",
    "neon"
);
shift_widen!(
    vshll_n_s32, int32x2_t, int64x2_t,
    "sshll {0:v}.2d, {1:v}.2s, #0",
    "shl {0:v}.2d, {0:v}.2d, #{2}",
    "neon"
);
shift_widen!(
    vshll_n_s8, int8x8_t, int16x8_t,
    "sshll {0:v}.8h, {1:v}.8b, #0",
    "shl {0:v}.8h, {0:v}.8h, #{2}",
    "neon"
);
shift_widen!(
    vshll_n_u32, uint32x2_t, uint64x2_t,
    "ushll {0:v}.2d, {1:v}.2s, #0",
    "shl {0:v}.2d, {0:v}.2d, #{2}",
    "neon"
);
shift_widen!(
    vshll_n_u8, uint8x8_t, uint16x8_t,
    "ushll {0:v}.8h, {1:v}.8b, #0",
    "shl {0:v}.8h, {0:v}.8h, #{2}",
    "neon"
);

shift!(vshr_n_s16, int16x4_t, int16x4_t, "sshr {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift!(vshr_n_s32, int32x2_t, int32x2_t, "sshr {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift!(vshr_n_s64, int64x1_t, int64x1_t, "sshr {0:d}, {1:d}, #{2}", "neon");
shift!(vshr_n_s8, int8x8_t, int8x8_t, "sshr {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift!(vshr_n_u16, uint16x4_t, uint16x4_t, "ushr {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift!(vshr_n_u64, uint64x1_t, uint64x1_t, "ushr {0:d}, {1:d}, #{2}", "neon");
shift!(vshr_n_u8, uint8x8_t, uint8x8_t, "ushr {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift!(vshrd_n_s64, i64, i64, "sshr {0:d}, {1:d}, #{2}", "neon");
shift!(vshrd_n_u64, u64, u64, "ushr {0:d}, {1:d}, #{2}", "neon");
shift!(vshrq_n_s64, int64x2_t, int64x2_t, "sshr {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift!(vshrq_n_s8, int8x16_t, int8x16_t, "sshr {0:v}.16b, {1:v}.16b, #{2}", "neon");

shift_narrow_high!(
    vshrn_high_n_s16, int8x8_t, int16x8_t, int8x16_t,
    "shrn2 {0:v}.16b, {2:v}.8h, #{3}",
    "neon"
);
shift_narrow_high!(
    vshrn_high_n_s32, int16x4_t, int32x4_t, int16x8_t,
    "shrn2 {0:v}.8h, {2:v}.4s, #{3}",
    "neon"
);
shift_narrow_high!(
    vshrn_high_n_s64, int32x2_t, int64x2_t, int32x4_t,
    "shrn2 {0:v}.4s, {2:v}.2d, #{3}",
    "neon"
);
shift_narrow_high!(
    vshrn_high_n_u16, uint8x8_t, uint16x8_t, uint8x16_t,
    "shrn2 {0:v}.16b, {2:v}.8h, #{3}",
    "neon"
);
shift_narrow_high!(
    vshrn_high_n_u32, uint16x4_t, uint32x4_t, uint16x8_t,
    "shrn2 {0:v}.8h, {2:v}.4s, #{3}",
    "neon"
);
shift_narrow_high!(
    vshrn_high_n_u64, uint32x2_t, uint64x2_t, uint32x4_t,
    "shrn2 {0:v}.4s, {2:v}.2d, #{3}",
    "neon"
);
shift!(vshrn_n_s16, int16x8_t, int8x8_t, "shrn {0:v}.8b, {1:v}.8h, #{2}", "neon");
shift!(vshrn_n_s32, int32x4_t, int16x4_t, "shrn {0:v}.4h, {1:v}.4s, #{2}", "neon");
shift!(vshrn_n_s64, int64x2_t, int32x2_t, "shrn {0:v}.2s, {1:v}.2d, #{2}", "neon");
shift!(vshrn_n_u32, uint32x4_t, uint16x4_t, "shrn {0:v}.4h, {1:v}.4s, #{2}", "neon");

shift_accumulate!(vsli_n_p16, poly16x4_t, poly16x4_t, "sli {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift_accumulate!(vsli_n_p64, poly64x1_t, poly64x1_t, "sli {0:d}, {1:d}, #{2}", "neon,aes");
shift_accumulate!(vsli_n_p8, poly8x8_t, poly8x8_t, "sli {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift_accumulate!(vsli_n_s16, int16x4_t, int16x4_t, "sli {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift_accumulate!(vsli_n_s32, int32x2_t, int32x2_t, "sli {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift_accumulate!(vsli_n_s64, int64x1_t, int64x1_t, "sli {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vsli_n_s8, int8x8_t, int8x8_t, "sli {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift_accumulate!(vsli_n_u16, uint16x4_t, uint16x4_t, "sli {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift_accumulate!(vsli_n_u32, uint32x2_t, uint32x2_t, "sli {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift_accumulate!(vsli_n_u64, uint64x1_t, uint64x1_t, "sli {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vsli_n_u8, uint8x8_t, uint8x8_t, "sli {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift_accumulate!(vslid_n_s64, i64, i64, "sli {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vslid_n_u64, u64, u64, "sli {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vsliq_n_p16, poly16x8_t, poly16x8_t, "sli {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift_accumulate!(vsliq_n_p64, poly64x2_t, poly64x2_t, "sli {0:v}.2d, {1:v}.2d, #{2}", "neon,aes");
shift_accumulate!(vsliq_n_p8, poly8x16_t, poly8x16_t, "sli {0:v}.16b, {1:v}.16b, #{2}", "neon");
shift_accumulate!(vsliq_n_s16, int16x8_t, int16x8_t, "sli {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift_accumulate!(vsliq_n_s32, int32x4_t, int32x4_t, "sli {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift_accumulate!(vsliq_n_s64, int64x2_t, int64x2_t, "sli {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift_accumulate!(vsliq_n_s8, int8x16_t, int8x16_t, "sli {0:v}.16b, {1:v}.16b, #{2}", "neon");
shift_accumulate!(vsliq_n_u16, uint16x8_t, uint16x8_t, "sli {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift_accumulate!(vsliq_n_u32, uint32x4_t, uint32x4_t, "sli {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift_accumulate!(vsliq_n_u64, uint64x2_t, uint64x2_t, "sli {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift_accumulate!(vsliq_n_u8, uint8x16_t, uint8x16_t, "sli {0:v}.16b, {1:v}.16b, #{2}", "neon");

shift_accumulate!(vsra_n_s16, int16x4_t, int16x4_t, "ssra {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift_accumulate!(vsra_n_s32, int32x2_t, int32x2_t, "ssra {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift_accumulate!(vsra_n_s64, int64x1_t, int64x1_t, "ssra {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vsra_n_s8, int8x8_t, int8x8_t, "ssra {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift_accumulate!(vsra_n_u16, uint16x4_t, uint16x4_t, "usra {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift_accumulate!(vsra_n_u32, uint32x2_t, uint32x2_t, "usra {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift_accumulate!(vsra_n_u64, uint64x1_t, uint64x1_t, "usra {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vsra_n_u8, uint8x8_t, uint8x8_t, "usra {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift_accumulate!(vsrad_n_s64, i64, i64, "ssra {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vsrad_n_u64, u64, u64, "usra {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vsraq_n_s16, int16x8_t, int16x8_t, "ssra {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift_accumulate!(vsraq_n_s32, int32x4_t, int32x4_t, "ssra {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift_accumulate!(vsraq_n_s64, int64x2_t, int64x2_t, "ssra {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift_accumulate!(vsraq_n_s8, int8x16_t, int8x16_t, "ssra {0:v}.16b, {1:v}.16b, #{2}", "neon");
shift_accumulate!(vsraq_n_u16, uint16x8_t, uint16x8_t, "usra {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift_accumulate!(vsraq_n_u32, uint32x4_t, uint32x4_t, "usra {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift_accumulate!(vsraq_n_u64, uint64x2_t, uint64x2_t, "usra {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift_accumulate!(vsraq_n_u8, uint8x16_t, uint8x16_t, "usra {0:v}.16b, {1:v}.16b, #{2}", "neon");

shift_accumulate!(vsri_n_p16, poly16x4_t, poly16x4_t, "sri {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift_accumulate!(vsri_n_p64, poly64x1_t, poly64x1_t, "sri {0:d}, {1:d}, #{2}", "neon,aes");
shift_accumulate!(vsri_n_p8, poly8x8_t, poly8x8_t, "sri {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift_accumulate!(vsri_n_s16, int16x4_t, int16x4_t, "sri {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift_accumulate!(vsri_n_s32, int32x2_t, int32x2_t, "sri {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift_accumulate!(vsri_n_s64, int64x1_t, int64x1_t, "sri {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vsri_n_s8, int8x8_t, int8x8_t, "sri {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift_accumulate!(vsri_n_u16, uint16x4_t, uint16x4_t, "sri {0:v}.4h, {1:v}.4h, #{2}", "neon");
shift_accumulate!(vsri_n_u32, uint32x2_t, uint32x2_t, "sri {0:v}.2s, {1:v}.2s, #{2}", "neon");
shift_accumulate!(vsri_n_u64, uint64x1_t, uint64x1_t, "sri {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vsri_n_u8, uint8x8_t, uint8x8_t, "sri {0:v}.8b, {1:v}.8b, #{2}", "neon");
shift_accumulate!(vsrid_n_s64, i64, i64, "sri {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vsrid_n_u64, u64, u64, "sri {0:d}, {1:d}, #{2}", "neon");
shift_accumulate!(vsriq_n_p16, poly16x8_t, poly16x8_t, "sri {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift_accumulate!(vsriq_n_p64, poly64x2_t, poly64x2_t, "sri {0:v}.2d, {1:v}.2d, #{2}", "neon,aes");
shift_accumulate!(vsriq_n_p8, poly8x16_t, poly8x16_t, "sri {0:v}.16b, {1:v}.16b, #{2}", "neon");
shift_accumulate!(vsriq_n_s16, int16x8_t, int16x8_t, "sri {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift_accumulate!(vsriq_n_s32, int32x4_t, int32x4_t, "sri {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift_accumulate!(vsriq_n_s64, int64x2_t, int64x2_t, "sri {0:v}.2d, {1:v}.2d, #{2}", "neon");
shift_accumulate!(vsriq_n_s8, int8x16_t, int8x16_t, "sri {0:v}.16b, {1:v}.16b, #{2}", "neon");
shift_accumulate!(vsriq_n_u16, uint16x8_t, uint16x8_t, "sri {0:v}.8h, {1:v}.8h, #{2}", "neon");
shift_accumulate!(vsriq_n_u32, uint32x4_t, uint32x4_t, "sri {0:v}.4s, {1:v}.4s, #{2}", "neon");
shift_accumulate!(vsriq_n_u64, uint64x2_t, uint64x2_t, "sri {0:v}.2d, {1:v}.2d, #{2}", "neon");
