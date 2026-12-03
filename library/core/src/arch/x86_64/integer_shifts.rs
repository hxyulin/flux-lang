//! Shifts and rotations of packed integer lanes.
use super::{__m128i, __m256i, __m512i, __mmask8, __mmask16, __mmask32};
use crate::mem::transmute;

macro_rules! block_byte_shifts {
    ($($left:ident, $right:ident, $vec:ident, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(1)]
        pub fn $left<const IMM8: i32>(a: $vec) -> $vec {
            const { assert!(IMM8 >= 0 && IMM8 < 256); }
            $vec(shift_block_bytes(a.0, -(IMM8 as isize)))
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(1)]
        pub fn $right<const IMM8: i32>(a: $vec) -> $vec {
            const { assert!(IMM8 >= 0 && IMM8 < 256); }
            $vec(shift_block_bytes(a.0, IMM8 as isize))
        }
    )+};
}

fn shift_block_bytes<const N: usize>(a: [u8; N], offset: isize) -> [u8; N] {
    let mut result = [0; N];
    for i in 0..N {
        let source = (i % 16) as isize + offset;
        if source >= 0 && source < 16 {
            result[i] = a[i / 16 * 16 + source as usize];
        }
    }
    result
}

block_byte_shifts! {
    _mm_bslli_si128, _mm_bsrli_si128, __m128i, "sse2";
    _mm256_bslli_epi128, _mm256_bsrli_epi128, __m256i, "avx2";
    _mm512_bslli_epi128, _mm512_bsrli_epi128, __m512i, "avx512bw";
}

pub use {
    _mm_bslli_si128 as _mm_slli_si128, _mm256_bslli_epi128 as _mm256_slli_si256,
    _mm256_bsrli_epi128 as _mm256_srli_si256,
};

macro_rules! lane_shift {
    (left, $lane:ty, $value:expr, $amount:expr) => {
        if $amount < <$lane>::BITS as u64 { $value << $amount } else { 0 }
    };
    (right, $lane:ty, $value:expr, $amount:expr) => {
        if $amount < <$lane>::BITS as u64 { $value >> $amount } else { 0 }
    };
    (sign_right, $lane:ty, $value:expr, $amount:expr) => {
        $value >> ($amount).min((<$lane>::BITS - 1) as u64)
    };
    (rotate_left, $lane:ty, $value:expr, $amount:expr) => {
        $value.rotate_left($amount as u32)
    };
    (rotate_right, $lane:ty, $value:expr, $amount:expr) => {
        $value.rotate_right($amount as u32)
    };
}

macro_rules! register_counts {
    (uniform, $vec:ty, $unsigned:ty, $count:literal, $amount:expr) => {{
        // SAFETY: __m128i and two u64 lanes have the same size and byte layout.
        let counts = unsafe { transmute::<__m128i, [u64; 2]>($amount) };
        [counts[0]; $count]
    }};
    (per_lane, $vec:ty, $unsigned:ty, $count:literal, $amount:expr) => {
        // SAFETY: every lane is read as an unsigned number of the same width.
        unsafe { transmute::<$vec, [$unsigned; $count]>($amount) }
    };
}

macro_rules! register_count_type {
    (uniform, $vec:ty) => { __m128i };
    (per_lane, $vec:ty) => { $vec };
}

macro_rules! shift_lanes {
    ($vec:ty, $lane:ty, $count:literal; $operation:ident; $a:expr, $counts:expr; $source:expr, $mask:expr) => {{
        // SAFETY: the vector has exactly this many lanes of the specified width.
        let values: [$lane; $count] = unsafe { transmute($a) };
        let counts = $counts;
        let mut result: [$lane; $count] = $source;
        for i in 0..$count {
            if ($mask >> i) & 1 != 0 {
                let amount = counts[i] as u64;
                result[i] = lane_shift!($operation, $lane, values[i], amount);
            }
        }
        // SAFETY: result holds the bytes of a fully initialized vector.
        unsafe { transmute::<[$lane; $count], $vec>(result) }
    }};
}

macro_rules! funnel_lane {
    (left, $lane:ty, $a:expr, $b:expr, $shift:ident) => {
        ($a << $shift) | ($b >> (<$lane>::BITS - $shift))
    };
    (right, $lane:ty, $a:expr, $b:expr, $shift:ident) => {
        ($a >> $shift) | ($b << (<$lane>::BITS - $shift))
    };
}

