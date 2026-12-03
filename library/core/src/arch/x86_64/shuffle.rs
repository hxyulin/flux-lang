//! Shuffle lanes within 128-bit blocks or select whole blocks from two vectors.
use super::{
    _MM_PERM_ENUM, __m128, __m128d, __m128i, __m256, __m256d, __m256i, __m512, __m512d,
    __m512i, __mmask8, __mmask16, __mmask32, __mmask64,
};
use crate::mem::transmute;

macro_rules! shuffle_lane {
    (words, $i:ident, $control:ident, $count:literal; $a:ident) => {
        $a[($i & !3) | (($control >> (2 * ($i & 3))) & 3) as usize]
    };
    (low_words, $i:ident, $control:ident, $count:literal; $a:ident) => {
        if $i & 4 == 0 { shuffle_lane!(words, $i, $control, $count; $a) } else { $a[$i] }
    };
    (high_words, $i:ident, $control:ident, $count:literal; $a:ident) => {
        if $i & 4 != 0 { shuffle_lane!(words, $i, $control, $count; $a) } else { $a[$i] }
    };
    (single, $i:ident, $control:ident, $count:literal; $a:ident, $b:ident) => {{
        let lane = $i & 3;
        let index = ($i & !3) | (($control >> (2 * lane)) & 3) as usize;
        if lane < 2 { $a[index] } else { $b[index] }
    }};
    (double, $i:ident, $control:ident, $count:literal; $a:ident, $b:ident) => {{
        let index = ($i & !1) | (($control >> $i) & 1) as usize;
        if $i & 1 == 0 { $a[index] } else { $b[index] }
    }};
    (double_local, $i:ident, $control:ident, $count:literal; $a:ident) => {
        $a[($i & !1) | (($control >> $i) & 1) as usize]
    };
    (two_blocks, $i:ident, $control:ident, $count:literal; $a:ident, $b:ident) => {{
        let half = $count / 2;
        let field = ($control >> (($i / half) * 4)) as usize;
        let index = (field & 1) * half + $i % half;
        if field & 8 != 0 {
            Default::default()
        } else if field & 2 != 0 {
            $b[index]
        } else {
            $a[index]
        }
    }};
    (blocks32, $i:ident, $control:ident, $count:literal; $a:ident, $b:ident) => {
        shuffle_blocks!($i, $control, $count, 4; $a, $b)
    };
    (blocks64, $i:ident, $control:ident, $count:literal; $a:ident, $b:ident) => {
        shuffle_blocks!($i, $control, $count, 2; $a, $b)
    };
}

macro_rules! shuffle_blocks {
    ($i:ident, $control:ident, $count:literal, $block:literal; $a:ident, $b:ident) => {{
        let blocks = $count / $block;
        let block = $i / $block;
        let selected = ($control >> (block * (blocks / 2))) as usize & (blocks - 1);
        let index = selected * $block + $i % $block;
        if block < blocks / 2 { $a[index] } else { $b[index] }
    }};
}

macro_rules! check_shuffle_control {
    (double_local, $control:ident, $count:literal) => {
        const { assert!($control >= 0 && $control < (1 << $count)); }
    };
    ($op:ident, $control:ident, $count:literal) => {
        const { assert!($control >= 0 && $control < 256); }
    };
}

macro_rules! shuffle_lanes {
    ($vec:ty, $lane:ty, $count:literal, $op:ident, $control:ident;
        $a:ident $(, $b:ident)?; $fallback:expr, $mask:expr) => {{
        check_shuffle_control!($op, $control, $count);
        // SAFETY: each array covers every byte of its vector.
        let $a: [$lane; $count] = unsafe { transmute($a) };
        $(let $b: [$lane; $count] = unsafe { transmute($b) };)?
        let mut result: [$lane; $count] = $fallback;
        for i in 0..$count {
            if ($mask >> i) & 1 != 0 {
                result[i] = shuffle_lane!($op, i, $control, $count; $a $(, $b)?);
            }
        }
        // SAFETY: the initialized lane array has exactly the output vector layout.
        unsafe { transmute::<[$lane; $count], $vec>(result) }
    }};
}

