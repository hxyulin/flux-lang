//! Contiguous and interleaved NEON loads and stores.

use super::*;
use crate::ptr::{read_unaligned, write_unaligned};

/// Loads a 128-bit polynomial.
/// # Safety
/// The pointer must be valid and aligned for reading an initialized `u128`.
#[target_feature(enable = "neon")]
pub unsafe fn vldrq_p128(pointer: *const u128) -> u128 {
    // SAFETY: the caller guarantees valid aligned storage.
    unsafe { pointer.read() }
}

/// Stores a 128-bit polynomial.
/// # Safety
/// The pointer must be valid and aligned for writing a `u128`.
#[target_feature(enable = "neon")]
pub unsafe fn vstrq_p128(pointer: *mut u128, value: u128) {
    // SAFETY: the caller guarantees valid aligned storage.
    unsafe { pointer.write(value) }
}

/// Exchanges channel-major and lane-major order, for nonempty matrices.
fn transpose<T: Copy, const ROWS: usize, const COLS: usize>(
    source: [[T; COLS]; ROWS],
) -> [[T; ROWS]; COLS] {
    let mut result = [[source[0][0]; ROWS]; COLS];
    let mut row = 0;
    while row < ROWS {
        let mut col = 0;
        while col < COLS {
            result[col][row] = source[row][col];
            col += 1;
        }
        row += 1;
    }
    result
}