macro_rules! funnel_lanes {
    ($vec:ty, $lane:ty, $count:literal, $direction:ident;
        $a:expr, $b:expr, $counts:expr; $fallback:expr, $mask:expr) => {{
        // SAFETY: the lane arrays account for every byte of the vectors.
        let (a, b): ([$lane; $count], [$lane; $count]) = unsafe { (transmute($a), transmute($b)) };
        let counts: [$lane; $count] = $counts;
        let mut result: [$lane; $count] = $fallback;
        for i in 0..$count {
            if ($mask >> i) & 1 != 0 {
                let shift = (counts[i] as u32) & (<$lane>::BITS - 1);
                result[i] = if shift == 0 { a[i] } else { funnel_lane!($direction, $lane, a[i], b[i], shift) };
            }
        }
        // SAFETY: result contains the entire initialized vector.
        unsafe { transmute::<[$lane; $count], $vec>(result) }
    }};
}

macro_rules! funnel_shifts {
    ($($vec:ty, $lane:ty, $count:literal, $mask:ty, $feature:literal, $direction:ident;
        $immediate:ident, $immediate_merge:ident, $immediate_zero:ident;
        $variable:ident, $variable_merge:ident, $variable_zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $immediate<const AMOUNT: i32>(a: $vec, b: $vec) -> $vec {
            const { assert!(AMOUNT >= 0 && AMOUNT < 256); }
            funnel_lanes!($vec, $lane, $count, $direction; a, b, [AMOUNT as $lane; $count]; [0; $count], u64::MAX)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(4)]
        pub fn $immediate_merge<const AMOUNT: i32>(source: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
            const { assert!(AMOUNT >= 0 && AMOUNT < 256); }
            // SAFETY: the source and lane array have the same size.
            let source = unsafe { transmute(source) };
            funnel_lanes!($vec, $lane, $count, $direction; a, b, [AMOUNT as $lane; $count]; source, mask as u64)
        }

        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3)]
        pub fn $immediate_zero<const AMOUNT: i32>(mask: $mask, a: $vec, b: $vec) -> $vec {
            const { assert!(AMOUNT >= 0 && AMOUNT < 256); }
            funnel_lanes!($vec, $lane, $count, $direction; a, b, [AMOUNT as $lane; $count]; [0; $count], mask as u64)
        }

        #[target_feature(enable = $feature)]
        pub fn $variable(a: $vec, b: $vec, counts: $vec) -> $vec {
            $variable_zero(!0, a, b, counts)
        }

        #[target_feature(enable = $feature)]
        pub fn $variable_merge(a: $vec, mask: $mask, b: $vec, counts: $vec) -> $vec {
            // SAFETY: the inputs and corresponding lane arrays have the same size.
            let (source, counts) = unsafe { (transmute(a), transmute(counts)) };
            funnel_lanes!($vec, $lane, $count, $direction; a, b, counts; source, mask as u64)
        }

        #[target_feature(enable = $feature)]
        pub fn $variable_zero(mask: $mask, a: $vec, b: $vec, counts: $vec) -> $vec {
            // SAFETY: each count is read as an unsigned lane of the same width.
            let counts = unsafe { transmute(counts) };
            funnel_lanes!($vec, $lane, $count, $direction; a, b, counts; [0; $count], mask as u64)
        }
    )+};
}