macro_rules! immediate_shuffles {
    ($($vec:ty, $lane:ty, $count:literal, $mask:ty, $op:ident, ($a:ident $(, $b:ident)?);
        [$($plain:ident, $feature:literal, $plain_ty:ty, $plain_pos:literal)?]
        [$($merge:ident, $merge_feature:literal, $merge_ty:ty, $merge_pos:literal)?]
        [$($zero:ident, $zero_feature:literal, $zero_ty:ty, $zero_pos:literal)?];)+) => {$(
        immediate_shuffles!(@plain $vec, $lane, $count, $op, ($a $(, $b)?);
            [$($plain, $feature, $plain_ty, $plain_pos)?]);
        immediate_shuffles!(@merge $vec, $lane, $count, $mask, $op, ($a $(, $b)?);
            [$($merge, $merge_feature, $merge_ty, $merge_pos)?]);
        immediate_shuffles!(@zero $vec, $lane, $count, $mask, $op, ($a $(, $b)?);
            [$($zero, $zero_feature, $zero_ty, $zero_pos)?]);
    )+};

    (@plain $vec:ty, $lane:ty, $count:literal, $op:ident, $args:tt; []) => {};
    (@plain $vec:ty, $lane:ty, $count:literal, $op:ident, ($a:ident $(, $b:ident)?);
        [$name:ident, $feature:literal, $control_ty:ty, $position:literal]) => {
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($position)]
        pub fn $name<const CONTROL: $control_ty>($a: $vec $(, $b: $vec)?) -> $vec {
            shuffle_lanes!($vec, $lane, $count, $op, CONTROL; $a $(, $b)?; [0 as $lane; $count], u64::MAX)
        }
    };

    (@merge $vec:ty, $lane:ty, $count:literal, $mask:ty, $op:ident, $args:tt; []) => {};
    (@merge $vec:ty, $lane:ty, $count:literal, $mask:ty, $op:ident, ($a:ident $(, $b:ident)?);
        [$name:ident, $feature:literal, $control_ty:ty, $position:literal]) => {
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($position)]
        pub fn $name<const CONTROL: $control_ty>(source: $vec, mask: $mask, $a: $vec $(, $b: $vec)?) -> $vec {
            // SAFETY: the array contains every lane of the vector.
            let fallback = unsafe { transmute(source) };
            shuffle_lanes!($vec, $lane, $count, $op, CONTROL; $a $(, $b)?; fallback, mask as u64)
        }
    };

    (@zero $vec:ty, $lane:ty, $count:literal, $mask:ty, $op:ident, $args:tt; []) => {};
    (@zero $vec:ty, $lane:ty, $count:literal, $mask:ty, $op:ident, ($a:ident $(, $b:ident)?);
        [$name:ident, $feature:literal, $control_ty:ty, $position:literal]) => {
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics($position)]
        pub fn $name<const CONTROL: $control_ty>(mask: $mask, $a: $vec $(, $b: $vec)?) -> $vec {
            shuffle_lanes!($vec, $lane, $count, $op, CONTROL; $a $(, $b)?; [0 as $lane; $count], mask as u64)
        }
    };
}

fn shuffle_bytes<const N: usize>(value: [u8; N], control: [u8; N], mut result: [u8; N], mask: u64) -> [u8; N] {
    for i in 0..N {
        if (mask >> i) & 1 != 0 {
            let index = control[i];
            result[i] = if index & 0x80 != 0 { 0 } else { value[(i & !15) | usize::from(index & 15)] };
        }
    }
    result
}

#[target_feature(enable = "avx512bw")]
pub fn _mm512_shuffle_epi8(a: __m512i, b: __m512i) -> __m512i {
    __m512i(shuffle_bytes(a.0, b.0, [0; 64], u64::MAX))
}

macro_rules! masked_byte_shuffles {
    ($($vec:ident, $count:literal, $mask:ty, $feature:literal; $merge:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $merge(source: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
            $vec(shuffle_bytes(a.0, b.0, source.0, mask as u64))
        }

        #[target_feature(enable = $feature)]
        pub fn $zero(mask: $mask, a: $vec, b: $vec) -> $vec {
            $vec(shuffle_bytes(a.0, b.0, [0; $count], mask as u64))
        }
    )+};
}