macro_rules! memory_ops {
    ($scalar:ident, $vector:ident, $lanes:tt; $($op:ident($($args:tt)*);)*) => {
        $(memory_ops!($op, $scalar, $vector, $lanes, $($args)*);)*
    };
    (load, $scalar:ident, $vector:ident, $lanes:tt, $name:ident, $shape:ty, $features:literal) => {
        /// Loads consecutive lanes in memory order.
        /// # Safety
        /// The pointer must provide readable, initialized storage for the full result.
        #[target_feature(enable = $features)]
        pub unsafe fn $name(pointer: *const $scalar) -> $shape {
            // SAFETY: the lane types and the result have matching, contiguous storage.
            unsafe { read_unaligned(pointer.cast::<$shape>()) }
        }
    };
    (store, $scalar:ident, $vector:ident, $lanes:tt, $name:ident, $shape:ty, $features:literal) => {
        /// Stores consecutive lanes in memory order.
        /// # Safety
        /// The pointer must provide writable storage for all input lanes.
        #[target_feature(enable = $features)]
        pub unsafe fn $name(pointer: *mut $scalar, value: $shape) {
            // SAFETY: the lane types and the input have matching, contiguous storage.
            unsafe { write_unaligned(pointer.cast::<$shape>(), value) }
        }
    };
    (load_dup, $scalar:ident, $vector:ident, $lanes:tt, $name:ident, $features:literal) => {
        /// Loads one scalar and repeats it in every lane.
        /// # Safety
        /// The pointer must provide one readable, initialized scalar.
        #[target_feature(enable = $features)]
        pub unsafe fn $name(pointer: *const $scalar) -> $vector {
            // SAFETY: the caller provides one initialized scalar.
            neon_broadcast!(unsafe { read_unaligned(pointer) }, $scalar, $vector, $lanes)
        }
    };
    (load_lane, $scalar:ident, $vector:ident, $lanes:tt, $name:ident, $features:literal) => {
        /// Loads a scalar into a single lane, retaining the other lanes.
        /// # Safety
        /// The pointer must provide one readable, initialized scalar.
        #[rustc_legacy_const_generics(2)]
        #[target_feature(enable = $features)]
        pub unsafe fn $name<const LANE: i32>(pointer: *const $scalar, value: $vector) -> $vector {
            // SAFETY: the caller provides one initialized scalar.
            neon_insert!(value, LANE, unsafe { read_unaligned(pointer) }, $scalar)
        }
    };
    (store_lane, $scalar:ident, $vector:ident, $lanes:tt, $name:ident, $features:literal) => {
        /// Stores one selected lane.
        /// # Safety
        /// The pointer must provide writable storage for one scalar.
        #[rustc_legacy_const_generics(2)]
        #[target_feature(enable = $features)]
        pub unsafe fn $name<const LANE: i32>(pointer: *mut $scalar, value: $vector) {
            let lane = LANE as usize;
            // SAFETY: the caller provides writable storage for one scalar.
            unsafe { write_unaligned(pointer, value.0[lane]) }
        }
    };
    (load_interleaved, $scalar:ident, $vector:ident, 1, $name:ident,
        $tuple:ident, $channels:literal, ($($slot:tt),+), $features:literal) => {
        /// Loads interleaved lanes into one vector per channel.
        /// # Safety
        /// The pointer must provide initialized, readable storage for all channels and lanes.
        #[target_feature(enable = $features)]
        pub unsafe fn $name(pointer: *const $scalar) -> $tuple {
            // SAFETY: the caller provides the complete array of interleaved lanes.
            let rows = unsafe { read_unaligned(pointer.cast::<[[$scalar; $channels]; 1]>()) };
            let values = transpose(rows);
            $tuple($($vector(values[$slot])),+)
        }
    };
    (load_interleaved, $scalar:ident, $vector:ident, $lanes:tt, $name:ident,
        $tuple:ident, 2, (0, 1), $features:literal) => {
        /// Loads interleaved lanes into one vector per channel.
        /// # Safety
        /// The pointer must provide initialized, readable storage for all channels and lanes.
        #[target_feature(enable = $features)]
        pub unsafe fn $name(pointer: *const $scalar) -> $tuple {
            let (a, b);
            // SAFETY: the caller provides the complete array of interleaved lanes.
            unsafe {
                crate::arch::asm!(concat!("ld2 {{", "v0.", neon_lanes!($vector), ", v1.", neon_lanes!($vector), "}}, [{0}]"),
                                  in(reg) pointer, out("v0") a, out("v1") b,
                                  options(readonly, nostack, preserves_flags));
            }
            $tuple(a, b)
        }
    };
    (load_interleaved, $scalar:ident, $vector:ident, $lanes:tt, $name:ident,
        $tuple:ident, 3, (0, 1, 2), $features:literal) => {
        /// Loads interleaved lanes into one vector per channel.
        /// # Safety
        /// The pointer must provide initialized, readable storage for all channels and lanes.
        #[target_feature(enable = $features)]
        pub unsafe fn $name(pointer: *const $scalar) -> $tuple {
            let (a, b, c);
            // SAFETY: the caller provides the complete array of interleaved lanes.
            unsafe {
                crate::arch::asm!(concat!("ld3 {{", "v0.", neon_lanes!($vector), ", v1.", neon_lanes!($vector), ", v2.", neon_lanes!($vector), "}}, [{0}]"),
                                  in(reg) pointer, out("v0") a, out("v1") b, out("v2") c,
                                  options(readonly, nostack, preserves_flags));
            }
            $tuple(a, b, c)
        }
    };
    (load_interleaved, $scalar:ident, $vector:ident, $lanes:tt, $name:ident,
        $tuple:ident, 4, (0, 1, 2, 3), $features:literal) => {
        /// Loads interleaved lanes into one vector per channel.
        /// # Safety
        /// The pointer must provide initialized, readable storage for all channels and lanes.
        #[target_feature(enable = $features)]
        pub unsafe fn $name(pointer: *const $scalar) -> $tuple {
            let (a, b, c, d);
            // SAFETY: the caller provides the complete array of interleaved lanes.
            unsafe {
                crate::arch::asm!(concat!("ld4 {{", "v0.", neon_lanes!($vector), ", v1.", neon_lanes!($vector), ", v2.", neon_lanes!($vector), ", v3.", neon_lanes!($vector), "}}, [{0}]"),
                                  in(reg) pointer, out("v0") a, out("v1") b, out("v2") c, out("v3") d,
                                  options(readonly, nostack, preserves_flags));
            }
            $tuple(a, b, c, d)
        }
    };
    (store_interleaved, $scalar:ident, $vector:ident, 1, $name:ident,
        $tuple:ident, $channels:literal, ($($slot:tt),+), $features:literal) => {
        /// Stores the lanes of each channel interleaved in memory.
        /// # Safety
        /// The pointer must provide writable storage for all channels and lanes.
        #[target_feature(enable = $features)]
        pub unsafe fn $name(pointer: *mut $scalar, value: $tuple) {
            let rows: [[$scalar; $channels]; 1] = transpose([$(value.$slot .0),+]);
            // SAFETY: the caller provides storage for the complete interleaved result.
            unsafe { write_unaligned(pointer.cast(), rows) }
        }
    };
    (store_interleaved, $scalar:ident, $vector:ident, $lanes:tt, $name:ident,
        $tuple:ident, 2, (0, 1), $features:literal) => {
        /// Stores the lanes of each channel interleaved in memory.
        /// # Safety
        /// The pointer must provide writable storage for all channels and lanes.
        #[target_feature(enable = $features)]
        pub unsafe fn $name(pointer: *mut $scalar, value: $tuple) {
            // SAFETY: the caller provides storage for the complete interleaved result.
            unsafe {
                crate::arch::asm!(concat!("st2 {{", "v0.", neon_lanes!($vector), ", v1.", neon_lanes!($vector), "}}, [{0}]"),
                                  in(reg) pointer, in("v0") value.0, in("v1") value.1,
                                  options(nostack, preserves_flags));
            }
        }
    };
    (store_interleaved, $scalar:ident, $vector:ident, $lanes:tt, $name:ident,
        $tuple:ident, 3, (0, 1, 2), $features:literal) => {
        /// Stores the lanes of each channel interleaved in memory.
        /// # Safety
        /// The pointer must provide writable storage for all channels and lanes.
        #[target_feature(enable = $features)]
        pub unsafe fn $name(pointer: *mut $scalar, value: $tuple) {
            // SAFETY: the caller provides storage for the complete interleaved result.
            unsafe {
                crate::arch::asm!(concat!("st3 {{", "v0.", neon_lanes!($vector), ", v1.", neon_lanes!($vector), ", v2.", neon_lanes!($vector), "}}, [{0}]"),
                                  in(reg) pointer, in("v0") value.0, in("v1") value.1, in("v2") value.2,
                                  options(nostack, preserves_flags));
            }
        }
    };
    (store_interleaved, $scalar:ident, $vector:ident, $lanes:tt, $name:ident,
        $tuple:ident, 4, (0, 1, 2, 3), $features:literal) => {
        /// Stores the lanes of each channel interleaved in memory.
        /// # Safety
        /// The pointer must provide writable storage for all channels and lanes.
        #[target_feature(enable = $features)]
        pub unsafe fn $name(pointer: *mut $scalar, value: $tuple) {
            // SAFETY: the caller provides storage for the complete interleaved result.
            unsafe {
                crate::arch::asm!(concat!("st4 {{", "v0.", neon_lanes!($vector), ", v1.", neon_lanes!($vector), ", v2.", neon_lanes!($vector), ", v3.", neon_lanes!($vector), "}}, [{0}]"),
                                  in(reg) pointer, in("v0") value.0, in("v1") value.1, in("v2") value.2, in("v3") value.3,
                                  options(nostack, preserves_flags));
            }
        }
    };
    (load_interleaved_dup, $scalar:ident, $vector:ident, $lanes:tt, $name:ident,
        $tuple:ident, $channels:literal, ($($slot:tt),+), $features:literal) => {
        /// Loads one scalar per channel and repeats each in every lane.
        /// # Safety
        /// The pointer must provide one readable, initialized scalar per channel.
        #[target_feature(enable = $features)]
        pub unsafe fn $name(pointer: *const $scalar) -> $tuple {
            // SAFETY: the caller provides one initialized scalar per channel.
            unsafe { $tuple($(neon_broadcast!(read_unaligned(pointer.add($slot)), $scalar, $vector, $lanes)),+) }
        }
    };
    (load_interleaved_lane, $scalar:ident, $vector:ident, $lanes:tt, $name:ident,
        $tuple:ident, $channels:literal, ($($slot:tt),+), $features:literal) => {
        /// Loads one scalar per channel into the selected lane.
        /// # Safety
        /// The pointer must provide one readable, initialized scalar per channel.
        #[rustc_legacy_const_generics(2)]
        #[target_feature(enable = $features)]
        pub unsafe fn $name<const LANE: i32>(pointer: *const $scalar, value: $tuple) -> $tuple {
            // SAFETY: the caller provides one initialized scalar per channel.
            unsafe { $tuple($(neon_insert!(value.$slot, LANE, read_unaligned(pointer.add($slot)), $scalar)),+) }
        }
    };
    (store_interleaved_lane, $scalar:ident, $vector:ident, $lanes:tt, $name:ident,
        $tuple:ident, $channels:literal, ($($slot:tt),+), $features:literal) => {
        /// Stores the selected lane of each channel, consecutively in memory.
        /// # Safety
        /// The pointer must provide writable storage for one scalar per channel.
        #[rustc_legacy_const_generics(2)]
        #[target_feature(enable = $features)]
        pub unsafe fn $name<const LANE: i32>(pointer: *mut $scalar, value: $tuple) {
            let lane = LANE as usize;
            let values: [$scalar; $channels] = [$(value.$slot .0[lane]),+];
            // SAFETY: the caller provides writable storage for one scalar per channel.
            unsafe { write_unaligned(pointer.cast(), values) }
        }
    };
}