macro_rules! shifts {
    (
        $vec:ty, $lane:ty, $unsigned:ty, $count:literal, $mask:ty;
        $($operation:ident $mode:tt; $plain:tt $masked:tt;)+
    ) => {$(
        shifts!(@plain $vec, $lane, $unsigned, $count; $operation $mode; $plain);
        shifts!(@masked $vec, $lane, $unsigned, $count, $mask; $operation $mode; $masked);
    )+};

    (@plain $vec:ty, $lane:ty, $unsigned:ty, $count:literal; $operation:ident $mode:tt; []) => {};
    (
        @plain $vec:ty, $lane:ty, $unsigned:ty, $count:literal;
        $operation:ident [$immediate:ty]; [$name:ident, $feature:literal]
    ) => {
        #[rustc_legacy_const_generics(1)]
        #[target_feature(enable = $feature)]
        pub fn $name<const AMOUNT: $immediate>(a: $vec) -> $vec {
            shift_lanes!($vec, $lane, $count; $operation; a, [AMOUNT as u64; $count]; [0; $count], u64::MAX)
        }
    };
    (
        @plain $vec:ty, $lane:ty, $unsigned:ty, $count:literal;
        $operation:ident $mode:ident; [$name:ident, $feature:literal]
    ) => {
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec, amount: register_count_type!($mode, $vec)) -> $vec {
            shift_lanes!($vec, $lane, $count; $operation;
                a, register_counts!($mode, $vec, $unsigned, $count, amount); [0; $count], u64::MAX)
        }
    };

    (@masked $vec:ty, $lane:ty, $unsigned:ty, $count:literal, $mask:ty; $operation:ident $mode:tt; []) => {};
    (
        @masked $vec:ty, $lane:ty, $unsigned:ty, $count:literal, $mask:ty;
        $operation:ident [$immediate:ty]; [$merge:ident, $zero:ident, $feature:literal]
    ) => {
        shifts!(@masked $vec, $lane, $unsigned, $count, $mask;
            $operation [$immediate, $immediate]; [$merge, $zero, $feature]);
    };
    (
        @masked $vec:ty, $lane:ty, $unsigned:ty, $count:literal, $mask:ty;
        $operation:ident [$merge_imm:ty, $zero_imm:ty]; [$merge:ident, $zero:ident, $feature:literal]
    ) => {
        #[rustc_legacy_const_generics(3)]
        #[target_feature(enable = $feature)]
        pub fn $merge<const AMOUNT: $merge_imm>(source: $vec, mask: $mask, a: $vec) -> $vec {
            // SAFETY: the array has exactly the lane representation of source.
            let lanes = unsafe { transmute(source) };
            shift_lanes!($vec, $lane, $count; $operation; a, [AMOUNT as u64; $count]; lanes, mask as u64)
        }

        #[rustc_legacy_const_generics(2)]
        #[target_feature(enable = $feature)]
        pub fn $zero<const AMOUNT: $zero_imm>(mask: $mask, a: $vec) -> $vec {
            shift_lanes!($vec, $lane, $count; $operation; a, [AMOUNT as u64; $count]; [0; $count], mask as u64)
        }
    };
    (
        @masked $vec:ty, $lane:ty, $unsigned:ty, $count:literal, $mask:ty;
        $operation:ident $mode:ident; [$merge:ident, $zero:ident, $feature:literal]
    ) => {
        #[target_feature(enable = $feature)]
        pub fn $merge(source: $vec, mask: $mask, a: $vec, amount: register_count_type!($mode, $vec)) -> $vec {
            // SAFETY: the array has exactly the lane representation of source.
            let lanes = unsafe { transmute(source) };
            shift_lanes!($vec, $lane, $count; $operation;
                a, register_counts!($mode, $vec, $unsigned, $count, amount); lanes, mask as u64)
        }

        #[target_feature(enable = $feature)]
        pub fn $zero(mask: $mask, a: $vec, amount: register_count_type!($mode, $vec)) -> $vec {
            shift_lanes!($vec, $lane, $count; $operation;
                a, register_counts!($mode, $vec, $unsigned, $count, amount); [0; $count], mask as u64)
        }
    };
}

shifts! {
    __m128i, u16, u16, 8, __mmask8;
    left uniform;
        [_mm_sll_epi16, "sse2"] [_mm_mask_sll_epi16, _mm_maskz_sll_epi16, "avx512bw,avx512vl"];
    left [u32];
        [] [_mm_mask_slli_epi16, _mm_maskz_slli_epi16, "avx512bw,avx512vl"];
    left per_lane;
        [_mm_sllv_epi16, "avx512bw,avx512vl"] [_mm_mask_sllv_epi16, _mm_maskz_sllv_epi16, "avx512bw,avx512vl"];
    right uniform;
        [_mm_srl_epi16, "sse2"] [_mm_mask_srl_epi16, _mm_maskz_srl_epi16, "avx512bw,avx512vl"];
    right [i32];
        [] [_mm_mask_srli_epi16, _mm_maskz_srli_epi16, "avx512bw,avx512vl"];
    right per_lane;
        [_mm_srlv_epi16, "avx512bw,avx512vl"] [_mm_mask_srlv_epi16, _mm_maskz_srlv_epi16, "avx512bw,avx512vl"];
}

shifts! {
    __m128i, i16, u16, 8, __mmask8;
    sign_right uniform;
        [_mm_sra_epi16, "sse2"] [_mm_mask_sra_epi16, _mm_maskz_sra_epi16, "avx512bw,avx512vl"];
    sign_right [i32];
        [_mm_srai_epi16, "sse2"] [];
    sign_right [u32];
        [] [_mm_mask_srai_epi16, _mm_maskz_srai_epi16, "avx512bw,avx512vl"];
    sign_right per_lane;
        [_mm_srav_epi16, "avx512bw,avx512vl"] [_mm_mask_srav_epi16, _mm_maskz_srav_epi16, "avx512bw,avx512vl"];
}