masked_byte_shuffles! {
    __m128i, 16, __mmask16, "avx512bw,avx512vl"; _mm_mask_shuffle_epi8, _mm_maskz_shuffle_epi8;
    __m256i, 32, __mmask32, "avx512bw,avx512vl"; _mm256_mask_shuffle_epi8, _mm256_maskz_shuffle_epi8;
    __m512i, 64, __mmask64, "avx512bw"; _mm512_mask_shuffle_epi8, _mm512_maskz_shuffle_epi8;
}

macro_rules! indexed_shuffle {
    ($vec:ty, $lane:ty, $index_vec:ty, $index_lane:ty, $count:literal, $group:literal, $shift:literal;
        $value:expr, $indices:expr, $fallback:expr, $mask:expr) => {{
        // SAFETY: the array representations cover all input lanes and index bits.
        let values = unsafe { transmute::<$vec, [$lane; $count]>($value) };
        let indices = unsafe { transmute::<$index_vec, [$index_lane; $count]>($indices) };
        let mut result: [$lane; $count] = $fallback;
        for i in 0..$count {
            if ($mask >> i) & 1 != 0 {
                let lane = ((indices[i] >> $shift) as usize) & ($group - 1);
                result[i] = values[(i & !($group - 1)) | lane];
            }
        }
        // SAFETY: the result has the complete initialized vector layout.
        unsafe { transmute::<[$lane; $count], $vec>(result) }
    }};
}

macro_rules! indexed_shuffles {
    ($($vec:ty, $lane:ty, $index_vec:ty, $index_lane:ty, $count:literal, $group:literal, $shift:literal, $mask:ty;
        $plain:ident, $feature:literal; [$($merge:ident, $zero:ident, $masked_feature:literal)?];)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $plain(value: $vec, indices: $index_vec) -> $vec {
            indexed_shuffle!($vec, $lane, $index_vec, $index_lane, $count, $group, $shift;
                value, indices, [0 as $lane; $count], u64::MAX)
        }

        $(
            #[target_feature(enable = $masked_feature)]
            pub fn $merge(source: $vec, mask: $mask, value: $vec, indices: $index_vec) -> $vec {
                // SAFETY: the fallback array contains every byte of the vector.
                let fallback = unsafe { transmute(source) };
                indexed_shuffle!($vec, $lane, $index_vec, $index_lane, $count, $group, $shift;
                    value, indices, fallback, mask as u64)
            }

            #[target_feature(enable = $masked_feature)]
            pub fn $zero(mask: $mask, value: $vec, indices: $index_vec) -> $vec {
                indexed_shuffle!($vec, $lane, $index_vec, $index_lane, $count, $group, $shift;
                    value, indices, [0 as $lane; $count], mask as u64)
            }
        )?
    )+};
}

pub use super::rearrange::{
    _mm512_mask_permutexvar_epi32 as _mm512_mask_permutevar_epi32,
    _mm512_permutexvar_epi32 as _mm512_permutevar_epi32,
};