memory_ops!(f32, float32x2_t, 2;
    load_dup(vld1_dup_f32, "neon");
    load(vld1_f32, float32x2_t, "neon");
    load(vld1_f32_x2, float32x2x2_t, "neon");
    load(vld1_f32_x3, float32x2x3_t, "neon");
    load(vld1_f32_x4, float32x2x4_t, "neon");
    load_lane(vld1_lane_f32, "neon");
    load_interleaved_dup(vld2_dup_f32, float32x2x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2_f32, float32x2x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2_lane_f32, float32x2x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3_dup_f32, float32x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3_f32, float32x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3_lane_f32, float32x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4_dup_f32, float32x2x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4_f32, float32x2x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4_lane_f32, float32x2x4_t, 4, (0, 1, 2, 3), "neon");
    store(vst1_f32, float32x2_t, "neon");
    store(vst1_f32_x2, float32x2x2_t, "neon");
    store(vst1_f32_x3, float32x2x3_t, "neon");
    store(vst1_f32_x4, float32x2x4_t, "neon");
    store_lane(vst1_lane_f32, "neon");
    store_interleaved(vst2_f32, float32x2x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst2_lane_f32, float32x2x2_t, 2, (0, 1), "neon");
    store_interleaved(vst3_f32, float32x2x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst3_lane_f32, float32x2x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst4_f32, float32x2x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved_lane(vst4_lane_f32, float32x2x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(f64, float64x1_t, 1;
    load_dup(vld1_dup_f64, "neon");
    load(vld1_f64, float64x1_t, "neon");
    load(vld1_f64_x2, float64x1x2_t, "neon");
    load(vld1_f64_x3, float64x1x3_t, "neon");
    load(vld1_f64_x4, float64x1x4_t, "neon");
    load_lane(vld1_lane_f64, "neon");
    load_interleaved_dup(vld2_dup_f64, float64x1x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2_f64, float64x1x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2_lane_f64, float64x1x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3_dup_f64, float64x1x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3_f64, float64x1x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3_lane_f64, float64x1x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4_dup_f64, float64x1x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4_f64, float64x1x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4_lane_f64, float64x1x4_t, 4, (0, 1, 2, 3), "neon");
    store(vst1_f64, float64x1_t, "neon");
    store(vst1_f64_x2, float64x1x2_t, "neon");
    store(vst1_f64_x3, float64x1x3_t, "neon");
    store(vst1_f64_x4, float64x1x4_t, "neon");
    store_lane(vst1_lane_f64, "neon");
    store_interleaved(vst2_f64, float64x1x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst2_lane_f64, float64x1x2_t, 2, (0, 1), "neon");
    store_interleaved(vst3_f64, float64x1x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst3_lane_f64, float64x1x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst4_f64, float64x1x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved_lane(vst4_lane_f64, float64x1x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(i16, int16x4_t, 4;
    load_dup(vld1_dup_s16, "neon");
    load_lane(vld1_lane_s16, "neon");
    load(vld1_s16, int16x4_t, "neon");
    load(vld1_s16_x2, int16x4x2_t, "neon");
    load(vld1_s16_x3, int16x4x3_t, "neon");
    load(vld1_s16_x4, int16x4x4_t, "neon");
    load_interleaved_dup(vld2_dup_s16, int16x4x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2_lane_s16, int16x4x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2_s16, int16x4x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3_dup_s16, int16x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3_lane_s16, int16x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3_s16, int16x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4_dup_s16, int16x4x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4_lane_s16, int16x4x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4_s16, int16x4x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1_lane_s16, "neon");
    store(vst1_s16, int16x4_t, "neon");
    store(vst1_s16_x2, int16x4x2_t, "neon");
    store(vst1_s16_x3, int16x4x3_t, "neon");
    store(vst1_s16_x4, int16x4x4_t, "neon");
    store_interleaved_lane(vst2_lane_s16, int16x4x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2_s16, int16x4x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3_lane_s16, int16x4x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3_s16, int16x4x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4_lane_s16, int16x4x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4_s16, int16x4x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(i32, int32x2_t, 2;
    load_dup(vld1_dup_s32, "neon");
    load_lane(vld1_lane_s32, "neon");
    load(vld1_s32, int32x2_t, "neon");
    load(vld1_s32_x2, int32x2x2_t, "neon");
    load(vld1_s32_x3, int32x2x3_t, "neon");
    load(vld1_s32_x4, int32x2x4_t, "neon");
    load_interleaved_dup(vld2_dup_s32, int32x2x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2_lane_s32, int32x2x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2_s32, int32x2x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3_dup_s32, int32x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3_lane_s32, int32x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3_s32, int32x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4_dup_s32, int32x2x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4_lane_s32, int32x2x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4_s32, int32x2x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1_lane_s32, "neon");
    store(vst1_s32, int32x2_t, "neon");
    store(vst1_s32_x2, int32x2x2_t, "neon");
    store(vst1_s32_x3, int32x2x3_t, "neon");
    store(vst1_s32_x4, int32x2x4_t, "neon");
    store_interleaved_lane(vst2_lane_s32, int32x2x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2_s32, int32x2x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3_lane_s32, int32x2x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3_s32, int32x2x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4_lane_s32, int32x2x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4_s32, int32x2x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(i64, int64x1_t, 1;
    load_dup(vld1_dup_s64, "neon");
    load_lane(vld1_lane_s64, "neon");
    load(vld1_s64, int64x1_t, "neon");
    load(vld1_s64_x2, int64x1x2_t, "neon");
    load(vld1_s64_x3, int64x1x3_t, "neon");
    load(vld1_s64_x4, int64x1x4_t, "neon");
    load_interleaved_dup(vld2_dup_s64, int64x1x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2_lane_s64, int64x1x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2_s64, int64x1x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3_dup_s64, int64x1x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3_lane_s64, int64x1x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3_s64, int64x1x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4_dup_s64, int64x1x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4_lane_s64, int64x1x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4_s64, int64x1x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1_lane_s64, "neon");
    store(vst1_s64, int64x1_t, "neon");
    store(vst1_s64_x2, int64x1x2_t, "neon");
    store(vst1_s64_x3, int64x1x3_t, "neon");
    store(vst1_s64_x4, int64x1x4_t, "neon");
    store_interleaved_lane(vst2_lane_s64, int64x1x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2_s64, int64x1x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3_lane_s64, int64x1x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3_s64, int64x1x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4_lane_s64, int64x1x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4_s64, int64x1x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(i8, int8x8_t, 8;
    load_dup(vld1_dup_s8, "neon");
    load_lane(vld1_lane_s8, "neon");
    load(vld1_s8, int8x8_t, "neon");
    load(vld1_s8_x2, int8x8x2_t, "neon");
    load(vld1_s8_x3, int8x8x3_t, "neon");
    load(vld1_s8_x4, int8x8x4_t, "neon");
    load_interleaved_dup(vld2_dup_s8, int8x8x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2_lane_s8, int8x8x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2_s8, int8x8x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3_dup_s8, int8x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3_lane_s8, int8x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3_s8, int8x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4_dup_s8, int8x8x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4_lane_s8, int8x8x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4_s8, int8x8x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1_lane_s8, "neon");
    store(vst1_s8, int8x8_t, "neon");
    store(vst1_s8_x2, int8x8x2_t, "neon");
    store(vst1_s8_x3, int8x8x3_t, "neon");
    store(vst1_s8_x4, int8x8x4_t, "neon");
    store_interleaved_lane(vst2_lane_s8, int8x8x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2_s8, int8x8x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3_lane_s8, int8x8x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3_s8, int8x8x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4_lane_s8, int8x8x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4_s8, int8x8x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(u16, poly16x4_t, 4;
    load_dup(vld1_dup_p16, "neon");
    load_lane(vld1_lane_p16, "neon");
    load(vld1_p16, poly16x4_t, "neon");
    load(vld1_p16_x2, poly16x4x2_t, "neon");
    load(vld1_p16_x3, poly16x4x3_t, "neon");
    load(vld1_p16_x4, poly16x4x4_t, "neon");
    load_interleaved_dup(vld2_dup_p16, poly16x4x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2_lane_p16, poly16x4x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2_p16, poly16x4x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3_dup_p16, poly16x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3_lane_p16, poly16x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3_p16, poly16x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4_dup_p16, poly16x4x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4_lane_p16, poly16x4x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4_p16, poly16x4x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1_lane_p16, "neon");
    store(vst1_p16, poly16x4_t, "neon");
    store(vst1_p16_x2, poly16x4x2_t, "neon");
    store(vst1_p16_x3, poly16x4x3_t, "neon");
    store(vst1_p16_x4, poly16x4x4_t, "neon");
    store_interleaved_lane(vst2_lane_p16, poly16x4x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2_p16, poly16x4x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3_lane_p16, poly16x4x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3_p16, poly16x4x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4_lane_p16, poly16x4x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4_p16, poly16x4x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(u16, uint16x4_t, 4;
    load_dup(vld1_dup_u16, "neon");
    load_lane(vld1_lane_u16, "neon");
    load(vld1_u16_x2, uint16x4x2_t, "neon");
    load(vld1_u16_x3, uint16x4x3_t, "neon");
    load(vld1_u16_x4, uint16x4x4_t, "neon");
    load_interleaved_dup(vld2_dup_u16, uint16x4x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2_lane_u16, uint16x4x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2_u16, uint16x4x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3_dup_u16, uint16x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3_lane_u16, uint16x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3_u16, uint16x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4_dup_u16, uint16x4x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4_lane_u16, uint16x4x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4_u16, uint16x4x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1_lane_u16, "neon");
    store(vst1_u16, uint16x4_t, "neon");
    store(vst1_u16_x2, uint16x4x2_t, "neon");
    store(vst1_u16_x3, uint16x4x3_t, "neon");
    store(vst1_u16_x4, uint16x4x4_t, "neon");
    store_interleaved_lane(vst2_lane_u16, uint16x4x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2_u16, uint16x4x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3_lane_u16, uint16x4x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3_u16, uint16x4x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4_lane_u16, uint16x4x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4_u16, uint16x4x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(u32, uint32x2_t, 2;
    load_dup(vld1_dup_u32, "neon");
    load_lane(vld1_lane_u32, "neon");
    load(vld1_u32, uint32x2_t, "neon");
    load(vld1_u32_x2, uint32x2x2_t, "neon");
    load(vld1_u32_x3, uint32x2x3_t, "neon");
    load(vld1_u32_x4, uint32x2x4_t, "neon");
    load_interleaved_dup(vld2_dup_u32, uint32x2x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2_lane_u32, uint32x2x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2_u32, uint32x2x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3_dup_u32, uint32x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3_lane_u32, uint32x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3_u32, uint32x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4_dup_u32, uint32x2x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4_lane_u32, uint32x2x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4_u32, uint32x2x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1_lane_u32, "neon");
    store(vst1_u32, uint32x2_t, "neon");
    store(vst1_u32_x2, uint32x2x2_t, "neon");
    store(vst1_u32_x3, uint32x2x3_t, "neon");
    store(vst1_u32_x4, uint32x2x4_t, "neon");
    store_interleaved_lane(vst2_lane_u32, uint32x2x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2_u32, uint32x2x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3_lane_u32, uint32x2x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3_u32, uint32x2x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4_lane_u32, uint32x2x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4_u32, uint32x2x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(u64, poly64x1_t, 1;
    load_dup(vld1_dup_p64, "neon,aes");
    load_lane(vld1_lane_p64, "neon,aes");
    load(vld1_p64, poly64x1_t, "neon,aes");
    load(vld1_p64_x2, poly64x1x2_t, "neon,aes");
    load(vld1_p64_x3, poly64x1x3_t, "neon,aes");
    load(vld1_p64_x4, poly64x1x4_t, "neon,aes");
    load_interleaved_dup(vld2_dup_p64, poly64x1x2_t, 2, (0, 1), "neon,aes");
    load_interleaved_lane(vld2_lane_p64, poly64x1x2_t, 2, (0, 1), "neon,aes");
    load_interleaved(vld2_p64, poly64x1x2_t, 2, (0, 1), "neon,aes");
    load_interleaved_dup(vld3_dup_p64, poly64x1x3_t, 3, (0, 1, 2), "neon,aes");
    load_interleaved_lane(vld3_lane_p64, poly64x1x3_t, 3, (0, 1, 2), "neon,aes");
    load_interleaved(vld3_p64, poly64x1x3_t, 3, (0, 1, 2), "neon,aes");
    load_interleaved_dup(vld4_dup_p64, poly64x1x4_t, 4, (0, 1, 2, 3), "neon,aes");
    load_interleaved_lane(vld4_lane_p64, poly64x1x4_t, 4, (0, 1, 2, 3), "neon,aes");
    load_interleaved(vld4_p64, poly64x1x4_t, 4, (0, 1, 2, 3), "neon,aes");
    store_lane(vst1_lane_p64, "neon,aes");
    store(vst1_p64, poly64x1_t, "neon,aes");
    store(vst1_p64_x2, poly64x1x2_t, "neon,aes");
    store(vst1_p64_x3, poly64x1x3_t, "neon,aes");
    store(vst1_p64_x4, poly64x1x4_t, "neon,aes");
    store_interleaved_lane(vst2_lane_p64, poly64x1x2_t, 2, (0, 1), "neon,aes");
    store_interleaved(vst2_p64, poly64x1x2_t, 2, (0, 1), "neon,aes");
    store_interleaved_lane(vst3_lane_p64, poly64x1x3_t, 3, (0, 1, 2), "neon,aes");
    store_interleaved(vst3_p64, poly64x1x3_t, 3, (0, 1, 2), "neon,aes");
    store_interleaved_lane(vst4_lane_p64, poly64x1x4_t, 4, (0, 1, 2, 3), "neon,aes");
    store_interleaved(vst4_p64, poly64x1x4_t, 4, (0, 1, 2, 3), "neon,aes");
);

memory_ops!(u64, uint64x1_t, 1;
    load_dup(vld1_dup_u64, "neon");
    load_lane(vld1_lane_u64, "neon");
    load(vld1_u64, uint64x1_t, "neon");
    load(vld1_u64_x2, uint64x1x2_t, "neon");
    load(vld1_u64_x3, uint64x1x3_t, "neon");
    load(vld1_u64_x4, uint64x1x4_t, "neon");
    load_interleaved_dup(vld2_dup_u64, uint64x1x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2_lane_u64, uint64x1x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2_u64, uint64x1x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3_dup_u64, uint64x1x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3_lane_u64, uint64x1x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3_u64, uint64x1x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4_dup_u64, uint64x1x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4_lane_u64, uint64x1x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4_u64, uint64x1x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1_lane_u64, "neon");
    store(vst1_u64, uint64x1_t, "neon");
    store(vst1_u64_x2, uint64x1x2_t, "neon");
    store(vst1_u64_x3, uint64x1x3_t, "neon");
    store(vst1_u64_x4, uint64x1x4_t, "neon");
    store_interleaved_lane(vst2_lane_u64, uint64x1x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2_u64, uint64x1x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3_lane_u64, uint64x1x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3_u64, uint64x1x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4_lane_u64, uint64x1x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4_u64, uint64x1x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(u8, poly8x8_t, 8;
    load_dup(vld1_dup_p8, "neon");
    load_lane(vld1_lane_p8, "neon");
    load(vld1_p8, poly8x8_t, "neon");
    load(vld1_p8_x2, poly8x8x2_t, "neon");
    load(vld1_p8_x3, poly8x8x3_t, "neon");
    load(vld1_p8_x4, poly8x8x4_t, "neon");
    load_interleaved_dup(vld2_dup_p8, poly8x8x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2_lane_p8, poly8x8x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2_p8, poly8x8x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3_dup_p8, poly8x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3_lane_p8, poly8x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3_p8, poly8x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4_dup_p8, poly8x8x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4_lane_p8, poly8x8x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4_p8, poly8x8x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1_lane_p8, "neon");
    store(vst1_p8, poly8x8_t, "neon");
    store(vst1_p8_x2, poly8x8x2_t, "neon");
    store(vst1_p8_x3, poly8x8x3_t, "neon");
    store(vst1_p8_x4, poly8x8x4_t, "neon");
    store_interleaved_lane(vst2_lane_p8, poly8x8x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2_p8, poly8x8x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3_lane_p8, poly8x8x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3_p8, poly8x8x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4_lane_p8, poly8x8x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4_p8, poly8x8x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(u8, uint8x8_t, 8;
    load_dup(vld1_dup_u8, "neon");
    load_lane(vld1_lane_u8, "neon");
    load(vld1_u8_x2, uint8x8x2_t, "neon");
    load(vld1_u8_x3, uint8x8x3_t, "neon");
    load(vld1_u8_x4, uint8x8x4_t, "neon");
    load_interleaved_dup(vld2_dup_u8, uint8x8x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2_lane_u8, uint8x8x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2_u8, uint8x8x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3_dup_u8, uint8x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3_lane_u8, uint8x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3_u8, uint8x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4_dup_u8, uint8x8x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4_lane_u8, uint8x8x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4_u8, uint8x8x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1_lane_u8, "neon");
    store(vst1_u8_x2, uint8x8x2_t, "neon");
    store(vst1_u8_x3, uint8x8x3_t, "neon");
    store(vst1_u8_x4, uint8x8x4_t, "neon");
    store_interleaved_lane(vst2_lane_u8, uint8x8x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2_u8, uint8x8x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3_lane_u8, uint8x8x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3_u8, uint8x8x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4_lane_u8, uint8x8x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4_u8, uint8x8x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(f32, float32x4_t, 4;
    load(vld1q_f32_x2, float32x4x2_t, "neon");
    load(vld1q_f32_x3, float32x4x3_t, "neon");
    load(vld1q_f32_x4, float32x4x4_t, "neon");
    load_interleaved_dup(vld2q_dup_f32, float32x4x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2q_f32, float32x4x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2q_lane_f32, float32x4x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3q_dup_f32, float32x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3q_f32, float32x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3q_lane_f32, float32x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4q_dup_f32, float32x4x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4q_f32, float32x4x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4q_lane_f32, float32x4x4_t, 4, (0, 1, 2, 3), "neon");
    store(vst1q_f32_x2, float32x4x2_t, "neon");
    store(vst1q_f32_x3, float32x4x3_t, "neon");
    store(vst1q_f32_x4, float32x4x4_t, "neon");
    store_interleaved(vst2q_f32, float32x4x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst2q_lane_f32, float32x4x2_t, 2, (0, 1), "neon");
    store_interleaved(vst3q_f32, float32x4x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst3q_lane_f32, float32x4x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst4q_f32, float32x4x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved_lane(vst4q_lane_f32, float32x4x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(f64, float64x2_t, 2;
    load(vld1q_f64_x2, float64x2x2_t, "neon");
    load(vld1q_f64_x3, float64x2x3_t, "neon");
    load(vld1q_f64_x4, float64x2x4_t, "neon");
    load_interleaved_dup(vld2q_dup_f64, float64x2x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2q_f64, float64x2x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2q_lane_f64, float64x2x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3q_dup_f64, float64x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3q_f64, float64x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3q_lane_f64, float64x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4q_dup_f64, float64x2x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4q_f64, float64x2x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4q_lane_f64, float64x2x4_t, 4, (0, 1, 2, 3), "neon");
    store(vst1q_f64_x2, float64x2x2_t, "neon");
    store(vst1q_f64_x3, float64x2x3_t, "neon");
    store(vst1q_f64_x4, float64x2x4_t, "neon");
    store_interleaved(vst2q_f64, float64x2x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst2q_lane_f64, float64x2x2_t, 2, (0, 1), "neon");
    store_interleaved(vst3q_f64, float64x2x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst3q_lane_f64, float64x2x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst4q_f64, float64x2x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved_lane(vst4q_lane_f64, float64x2x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(i16, int16x8_t, 8;
    load_dup(vld1q_dup_s16, "neon");
    load_lane(vld1q_lane_s16, "neon");
    load(vld1q_s16_x3, int16x8x3_t, "neon");
    load(vld1q_s16_x4, int16x8x4_t, "neon");
    load_interleaved_dup(vld2q_dup_s16, int16x8x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2q_lane_s16, int16x8x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2q_s16, int16x8x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3q_dup_s16, int16x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3q_lane_s16, int16x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3q_s16, int16x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4q_dup_s16, int16x8x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4q_lane_s16, int16x8x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4q_s16, int16x8x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1q_lane_s16, "neon");
    store(vst1q_s16_x3, int16x8x3_t, "neon");
    store(vst1q_s16_x4, int16x8x4_t, "neon");
    store_interleaved_lane(vst2q_lane_s16, int16x8x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2q_s16, int16x8x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3q_lane_s16, int16x8x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3q_s16, int16x8x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4q_lane_s16, int16x8x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4q_s16, int16x8x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(i32, int32x4_t, 4;
    load_dup(vld1q_dup_s32, "neon");
    load_lane(vld1q_lane_s32, "neon");
    load(vld1q_s32_x3, int32x4x3_t, "neon");
    load(vld1q_s32_x4, int32x4x4_t, "neon");
    load_interleaved_dup(vld2q_dup_s32, int32x4x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2q_lane_s32, int32x4x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2q_s32, int32x4x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3q_dup_s32, int32x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3q_lane_s32, int32x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3q_s32, int32x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4q_dup_s32, int32x4x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4q_lane_s32, int32x4x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4q_s32, int32x4x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1q_lane_s32, "neon");
    store(vst1q_s32_x2, int32x4x2_t, "neon");
    store(vst1q_s32_x3, int32x4x3_t, "neon");
    store(vst1q_s32_x4, int32x4x4_t, "neon");
    store_interleaved_lane(vst2q_lane_s32, int32x4x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2q_s32, int32x4x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3q_lane_s32, int32x4x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3q_s32, int32x4x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4q_lane_s32, int32x4x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4q_s32, int32x4x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(i64, int64x2_t, 2;
    load_dup(vld1q_dup_s64, "neon");
    load_lane(vld1q_lane_s64, "neon");
    load(vld1q_s64, int64x2_t, "neon");
    load(vld1q_s64_x2, int64x2x2_t, "neon");
    load(vld1q_s64_x3, int64x2x3_t, "neon");
    load(vld1q_s64_x4, int64x2x4_t, "neon");
    load_interleaved_dup(vld2q_dup_s64, int64x2x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2q_lane_s64, int64x2x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2q_s64, int64x2x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3q_dup_s64, int64x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3q_lane_s64, int64x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3q_s64, int64x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4q_dup_s64, int64x2x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4q_lane_s64, int64x2x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4q_s64, int64x2x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1q_lane_s64, "neon");
    store(vst1q_s64, int64x2_t, "neon");
    store(vst1q_s64_x2, int64x2x2_t, "neon");
    store(vst1q_s64_x3, int64x2x3_t, "neon");
    store(vst1q_s64_x4, int64x2x4_t, "neon");
    store_interleaved_lane(vst2q_lane_s64, int64x2x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2q_s64, int64x2x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3q_lane_s64, int64x2x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3q_s64, int64x2x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4q_lane_s64, int64x2x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4q_s64, int64x2x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(i8, int8x16_t, 16;
    load_dup(vld1q_dup_s8, "neon");
    load_lane(vld1q_lane_s8, "neon");
    load(vld1q_s8_x2, int8x16x2_t, "neon");
    load(vld1q_s8_x3, int8x16x3_t, "neon");
    load(vld1q_s8_x4, int8x16x4_t, "neon");
    load_interleaved_dup(vld2q_dup_s8, int8x16x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2q_lane_s8, int8x16x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2q_s8, int8x16x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3q_dup_s8, int8x16x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3q_lane_s8, int8x16x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3q_s8, int8x16x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4q_dup_s8, int8x16x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4q_lane_s8, int8x16x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4q_s8, int8x16x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1q_lane_s8, "neon");
    store(vst1q_s8, int8x16_t, "neon");
    store(vst1q_s8_x2, int8x16x2_t, "neon");
    store(vst1q_s8_x3, int8x16x3_t, "neon");
    store(vst1q_s8_x4, int8x16x4_t, "neon");
    store_interleaved_lane(vst2q_lane_s8, int8x16x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2q_s8, int8x16x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3q_lane_s8, int8x16x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3q_s8, int8x16x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4q_lane_s8, int8x16x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4q_s8, int8x16x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(u16, poly16x8_t, 8;
    load_dup(vld1q_dup_p16, "neon");
    load_lane(vld1q_lane_p16, "neon");
    load(vld1q_p16, poly16x8_t, "neon");
    load(vld1q_p16_x2, poly16x8x2_t, "neon");
    load(vld1q_p16_x3, poly16x8x3_t, "neon");
    load(vld1q_p16_x4, poly16x8x4_t, "neon");
    load_interleaved_dup(vld2q_dup_p16, poly16x8x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2q_lane_p16, poly16x8x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2q_p16, poly16x8x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3q_dup_p16, poly16x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3q_lane_p16, poly16x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3q_p16, poly16x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4q_dup_p16, poly16x8x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4q_lane_p16, poly16x8x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4q_p16, poly16x8x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1q_lane_p16, "neon");
    store(vst1q_p16, poly16x8_t, "neon");
    store(vst1q_p16_x2, poly16x8x2_t, "neon");
    store(vst1q_p16_x3, poly16x8x3_t, "neon");
    store(vst1q_p16_x4, poly16x8x4_t, "neon");
    store_interleaved_lane(vst2q_lane_p16, poly16x8x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2q_p16, poly16x8x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3q_lane_p16, poly16x8x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3q_p16, poly16x8x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4q_lane_p16, poly16x8x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4q_p16, poly16x8x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(u16, uint16x8_t, 8;
    load_dup(vld1q_dup_u16, "neon");
    load_lane(vld1q_lane_u16, "neon");
    load(vld1q_u16_x2, uint16x8x2_t, "neon");
    load(vld1q_u16_x3, uint16x8x3_t, "neon");
    load(vld1q_u16_x4, uint16x8x4_t, "neon");
    load_interleaved_dup(vld2q_dup_u16, uint16x8x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2q_lane_u16, uint16x8x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2q_u16, uint16x8x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3q_dup_u16, uint16x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3q_lane_u16, uint16x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3q_u16, uint16x8x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4q_dup_u16, uint16x8x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4q_lane_u16, uint16x8x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4q_u16, uint16x8x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1q_lane_u16, "neon");
    store(vst1q_u16, uint16x8_t, "neon");
    store(vst1q_u16_x2, uint16x8x2_t, "neon");
    store(vst1q_u16_x3, uint16x8x3_t, "neon");
    store(vst1q_u16_x4, uint16x8x4_t, "neon");
    store_interleaved_lane(vst2q_lane_u16, uint16x8x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2q_u16, uint16x8x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3q_lane_u16, uint16x8x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3q_u16, uint16x8x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4q_lane_u16, uint16x8x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4q_u16, uint16x8x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(u32, uint32x4_t, 4;
    load_dup(vld1q_dup_u32, "neon");
    load_lane(vld1q_lane_u32, "neon");
    load(vld1q_u32_x2, uint32x4x2_t, "neon");
    load(vld1q_u32_x3, uint32x4x3_t, "neon");
    load(vld1q_u32_x4, uint32x4x4_t, "neon");
    load_interleaved_dup(vld2q_dup_u32, uint32x4x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2q_lane_u32, uint32x4x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2q_u32, uint32x4x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3q_dup_u32, uint32x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3q_lane_u32, uint32x4x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4q_dup_u32, uint32x4x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4q_lane_u32, uint32x4x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4q_u32, uint32x4x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1q_lane_u32, "neon");
    store(vst1q_u32_x2, uint32x4x2_t, "neon");
    store(vst1q_u32_x3, uint32x4x3_t, "neon");
    store(vst1q_u32_x4, uint32x4x4_t, "neon");
    store_interleaved_lane(vst2q_lane_u32, uint32x4x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2q_u32, uint32x4x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3q_lane_u32, uint32x4x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3q_u32, uint32x4x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4q_lane_u32, uint32x4x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4q_u32, uint32x4x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(u64, poly64x2_t, 2;
    load_dup(vld1q_dup_p64, "neon,aes");
    load_lane(vld1q_lane_p64, "neon,aes");
    load(vld1q_p64, poly64x2_t, "neon,aes");
    load(vld1q_p64_x2, poly64x2x2_t, "neon,aes");
    load(vld1q_p64_x3, poly64x2x3_t, "neon,aes");
    load(vld1q_p64_x4, poly64x2x4_t, "neon,aes");
    load_interleaved_dup(vld2q_dup_p64, poly64x2x2_t, 2, (0, 1), "neon,aes");
    load_interleaved_lane(vld2q_lane_p64, poly64x2x2_t, 2, (0, 1), "neon,aes");
    load_interleaved(vld2q_p64, poly64x2x2_t, 2, (0, 1), "neon,aes");
    load_interleaved_dup(vld3q_dup_p64, poly64x2x3_t, 3, (0, 1, 2), "neon,aes");
    load_interleaved_lane(vld3q_lane_p64, poly64x2x3_t, 3, (0, 1, 2), "neon,aes");
    load_interleaved(vld3q_p64, poly64x2x3_t, 3, (0, 1, 2), "neon,aes");
    load_interleaved_dup(vld4q_dup_p64, poly64x2x4_t, 4, (0, 1, 2, 3), "neon,aes");
    load_interleaved_lane(vld4q_lane_p64, poly64x2x4_t, 4, (0, 1, 2, 3), "neon,aes");
    load_interleaved(vld4q_p64, poly64x2x4_t, 4, (0, 1, 2, 3), "neon,aes");
    store_lane(vst1q_lane_p64, "neon,aes");
    store(vst1q_p64, poly64x2_t, "neon,aes");
    store(vst1q_p64_x2, poly64x2x2_t, "neon,aes");
    store(vst1q_p64_x3, poly64x2x3_t, "neon,aes");
    store(vst1q_p64_x4, poly64x2x4_t, "neon,aes");
    store_interleaved_lane(vst2q_lane_p64, poly64x2x2_t, 2, (0, 1), "neon,aes");
    store_interleaved(vst2q_p64, poly64x2x2_t, 2, (0, 1), "neon,aes");
    store_interleaved_lane(vst3q_lane_p64, poly64x2x3_t, 3, (0, 1, 2), "neon,aes");
    store_interleaved(vst3q_p64, poly64x2x3_t, 3, (0, 1, 2), "neon,aes");
    store_interleaved_lane(vst4q_lane_p64, poly64x2x4_t, 4, (0, 1, 2, 3), "neon,aes");
    store_interleaved(vst4q_p64, poly64x2x4_t, 4, (0, 1, 2, 3), "neon,aes");
);

memory_ops!(u64, uint64x2_t, 2;
    load_dup(vld1q_dup_u64, "neon");
    load_lane(vld1q_lane_u64, "neon");
    load(vld1q_u64_x2, uint64x2x2_t, "neon");
    load(vld1q_u64_x3, uint64x2x3_t, "neon");
    load(vld1q_u64_x4, uint64x2x4_t, "neon");
    load_interleaved_dup(vld2q_dup_u64, uint64x2x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2q_lane_u64, uint64x2x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2q_u64, uint64x2x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3q_dup_u64, uint64x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3q_lane_u64, uint64x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3q_u64, uint64x2x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4q_dup_u64, uint64x2x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4q_lane_u64, uint64x2x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4q_u64, uint64x2x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1q_lane_u64, "neon");
    store(vst1q_u64_x2, uint64x2x2_t, "neon");
    store(vst1q_u64_x3, uint64x2x3_t, "neon");
    store(vst1q_u64_x4, uint64x2x4_t, "neon");
    store_interleaved_lane(vst2q_lane_u64, uint64x2x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2q_u64, uint64x2x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3q_lane_u64, uint64x2x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3q_u64, uint64x2x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4q_lane_u64, uint64x2x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4q_u64, uint64x2x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(u8, poly8x16_t, 16;
    load_dup(vld1q_dup_p8, "neon");
    load_lane(vld1q_lane_p8, "neon");
    load(vld1q_p8, poly8x16_t, "neon");
    load(vld1q_p8_x2, poly8x16x2_t, "neon");
    load(vld1q_p8_x3, poly8x16x3_t, "neon");
    load(vld1q_p8_x4, poly8x16x4_t, "neon");
    load_interleaved_dup(vld2q_dup_p8, poly8x16x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2q_lane_p8, poly8x16x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2q_p8, poly8x16x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3q_dup_p8, poly8x16x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3q_lane_p8, poly8x16x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3q_p8, poly8x16x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4q_dup_p8, poly8x16x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4q_lane_p8, poly8x16x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved(vld4q_p8, poly8x16x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1q_lane_p8, "neon");
    store(vst1q_p8, poly8x16_t, "neon");
    store(vst1q_p8_x2, poly8x16x2_t, "neon");
    store(vst1q_p8_x3, poly8x16x3_t, "neon");
    store(vst1q_p8_x4, poly8x16x4_t, "neon");
    store_interleaved_lane(vst2q_lane_p8, poly8x16x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2q_p8, poly8x16x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3q_lane_p8, poly8x16x3_t, 3, (0, 1, 2), "neon");
    store_interleaved(vst3q_p8, poly8x16x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4q_lane_p8, poly8x16x4_t, 4, (0, 1, 2, 3), "neon");
    store_interleaved(vst4q_p8, poly8x16x4_t, 4, (0, 1, 2, 3), "neon");
);

memory_ops!(u8, uint8x16_t, 16;
    load_dup(vld1q_dup_u8, "neon");
    load_lane(vld1q_lane_u8, "neon");
    load(vld1q_u8_x3, uint8x16x3_t, "neon");
    load_interleaved_dup(vld2q_dup_u8, uint8x16x2_t, 2, (0, 1), "neon");
    load_interleaved_lane(vld2q_lane_u8, uint8x16x2_t, 2, (0, 1), "neon");
    load_interleaved(vld2q_u8, uint8x16x2_t, 2, (0, 1), "neon");
    load_interleaved_dup(vld3q_dup_u8, uint8x16x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_lane(vld3q_lane_u8, uint8x16x3_t, 3, (0, 1, 2), "neon");
    load_interleaved(vld3q_u8, uint8x16x3_t, 3, (0, 1, 2), "neon");
    load_interleaved_dup(vld4q_dup_u8, uint8x16x4_t, 4, (0, 1, 2, 3), "neon");
    load_interleaved_lane(vld4q_lane_u8, uint8x16x4_t, 4, (0, 1, 2, 3), "neon");
    store_lane(vst1q_lane_u8, "neon");
    store(vst1q_u8_x2, uint8x16x2_t, "neon");
    store(vst1q_u8_x3, uint8x16x3_t, "neon");
    store(vst1q_u8_x4, uint8x16x4_t, "neon");
    store_interleaved_lane(vst2q_lane_u8, uint8x16x2_t, 2, (0, 1), "neon");
    store_interleaved(vst2q_u8, uint8x16x2_t, 2, (0, 1), "neon");
    store_interleaved_lane(vst3q_lane_u8, uint8x16x3_t, 3, (0, 1, 2), "neon");
    store_interleaved_lane(vst4q_lane_u8, uint8x16x4_t, 4, (0, 1, 2, 3), "neon");
);