shifts! {
    __m128i, u32, u32, 4, __mmask8;
    rotate_left [i32];
        [_mm_rol_epi32, "avx512f,avx512vl"] [_mm_mask_rol_epi32, _mm_maskz_rol_epi32, "avx512f,avx512vl"];
    rotate_left per_lane;
        [_mm_rolv_epi32, "avx512f,avx512vl"] [_mm_mask_rolv_epi32, _mm_maskz_rolv_epi32, "avx512f,avx512vl"];
    rotate_right [i32];
        [_mm_ror_epi32, "avx512f,avx512vl"] [_mm_mask_ror_epi32, _mm_maskz_ror_epi32, "avx512f,avx512vl"];
    rotate_right per_lane;
        [_mm_rorv_epi32, "avx512f,avx512vl"] [_mm_mask_rorv_epi32, _mm_maskz_rorv_epi32, "avx512f,avx512vl"];
    left uniform;
        [_mm_sll_epi32, "sse2"] [_mm_mask_sll_epi32, _mm_maskz_sll_epi32, "avx512f,avx512vl"];
    left [u32];
        [] [_mm_mask_slli_epi32, _mm_maskz_slli_epi32, "avx512f,avx512vl"];
    left per_lane;
        [_mm_sllv_epi32, "avx2"] [_mm_mask_sllv_epi32, _mm_maskz_sllv_epi32, "avx512f,avx512vl"];
    right uniform;
        [_mm_srl_epi32, "sse2"] [_mm_mask_srl_epi32, _mm_maskz_srl_epi32, "avx512f,avx512vl"];
    right [u32];
        [] [_mm_mask_srli_epi32, _mm_maskz_srli_epi32, "avx512f,avx512vl"];
    right per_lane;
        [_mm_srlv_epi32, "avx2"] [_mm_mask_srlv_epi32, _mm_maskz_srlv_epi32, "avx512f,avx512vl"];
}

shifts! {
    __m128i, i32, u32, 4, __mmask8;
    sign_right uniform;
        [_mm_sra_epi32, "sse2"] [_mm_mask_sra_epi32, _mm_maskz_sra_epi32, "avx512f,avx512vl"];
    sign_right [i32];
        [_mm_srai_epi32, "sse2"] [];
    sign_right [u32];
        [] [_mm_mask_srai_epi32, _mm_maskz_srai_epi32, "avx512f,avx512vl"];
    sign_right per_lane;
        [_mm_srav_epi32, "avx2"] [_mm_mask_srav_epi32, _mm_maskz_srav_epi32, "avx512f,avx512vl"];
}

shifts! {
    __m128i, u64, u64, 2, __mmask8;
    rotate_left [i32];
        [_mm_rol_epi64, "avx512f,avx512vl"] [_mm_mask_rol_epi64, _mm_maskz_rol_epi64, "avx512f,avx512vl"];
    rotate_left per_lane;
        [_mm_rolv_epi64, "avx512f,avx512vl"] [_mm_mask_rolv_epi64, _mm_maskz_rolv_epi64, "avx512f,avx512vl"];
    rotate_right [i32];
        [_mm_ror_epi64, "avx512f,avx512vl"] [_mm_mask_ror_epi64, _mm_maskz_ror_epi64, "avx512f,avx512vl"];
    rotate_right per_lane;
        [_mm_rorv_epi64, "avx512f,avx512vl"] [_mm_mask_rorv_epi64, _mm_maskz_rorv_epi64, "avx512f,avx512vl"];
    left uniform;
        [_mm_sll_epi64, "sse2"] [_mm_mask_sll_epi64, _mm_maskz_sll_epi64, "avx512f,avx512vl"];
    left [u32];
        [] [_mm_mask_slli_epi64, _mm_maskz_slli_epi64, "avx512f,avx512vl"];
    left per_lane;
        [_mm_sllv_epi64, "avx2"] [_mm_mask_sllv_epi64, _mm_maskz_sllv_epi64, "avx512f,avx512vl"];
    right uniform;
        [_mm_srl_epi64, "sse2"] [_mm_mask_srl_epi64, _mm_maskz_srl_epi64, "avx512f,avx512vl"];
    right [u32];
        [] [_mm_mask_srli_epi64, _mm_maskz_srli_epi64, "avx512f,avx512vl"];
    right per_lane;
        [_mm_srlv_epi64, "avx2"] [_mm_mask_srlv_epi64, _mm_maskz_srlv_epi64, "avx512f,avx512vl"];
}

shifts! {
    __m128i, i64, u64, 2, __mmask8;
    sign_right uniform;
        [_mm_sra_epi64, "avx512f,avx512vl"] [_mm_mask_sra_epi64, _mm_maskz_sra_epi64, "avx512f,avx512vl"];
    sign_right [u32];
        [_mm_srai_epi64, "avx512f,avx512vl"] [_mm_mask_srai_epi64, _mm_maskz_srai_epi64, "avx512f,avx512vl"];
    sign_right per_lane;
        [_mm_srav_epi64, "avx512f,avx512vl"] [_mm_mask_srav_epi64, _mm_maskz_srav_epi64, "avx512f,avx512vl"];
}

shifts! {
    __m256i, u16, u16, 16, __mmask16;
    left uniform;
        [_mm256_sll_epi16, "avx2"] [_mm256_mask_sll_epi16, _mm256_maskz_sll_epi16, "avx512bw,avx512vl"];
    left [u32];
        [] [_mm256_mask_slli_epi16, _mm256_maskz_slli_epi16, "avx512bw,avx512vl"];
    left per_lane;
        [_mm256_sllv_epi16, "avx512bw,avx512vl"] [_mm256_mask_sllv_epi16, _mm256_maskz_sllv_epi16, "avx512bw,avx512vl"];
    right uniform;
        [_mm256_srl_epi16, "avx2"] [_mm256_mask_srl_epi16, _mm256_maskz_srl_epi16, "avx512bw,avx512vl"];
    right [i32];
        [] [_mm256_mask_srli_epi16, _mm256_maskz_srli_epi16, "avx512bw,avx512vl"];
    right per_lane;
        [_mm256_srlv_epi16, "avx512bw,avx512vl"] [_mm256_mask_srlv_epi16, _mm256_maskz_srlv_epi16, "avx512bw,avx512vl"];
}