immediate_shuffles! {
    __m128i, u32, 4, __mmask8, words, (a);
    []
    [_mm_mask_shuffle_epi32, "avx512f,avx512vl", _MM_PERM_ENUM, 3]
    [_mm_maskz_shuffle_epi32, "avx512f,avx512vl", _MM_PERM_ENUM, 2];
    __m128d, f64, 2, __mmask8, double, (a, b);
    [_mm_shuffle_pd, "sse2", i32, 2]
    [_mm_mask_shuffle_pd, "avx512f,avx512vl", i32, 4]
    [_mm_maskz_shuffle_pd, "avx512f,avx512vl", i32, 3];
    __m128, f32, 4, __mmask8, single, (a, b);
    [_mm_shuffle_ps, "sse", i32, 2]
    [_mm_mask_shuffle_ps, "avx512f,avx512vl", i32, 4]
    [_mm_maskz_shuffle_ps, "avx512f,avx512vl", i32, 3];
    __m128i, u16, 8, __mmask8, high_words, (a);
    [_mm_shufflehi_epi16, "sse2", i32, 1]
    [_mm_mask_shufflehi_epi16, "avx512bw,avx512vl", i32, 3]
    [_mm_maskz_shufflehi_epi16, "avx512bw,avx512vl", i32, 2];
    __m128i, u16, 8, __mmask8, low_words, (a);
    [_mm_shufflelo_epi16, "sse2", i32, 1]
    [_mm_mask_shufflelo_epi16, "avx512bw,avx512vl", i32, 3]
    [_mm_maskz_shufflelo_epi16, "avx512bw,avx512vl", i32, 2];
    __m256i, u32, 8, __mmask8, words, (a);
    [_mm256_shuffle_epi32, "avx2", i32, 1]
    [_mm256_mask_shuffle_epi32, "avx512f,avx512vl", _MM_PERM_ENUM, 3]
    [_mm256_maskz_shuffle_epi32, "avx512f,avx512vl", _MM_PERM_ENUM, 2];
    __m256, f32, 8, __mmask8, blocks32, (a, b);
    [_mm256_shuffle_f32x4, "avx512f,avx512vl", i32, 2]
    [_mm256_mask_shuffle_f32x4, "avx512f,avx512vl", i32, 4]
    [_mm256_maskz_shuffle_f32x4, "avx512f,avx512vl", i32, 3];
    __m256d, f64, 4, __mmask8, blocks64, (a, b);
    [_mm256_shuffle_f64x2, "avx512f,avx512vl", i32, 2]
    [_mm256_mask_shuffle_f64x2, "avx512f,avx512vl", i32, 4]
    [_mm256_maskz_shuffle_f64x2, "avx512f,avx512vl", i32, 3];
    __m256i, u32, 8, __mmask8, blocks32, (a, b);
    [_mm256_shuffle_i32x4, "avx512f,avx512vl", i32, 2]
    [_mm256_mask_shuffle_i32x4, "avx512f,avx512vl", i32, 4]
    [_mm256_maskz_shuffle_i32x4, "avx512f,avx512vl", i32, 3];
    __m256i, u64, 4, __mmask8, blocks64, (a, b);
    [_mm256_shuffle_i64x2, "avx512f,avx512vl", i32, 2]
    [_mm256_mask_shuffle_i64x2, "avx512f,avx512vl", i32, 4]
    [_mm256_maskz_shuffle_i64x2, "avx512f,avx512vl", i32, 3];
    __m256d, f64, 4, __mmask8, double, (a, b);
    [_mm256_shuffle_pd, "avx", i32, 2]
    [_mm256_mask_shuffle_pd, "avx512f,avx512vl", i32, 4]
    [_mm256_maskz_shuffle_pd, "avx512f,avx512vl", i32, 3];
    __m256, f32, 8, __mmask8, single, (a, b);
    [_mm256_shuffle_ps, "avx", i32, 2]
    [_mm256_mask_shuffle_ps, "avx512f,avx512vl", i32, 4]
    [_mm256_maskz_shuffle_ps, "avx512f,avx512vl", i32, 3];
    __m256i, u16, 16, __mmask16, high_words, (a);
    [_mm256_shufflehi_epi16, "avx2", i32, 1]
    [_mm256_mask_shufflehi_epi16, "avx512bw,avx512vl", i32, 3]
    [_mm256_maskz_shufflehi_epi16, "avx512bw,avx512vl", i32, 2];
    __m256i, u16, 16, __mmask16, low_words, (a);
    [_mm256_shufflelo_epi16, "avx2", i32, 1]
    [_mm256_mask_shufflelo_epi16, "avx512bw,avx512vl", i32, 3]
    [_mm256_maskz_shufflelo_epi16, "avx512bw,avx512vl", i32, 2];
    __m512i, u32, 16, __mmask16, words, (a);
    [_mm512_shuffle_epi32, "avx512f", _MM_PERM_ENUM, 1]
    [_mm512_mask_shuffle_epi32, "avx512f", _MM_PERM_ENUM, 3]
    [_mm512_maskz_shuffle_epi32, "avx512f", _MM_PERM_ENUM, 2];
    __m512, f32, 16, __mmask16, blocks32, (a, b);
    [_mm512_shuffle_f32x4, "avx512f", i32, 2]
    [_mm512_mask_shuffle_f32x4, "avx512f", i32, 4]
    [_mm512_maskz_shuffle_f32x4, "avx512f", i32, 3];
    __m512d, f64, 8, __mmask8, blocks64, (a, b);
    [_mm512_shuffle_f64x2, "avx512f", i32, 2]
    [_mm512_mask_shuffle_f64x2, "avx512f", i32, 4]
    [_mm512_maskz_shuffle_f64x2, "avx512f", i32, 3];
    __m512i, u32, 16, __mmask16, blocks32, (a, b);
    [_mm512_shuffle_i32x4, "avx512f", i32, 2]
    [_mm512_mask_shuffle_i32x4, "avx512f", i32, 4]
    [_mm512_maskz_shuffle_i32x4, "avx512f", i32, 3];
    __m512i, u64, 8, __mmask8, blocks64, (a, b);
    [_mm512_shuffle_i64x2, "avx512f", i32, 2]
    [_mm512_mask_shuffle_i64x2, "avx512f", i32, 4]
    [_mm512_maskz_shuffle_i64x2, "avx512f", i32, 3];
    __m512d, f64, 8, __mmask8, double, (a, b);
    [_mm512_shuffle_pd, "avx512f", i32, 2]
    [_mm512_mask_shuffle_pd, "avx512f", i32, 4]
    [_mm512_maskz_shuffle_pd, "avx512f", i32, 3];
    __m512, f32, 16, __mmask16, single, (a, b);
    [_mm512_shuffle_ps, "avx512f", i32, 2]
    [_mm512_mask_shuffle_ps, "avx512f", i32, 4]
    [_mm512_maskz_shuffle_ps, "avx512f", i32, 3];
    __m512i, u16, 32, __mmask32, high_words, (a);
    [_mm512_shufflehi_epi16, "avx512bw", i32, 1]
    [_mm512_mask_shufflehi_epi16, "avx512bw", i32, 3]
    [_mm512_maskz_shufflehi_epi16, "avx512bw", i32, 2];
    __m512i, u16, 32, __mmask32, low_words, (a);
    [_mm512_shufflelo_epi16, "avx512bw", i32, 1]
    [_mm512_mask_shufflelo_epi16, "avx512bw", i32, 3]
    [_mm512_maskz_shufflelo_epi16, "avx512bw", i32, 2];
}