shifts! {
    __m256i, i16, u16, 16, __mmask16;
    sign_right uniform;
        [_mm256_sra_epi16, "avx2"] [_mm256_mask_sra_epi16, _mm256_maskz_sra_epi16, "avx512bw,avx512vl"];
    sign_right [i32];
        [_mm256_srai_epi16, "avx2"] [];
    sign_right [u32];
        [] [_mm256_mask_srai_epi16, _mm256_maskz_srai_epi16, "avx512bw,avx512vl"];
    sign_right per_lane;
        [_mm256_srav_epi16, "avx512bw,avx512vl"] [_mm256_mask_srav_epi16, _mm256_maskz_srav_epi16, "avx512bw,avx512vl"];
}

shifts! {
    __m256i, u32, u32, 8, __mmask8;
    rotate_left [i32];
        [_mm256_rol_epi32, "avx512f,avx512vl"] [_mm256_mask_rol_epi32, _mm256_maskz_rol_epi32, "avx512f,avx512vl"];
    rotate_left per_lane;
        [_mm256_rolv_epi32, "avx512f,avx512vl"] [_mm256_mask_rolv_epi32, _mm256_maskz_rolv_epi32, "avx512f,avx512vl"];
    rotate_right [i32];
        [_mm256_ror_epi32, "avx512f,avx512vl"] [_mm256_mask_ror_epi32, _mm256_maskz_ror_epi32, "avx512f,avx512vl"];
    rotate_right per_lane;
        [_mm256_rorv_epi32, "avx512f,avx512vl"] [_mm256_mask_rorv_epi32, _mm256_maskz_rorv_epi32, "avx512f,avx512vl"];
    left uniform;
        [_mm256_sll_epi32, "avx2"] [_mm256_mask_sll_epi32, _mm256_maskz_sll_epi32, "avx512f,avx512vl"];
    left [u32];
        [] [_mm256_mask_slli_epi32, _mm256_maskz_slli_epi32, "avx512f,avx512vl"];
    left per_lane;
        [_mm256_sllv_epi32, "avx2"] [_mm256_mask_sllv_epi32, _mm256_maskz_sllv_epi32, "avx512f,avx512vl"];
    right uniform;
        [_mm256_srl_epi32, "avx2"] [_mm256_mask_srl_epi32, _mm256_maskz_srl_epi32, "avx512f,avx512vl"];
    right [u32];
        [] [_mm256_mask_srli_epi32, _mm256_maskz_srli_epi32, "avx512f,avx512vl"];
    right per_lane;
        [_mm256_srlv_epi32, "avx2"] [_mm256_mask_srlv_epi32, _mm256_maskz_srlv_epi32, "avx512f,avx512vl"];
}

shifts! {
    __m256i, i32, u32, 8, __mmask8;
    sign_right uniform;
        [_mm256_sra_epi32, "avx2"] [_mm256_mask_sra_epi32, _mm256_maskz_sra_epi32, "avx512f,avx512vl"];
    sign_right [i32];
        [_mm256_srai_epi32, "avx2"] [];
    sign_right [u32];
        [] [_mm256_mask_srai_epi32, _mm256_maskz_srai_epi32, "avx512f,avx512vl"];
    sign_right per_lane;
        [_mm256_srav_epi32, "avx2"] [_mm256_mask_srav_epi32, _mm256_maskz_srav_epi32, "avx512f,avx512vl"];
}