immediate_shuffles! {
    __m128d, f64, 2, __mmask8, double_local, (a);
    [_mm_permute_pd, "avx", i32, 1]
    [_mm_mask_permute_pd, "avx512f,avx512vl", i32, 3]
    [_mm_maskz_permute_pd, "avx512f,avx512vl", i32, 2];
    __m128, f32, 4, __mmask8, words, (a);
    [_mm_permute_ps, "avx", i32, 1]
    [_mm_mask_permute_ps, "avx512f,avx512vl", i32, 3]
    [_mm_maskz_permute_ps, "avx512f,avx512vl", i32, 2];
    __m256d, f64, 4, __mmask8, two_blocks, (a, b);
    [_mm256_permute2f128_pd, "avx", i32, 2]
    []
    [];
    __m256, f32, 8, __mmask8, two_blocks, (a, b);
    [_mm256_permute2f128_ps, "avx", i32, 2]
    []
    [];
    __m256i, u64, 4, __mmask8, two_blocks, (a, b);
    [_mm256_permute2f128_si256, "avx", i32, 2]
    []
    [];
    __m256i, u64, 4, __mmask8, two_blocks, (a, b);
    [_mm256_permute2x128_si256, "avx2", i32, 2]
    []
    [];
    __m256i, u64, 4, __mmask8, words, (a);
    [_mm256_permute4x64_epi64, "avx2", i32, 1]
    []
    [];
    __m256d, f64, 4, __mmask8, words, (a);
    [_mm256_permute4x64_pd, "avx2", i32, 1]
    []
    [];
    __m256d, f64, 4, __mmask8, double_local, (a);
    [_mm256_permute_pd, "avx", i32, 1]
    [_mm256_mask_permute_pd, "avx512f,avx512vl", i32, 3]
    [_mm256_maskz_permute_pd, "avx512f,avx512vl", i32, 2];
    __m256, f32, 8, __mmask8, words, (a);
    [_mm256_permute_ps, "avx", i32, 1]
    [_mm256_mask_permute_ps, "avx512f,avx512vl", i32, 3]
    [_mm256_maskz_permute_ps, "avx512f,avx512vl", i32, 2];
    __m256i, u64, 4, __mmask8, words, (a);
    [_mm256_permutex_epi64, "avx512f,avx512vl", i32, 1]
    [_mm256_mask_permutex_epi64, "avx512f,avx512vl", i32, 3]
    [_mm256_maskz_permutex_epi64, "avx512f,avx512vl", i32, 2];
    __m256d, f64, 4, __mmask8, words, (a);
    [_mm256_permutex_pd, "avx512f,avx512vl", i32, 1]
    [_mm256_mask_permutex_pd, "avx512f,avx512vl", i32, 3]
    [_mm256_maskz_permutex_pd, "avx512f,avx512vl", i32, 2];
    __m512d, f64, 8, __mmask8, double_local, (a);
    [_mm512_permute_pd, "avx512f", i32, 1]
    [_mm512_mask_permute_pd, "avx512f", i32, 3]
    [_mm512_maskz_permute_pd, "avx512f", i32, 2];
    __m512, f32, 16, __mmask16, words, (a);
    [_mm512_permute_ps, "avx512f", i32, 1]
    [_mm512_mask_permute_ps, "avx512f", i32, 3]
    [_mm512_maskz_permute_ps, "avx512f", i32, 2];
    __m512i, u64, 8, __mmask8, words, (a);
    [_mm512_permutex_epi64, "avx512f", i32, 1]
    [_mm512_mask_permutex_epi64, "avx512f", i32, 3]
    [_mm512_maskz_permutex_epi64, "avx512f", i32, 2];
    __m512d, f64, 8, __mmask8, words, (a);
    [_mm512_permutex_pd, "avx512f", i32, 1]
    [_mm512_mask_permutex_pd, "avx512f", i32, 3]
    [_mm512_maskz_permutex_pd, "avx512f", i32, 2];
}