shifts! {
    __m256i, u64, u64, 4, __mmask8;
    rotate_left [i32];
        [_mm256_rol_epi64, "avx512f,avx512vl"] [_mm256_mask_rol_epi64, _mm256_maskz_rol_epi64, "avx512f,avx512vl"];
    rotate_left per_lane;
        [_mm256_rolv_epi64, "avx512f,avx512vl"] [_mm256_mask_rolv_epi64, _mm256_maskz_rolv_epi64, "avx512f,avx512vl"];
    rotate_right [i32];
        [_mm256_ror_epi64, "avx512f,avx512vl"] [_mm256_mask_ror_epi64, _mm256_maskz_ror_epi64, "avx512f,avx512vl"];
    rotate_right per_lane;
        [_mm256_rorv_epi64, "avx512f,avx512vl"] [_mm256_mask_rorv_epi64, _mm256_maskz_rorv_epi64, "avx512f,avx512vl"];
    left uniform;
        [_mm256_sll_epi64, "avx2"] [_mm256_mask_sll_epi64, _mm256_maskz_sll_epi64, "avx512f,avx512vl"];
    left [u32];
        [] [_mm256_mask_slli_epi64, _mm256_maskz_slli_epi64, "avx512f,avx512vl"];
    left per_lane;
        [_mm256_sllv_epi64, "avx2"] [_mm256_mask_sllv_epi64, _mm256_maskz_sllv_epi64, "avx512f,avx512vl"];
    right uniform;
        [_mm256_srl_epi64, "avx2"] [_mm256_mask_srl_epi64, _mm256_maskz_srl_epi64, "avx512f,avx512vl"];
    right [u32];
        [] [_mm256_mask_srli_epi64, _mm256_maskz_srli_epi64, "avx512f,avx512vl"];
    right per_lane;
        [_mm256_srlv_epi64, "avx2"] [_mm256_mask_srlv_epi64, _mm256_maskz_srlv_epi64, "avx512f,avx512vl"];
}

shifts! {
    __m256i, i64, u64, 4, __mmask8;
    sign_right uniform;
        [_mm256_sra_epi64, "avx512f,avx512vl"] [_mm256_mask_sra_epi64, _mm256_maskz_sra_epi64, "avx512f,avx512vl"];
    sign_right [u32];
        [_mm256_srai_epi64, "avx512f,avx512vl"] [_mm256_mask_srai_epi64, _mm256_maskz_srai_epi64, "avx512f,avx512vl"];
    sign_right per_lane;
        [_mm256_srav_epi64, "avx512f,avx512vl"] [_mm256_mask_srav_epi64, _mm256_maskz_srav_epi64, "avx512f,avx512vl"];
}

shifts! {
    __m512i, u16, u16, 32, __mmask32;
    left uniform;
        [_mm512_sll_epi16, "avx512bw"] [_mm512_mask_sll_epi16, _mm512_maskz_sll_epi16, "avx512bw"];
    left [u32];
        [_mm512_slli_epi16, "avx512bw"] [_mm512_mask_slli_epi16, _mm512_maskz_slli_epi16, "avx512bw"];
    left per_lane;
        [_mm512_sllv_epi16, "avx512bw"] [_mm512_mask_sllv_epi16, _mm512_maskz_sllv_epi16, "avx512bw"];
    right uniform;
        [_mm512_srl_epi16, "avx512bw"] [_mm512_mask_srl_epi16, _mm512_maskz_srl_epi16, "avx512bw"];
    right [u32, i32];
        [] [_mm512_mask_srli_epi16, _mm512_maskz_srli_epi16, "avx512bw"];
    right [u32];
        [_mm512_srli_epi16, "avx512bw"] [];
    right per_lane;
        [_mm512_srlv_epi16, "avx512bw"] [_mm512_mask_srlv_epi16, _mm512_maskz_srlv_epi16, "avx512bw"];
}

shifts! {
    __m512i, i16, u16, 32, __mmask32;
    sign_right uniform;
        [_mm512_sra_epi16, "avx512bw"] [_mm512_mask_sra_epi16, _mm512_maskz_sra_epi16, "avx512bw"];
    sign_right [u32];
        [_mm512_srai_epi16, "avx512bw"] [_mm512_mask_srai_epi16, _mm512_maskz_srai_epi16, "avx512bw"];
    sign_right per_lane;
        [_mm512_srav_epi16, "avx512bw"] [_mm512_mask_srav_epi16, _mm512_maskz_srav_epi16, "avx512bw"];
}

shifts! {
    __m512i, u32, u32, 16, __mmask16;
    rotate_left [i32];
        [_mm512_rol_epi32, "avx512f"] [_mm512_mask_rol_epi32, _mm512_maskz_rol_epi32, "avx512f"];
    rotate_left per_lane;
        [_mm512_rolv_epi32, "avx512f"] [_mm512_mask_rolv_epi32, _mm512_maskz_rolv_epi32, "avx512f"];
    rotate_right [i32];
        [_mm512_ror_epi32, "avx512f"] [_mm512_mask_ror_epi32, _mm512_maskz_ror_epi32, "avx512f"];
    rotate_right per_lane;
        [_mm512_rorv_epi32, "avx512f"] [_mm512_mask_rorv_epi32, _mm512_maskz_rorv_epi32, "avx512f"];
    left uniform;
        [_mm512_sll_epi32, "avx512f"] [_mm512_mask_sll_epi32, _mm512_maskz_sll_epi32, "avx512f"];
    left [u32];
        [_mm512_slli_epi32, "avx512f"] [_mm512_mask_slli_epi32, _mm512_maskz_slli_epi32, "avx512f"];
    left per_lane;
        [_mm512_sllv_epi32, "avx512f"] [_mm512_mask_sllv_epi32, _mm512_maskz_sllv_epi32, "avx512f"];
    right uniform;
        [_mm512_srl_epi32, "avx512f"] [_mm512_mask_srl_epi32, _mm512_maskz_srl_epi32, "avx512f"];
    right [u32];
        [_mm512_srli_epi32, "avx512f"] [_mm512_mask_srli_epi32, _mm512_maskz_srli_epi32, "avx512f"];
    right per_lane;
        [_mm512_srlv_epi32, "avx512f"] [_mm512_mask_srlv_epi32, _mm512_maskz_srlv_epi32, "avx512f"];
}

shifts! {
    __m512i, i32, u32, 16, __mmask16;
    sign_right uniform;
        [_mm512_sra_epi32, "avx512f"] [_mm512_mask_sra_epi32, _mm512_maskz_sra_epi32, "avx512f"];
    sign_right [u32];
        [_mm512_srai_epi32, "avx512f"] [_mm512_mask_srai_epi32, _mm512_maskz_srai_epi32, "avx512f"];
    sign_right per_lane;
        [_mm512_srav_epi32, "avx512f"] [_mm512_mask_srav_epi32, _mm512_maskz_srav_epi32, "avx512f"];
}

shifts! {
    __m512i, u64, u64, 8, __mmask8;
    rotate_left [i32];
        [_mm512_rol_epi64, "avx512f"] [_mm512_mask_rol_epi64, _mm512_maskz_rol_epi64, "avx512f"];
    rotate_left per_lane;
        [_mm512_rolv_epi64, "avx512f"] [_mm512_mask_rolv_epi64, _mm512_maskz_rolv_epi64, "avx512f"];
    rotate_right [i32];
        [_mm512_ror_epi64, "avx512f"] [_mm512_mask_ror_epi64, _mm512_maskz_ror_epi64, "avx512f"];
    rotate_right per_lane;
        [_mm512_rorv_epi64, "avx512f"] [_mm512_mask_rorv_epi64, _mm512_maskz_rorv_epi64, "avx512f"];
    left uniform;
        [_mm512_sll_epi64, "avx512f"] [_mm512_mask_sll_epi64, _mm512_maskz_sll_epi64, "avx512f"];
    left [u32];
        [_mm512_slli_epi64, "avx512f"] [_mm512_mask_slli_epi64, _mm512_maskz_slli_epi64, "avx512f"];
    left per_lane;
        [_mm512_sllv_epi64, "avx512f"] [_mm512_mask_sllv_epi64, _mm512_maskz_sllv_epi64, "avx512f"];
    right uniform;
        [_mm512_srl_epi64, "avx512f"] [_mm512_mask_srl_epi64, _mm512_maskz_srl_epi64, "avx512f"];
    right [u32];
        [_mm512_srli_epi64, "avx512f"] [_mm512_mask_srli_epi64, _mm512_maskz_srli_epi64, "avx512f"];
    right per_lane;
        [_mm512_srlv_epi64, "avx512f"] [_mm512_mask_srlv_epi64, _mm512_maskz_srlv_epi64, "avx512f"];
}

shifts! {
    __m512i, i64, u64, 8, __mmask8;
    sign_right uniform;
        [_mm512_sra_epi64, "avx512f"] [_mm512_mask_sra_epi64, _mm512_maskz_sra_epi64, "avx512f"];
    sign_right [u32];
        [_mm512_srai_epi64, "avx512f"] [_mm512_mask_srai_epi64, _mm512_maskz_srai_epi64, "avx512f"];
    sign_right per_lane;
        [_mm512_srav_epi64, "avx512f"] [_mm512_mask_srav_epi64, _mm512_maskz_srav_epi64, "avx512f"];
}