indexed_shuffles! {
    __m128d, f64, __m128i, u64, 2, 2, 1, __mmask8;
    _mm_permutevar_pd, "avx";
    [_mm_mask_permutevar_pd, _mm_maskz_permutevar_pd, "avx512f,avx512vl"];
    __m128, f32, __m128i, u32, 4, 4, 0, __mmask8;
    _mm_permutevar_ps, "avx";
    [_mm_mask_permutevar_ps, _mm_maskz_permutevar_ps, "avx512f,avx512vl"];
    __m256i, u32, __m256i, u32, 8, 8, 0, __mmask8;
    _mm256_permutevar8x32_epi32, "avx2";
    [];
    __m256, f32, __m256i, u32, 8, 8, 0, __mmask8;
    _mm256_permutevar8x32_ps, "avx2";
    [];
    __m256d, f64, __m256i, u64, 4, 2, 1, __mmask8;
    _mm256_permutevar_pd, "avx";
    [_mm256_mask_permutevar_pd, _mm256_maskz_permutevar_pd, "avx512f,avx512vl"];
    __m256, f32, __m256i, u32, 8, 4, 0, __mmask8;
    _mm256_permutevar_ps, "avx";
    [_mm256_mask_permutevar_ps, _mm256_maskz_permutevar_ps, "avx512f,avx512vl"];
    __m512d, f64, __m512i, u64, 8, 2, 1, __mmask8;
    _mm512_permutevar_pd, "avx512f";
    [_mm512_mask_permutevar_pd, _mm512_maskz_permutevar_pd, "avx512f"];
    __m512, f32, __m512i, u32, 16, 4, 0, __mmask16;
    _mm512_permutevar_ps, "avx512f";
    [_mm512_mask_permutevar_ps, _mm512_maskz_permutevar_ps, "avx512f"];
}