funnel_shifts! {
    __m128i, u16, 8, __mmask8, "avx512vbmi2,avx512vl", left;
    _mm_shldi_epi16, _mm_mask_shldi_epi16, _mm_maskz_shldi_epi16;
    _mm_shldv_epi16, _mm_mask_shldv_epi16, _mm_maskz_shldv_epi16;
    __m128i, u16, 8, __mmask8, "avx512vbmi2,avx512vl", right;
    _mm_shrdi_epi16, _mm_mask_shrdi_epi16, _mm_maskz_shrdi_epi16;
    _mm_shrdv_epi16, _mm_mask_shrdv_epi16, _mm_maskz_shrdv_epi16;
    __m128i, u32, 4, __mmask8, "avx512vbmi2,avx512vl", left;
    _mm_shldi_epi32, _mm_mask_shldi_epi32, _mm_maskz_shldi_epi32;
    _mm_shldv_epi32, _mm_mask_shldv_epi32, _mm_maskz_shldv_epi32;
    __m128i, u32, 4, __mmask8, "avx512vbmi2,avx512vl", right;
    _mm_shrdi_epi32, _mm_mask_shrdi_epi32, _mm_maskz_shrdi_epi32;
    _mm_shrdv_epi32, _mm_mask_shrdv_epi32, _mm_maskz_shrdv_epi32;
    __m128i, u64, 2, __mmask8, "avx512vbmi2,avx512vl", left;
    _mm_shldi_epi64, _mm_mask_shldi_epi64, _mm_maskz_shldi_epi64;
    _mm_shldv_epi64, _mm_mask_shldv_epi64, _mm_maskz_shldv_epi64;
    __m128i, u64, 2, __mmask8, "avx512vbmi2,avx512vl", right;
    _mm_shrdi_epi64, _mm_mask_shrdi_epi64, _mm_maskz_shrdi_epi64;
    _mm_shrdv_epi64, _mm_mask_shrdv_epi64, _mm_maskz_shrdv_epi64;
    __m256i, u16, 16, __mmask16, "avx512vbmi2,avx512vl", left;
    _mm256_shldi_epi16, _mm256_mask_shldi_epi16, _mm256_maskz_shldi_epi16;
    _mm256_shldv_epi16, _mm256_mask_shldv_epi16, _mm256_maskz_shldv_epi16;
    __m256i, u16, 16, __mmask16, "avx512vbmi2,avx512vl", right;
    _mm256_shrdi_epi16, _mm256_mask_shrdi_epi16, _mm256_maskz_shrdi_epi16;
    _mm256_shrdv_epi16, _mm256_mask_shrdv_epi16, _mm256_maskz_shrdv_epi16;
    __m256i, u32, 8, __mmask8, "avx512vbmi2,avx512vl", left;
    _mm256_shldi_epi32, _mm256_mask_shldi_epi32, _mm256_maskz_shldi_epi32;
    _mm256_shldv_epi32, _mm256_mask_shldv_epi32, _mm256_maskz_shldv_epi32;
    __m256i, u32, 8, __mmask8, "avx512vbmi2,avx512vl", right;
    _mm256_shrdi_epi32, _mm256_mask_shrdi_epi32, _mm256_maskz_shrdi_epi32;
    _mm256_shrdv_epi32, _mm256_mask_shrdv_epi32, _mm256_maskz_shrdv_epi32;
    __m256i, u64, 4, __mmask8, "avx512vbmi2,avx512vl", left;
    _mm256_shldi_epi64, _mm256_mask_shldi_epi64, _mm256_maskz_shldi_epi64;
    _mm256_shldv_epi64, _mm256_mask_shldv_epi64, _mm256_maskz_shldv_epi64;
    __m256i, u64, 4, __mmask8, "avx512vbmi2,avx512vl", right;
    _mm256_shrdi_epi64, _mm256_mask_shrdi_epi64, _mm256_maskz_shrdi_epi64;
    _mm256_shrdv_epi64, _mm256_mask_shrdv_epi64, _mm256_maskz_shrdv_epi64;
    __m512i, u16, 32, __mmask32, "avx512vbmi2", left;
    _mm512_shldi_epi16, _mm512_mask_shldi_epi16, _mm512_maskz_shldi_epi16;
    _mm512_shldv_epi16, _mm512_mask_shldv_epi16, _mm512_maskz_shldv_epi16;
    __m512i, u16, 32, __mmask32, "avx512vbmi2", right;
    _mm512_shrdi_epi16, _mm512_mask_shrdi_epi16, _mm512_maskz_shrdi_epi16;
    _mm512_shrdv_epi16, _mm512_mask_shrdv_epi16, _mm512_maskz_shrdv_epi16;
    __m512i, u32, 16, __mmask16, "avx512vbmi2", left;
    _mm512_shldi_epi32, _mm512_mask_shldi_epi32, _mm512_maskz_shldi_epi32;
    _mm512_shldv_epi32, _mm512_mask_shldv_epi32, _mm512_maskz_shldv_epi32;
    __m512i, u32, 16, __mmask16, "avx512vbmi2", right;
    _mm512_shrdi_epi32, _mm512_mask_shrdi_epi32, _mm512_maskz_shrdi_epi32;
    _mm512_shrdv_epi32, _mm512_mask_shrdv_epi32, _mm512_maskz_shrdv_epi32;
    __m512i, u64, 8, __mmask8, "avx512vbmi2", left;
    _mm512_shldi_epi64, _mm512_mask_shldi_epi64, _mm512_maskz_shldi_epi64;
    _mm512_shldv_epi64, _mm512_mask_shldv_epi64, _mm512_maskz_shldv_epi64;
    __m512i, u64, 8, __mmask8, "avx512vbmi2", right;
    _mm512_shrdi_epi64, _mm512_mask_shrdi_epi64, _mm512_maskz_shrdi_epi64;
    _mm512_shrdv_epi64, _mm512_mask_shrdv_epi64, _mm512_maskz_shrdv_epi64;
}
