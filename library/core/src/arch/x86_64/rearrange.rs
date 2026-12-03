//! Packed lane interleaving and selection.
use super::{
    __m128, __m128d, __m128h, __m128i, __m256, __m256d, __m256h, __m256i, __m512, __m512d,
    __m512h, __m512i, __mmask8, __mmask16, __mmask32, __mmask64,
};
use crate::mem::{size_of, transmute};
use crate::ops::{Add, Sub};

fn interleave<T: Copy, const N: usize>(
    a: [T; N],
    b: [T; N],
    mut lanes: [T; N],
    mask: u64,
    upper: bool,
) -> [T; N] {
    let lanes_per_block = 16 / size_of::<T>();
    let offset = if upper { lanes_per_block / 2 } else { 0 };
    for i in 0..N {
        if (mask >> i) & 1 != 0 {
            // Each 128-bit block selects its own low or high lanes.
            let index = i / lanes_per_block * lanes_per_block + offset + (i % lanes_per_block) / 2;
            lanes[i] = if i % 2 == 0 { a[index] } else { b[index] };
        }
    }
    lanes
}

macro_rules! unpack {
    (
        $($vec:ty, $lane:ty, $count:literal, $mask:ty, $upper:literal;
        $name:ident, $feature:literal; $merge:ident, $zero:ident, $masked_feature:literal;)+
    ) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec, b: $vec) -> $vec {
            // SAFETY: the vectors and lane arrays use identical lane bytes.
            let (a, b): ([$lane; $count], [$lane; $count]) = unsafe { (transmute(a), transmute(b)) };
            // SAFETY: the result has the complete initialized vector representation.
            unsafe { transmute(interleave(a, b, a, u64::MAX, $upper)) }
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $merge(source: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
            // SAFETY: all three vectors have the indicated lane layout.
            let a: [$lane; $count] = unsafe { transmute(a) };
            let b: [$lane; $count] = unsafe { transmute(b) };
            let source: [$lane; $count] = unsafe { transmute(source) };
            // SAFETY: interleave returns every lane, with unselected source lanes preserved.
            unsafe { transmute(interleave(a, b, source, mask as u64, $upper)) }
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $zero(mask: $mask, a: $vec, b: $vec) -> $vec {
            // SAFETY: zero bits represent an initialized zero in each lane.
            let zero: $vec = unsafe { transmute([0 as $lane; $count]) };
            $merge(zero, mask, a, b)
        }
    )+};
}

pub(super) fn select_lanes<T: Copy, const N: usize>(
    mut a: [T; N],
    b: [T; N],
    mask: u64,
) -> [T; N] {
    for i in 0..N {
        if (mask >> i) & 1 != 0 {
            a[i] = b[i];
        }
    }
    a
}

#[target_feature(enable = "sse")]
pub fn _mm_movehl_ps(a: __m128, b: __m128) -> __m128 {
    __m128([b.0[2], b.0[3], a.0[2], a.0[3]])
}

#[target_feature(enable = "sse")]
pub fn _mm_movelh_ps(a: __m128, b: __m128) -> __m128 {
    __m128([a.0[0], a.0[1], b.0[0], b.0[1]])
}

/// Transposes the matrix stored in four packed rows.
#[allow(non_snake_case)]
#[target_feature(enable = "sse")]
pub fn _MM_TRANSPOSE4_PS(row0: &mut __m128, row1: &mut __m128, row2: &mut __m128, row3: &mut __m128) {
    let rows = [row0.0, row1.0, row2.0, row3.0];
    *row0 = __m128([rows[0][0], rows[1][0], rows[2][0], rows[3][0]]);
    *row1 = __m128([rows[0][1], rows[1][1], rows[2][1], rows[3][1]]);
    *row2 = __m128([rows[0][2], rows[1][2], rows[2][2], rows[3][2]]);
    *row3 = __m128([rows[0][3], rows[1][3], rows[2][3], rows[3][3]]);
}

#[target_feature(enable = "sse2")]
pub fn _mm_move_epi64(a: __m128i) -> __m128i {
    super::_mm_cvtsi64_si128(super::_mm_cvtsi128_si64(a))
}

fn duplicate_pairs<T: Copy, const N: usize>(mut lanes: [T; N], offset: usize) -> [T; N] {
    for i in (0..N).step_by(2) {
        let value = lanes[i + offset];
        lanes[i] = value;
        lanes[i + 1] = value;
    }
    lanes
}

macro_rules! duplicate_moves {
    ($($plain:ident, $merge:ident, $zero:ident, $vec:ident, $lanes:literal, $mask:ty,
        $offset:literal, $plain_feature:literal, $masked_feature:literal;)+) => {$(
        #[target_feature(enable = $plain_feature)]
        pub fn $plain(a: $vec) -> $vec {
            $vec(duplicate_pairs(a.0, $offset))
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $merge(source: $vec, mask: $mask, a: $vec) -> $vec {
            $vec(select_lanes(source.0, duplicate_pairs(a.0, $offset), mask as u64))
        }

        #[target_feature(enable = $masked_feature)]
        pub fn $zero(mask: $mask, a: $vec) -> $vec {
            $merge($vec([0.0; $lanes]), mask, a)
        }
    )+};
}

duplicate_moves! {
    _mm_movedup_pd, _mm_mask_movedup_pd, _mm_maskz_movedup_pd, __m128d, 2, __mmask8, 0, "sse3", "avx512f,avx512vl";
    _mm_movehdup_ps, _mm_mask_movehdup_ps, _mm_maskz_movehdup_ps, __m128, 4, __mmask8, 1, "sse3", "avx512f,avx512vl";
    _mm_moveldup_ps, _mm_mask_moveldup_ps, _mm_maskz_moveldup_ps, __m128, 4, __mmask8, 0, "sse3", "avx512f,avx512vl";
    _mm256_movedup_pd, _mm256_mask_movedup_pd, _mm256_maskz_movedup_pd, __m256d, 4, __mmask8, 0, "avx", "avx512f,avx512vl";
    _mm256_movehdup_ps, _mm256_mask_movehdup_ps, _mm256_maskz_movehdup_ps, __m256, 8, __mmask8, 1, "avx", "avx512f,avx512vl";
    _mm256_moveldup_ps, _mm256_mask_moveldup_ps, _mm256_maskz_moveldup_ps, __m256, 8, __mmask8, 0, "avx", "avx512f,avx512vl";
    _mm512_movedup_pd, _mm512_mask_movedup_pd, _mm512_maskz_movedup_pd, __m512d, 8, __mmask8, 0, "avx512f", "avx512f";
    _mm512_movehdup_ps, _mm512_mask_movehdup_ps, _mm512_maskz_movehdup_ps, __m512, 16, __mmask16, 1, "avx512f", "avx512f";
    _mm512_moveldup_ps, _mm512_mask_moveldup_ps, _mm512_maskz_moveldup_ps, __m512, 16, __mmask16, 0, "avx512f", "avx512f";
}

macro_rules! masked_blends {
    ($($name:ident, $vec:ty, $lane:ty, $count:literal, $mask:ty, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(mask: $mask, a: $vec, b: $vec) -> $vec {
            // SAFETY: lane arrays preserve every bit of each input vector.
            let (a, b): ([$lane; $count], [$lane; $count]) = unsafe { (transmute(a), transmute(b)) };
            // SAFETY: all lanes of the result are initialized.
            unsafe { transmute(select_lanes(a, b, mask as u64)) }
        }
    )+};
}

macro_rules! immediate_blends {
    ($($name:ident, $vec:ty, $lane:ty, $count:literal, $bits:literal, $repeat:literal, $feature:literal;)+) => {$(
        #[rustc_legacy_const_generics(2)]
        #[target_feature(enable = $feature)]
        pub fn $name<const MASK: i32>(a: $vec, b: $vec) -> $vec {
            const { assert!(MASK >= 0 && MASK < 1 << $bits); }
            let mut mask = MASK as u64;
            if $repeat {
                mask |= mask << $bits;
            }
            // SAFETY: lane arrays preserve every bit of each input vector.
            let (a, b): ([$lane; $count], [$lane; $count]) = unsafe { (transmute(a), transmute(b)) };
            // SAFETY: all lanes of the result are initialized.
            unsafe { transmute(select_lanes(a, b, mask)) }
        }
    )+};
}

macro_rules! vector_blends {
    ($($name:ident, $vec:ty, $lane:ty, $count:literal, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec, b: $vec, mask: $vec) -> $vec {
            // SAFETY: interpreting the lanes as signed integers preserves all input bits.
            let (mut a, b, mask): ([$lane; $count], [$lane; $count], [$lane; $count]) =
                unsafe { (transmute(a), transmute(b), transmute(mask)) };
            for i in 0..$count {
                if mask[i] < 0 {
                    a[i] = b[i];
                }
            }
            // SAFETY: the result contains one vector's worth of initialized lanes.
            unsafe { transmute(a) }
        }
    )+};
}

macro_rules! horizontal_ops {
    ($($name:ident, $vec:ty, $lane:ty, $count:literal, $combine:path, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec, b: $vec) -> $vec {
            // SAFETY: both vectors have the given full lane representation.
            let (a, b): ([$lane; $count], [$lane; $count]) = unsafe { (transmute(a), transmute(b)) };
            let mut lanes = a;
            let lanes_per_block = 16 / size_of::<$lane>();
            let half_block = lanes_per_block / 2;
            for i in 0..$count {
                let source = if i % lanes_per_block < half_block { &a } else { &b };
                let offset = i / lanes_per_block * lanes_per_block + (i % half_block) * 2;
                lanes[i] = $combine(source[offset], source[offset + 1]);
            }
            // SAFETY: the result matches the vector's complete initialized layout.
            unsafe { transmute(lanes) }
        }
    )+};
}

fn permute<T: Copy + Into<u64>, const N: usize>(
    a: [T; N],
    indices: [T; N],
    b: Option<[T; N]>,
) -> [T; N] {
    let mut lanes = a;
    for i in 0..N {
        let index = indices[i].into() as usize;
        // N is a power of two. The next bit chooses the second input.
        let source = if index & N != 0 { b.as_ref().unwrap_or(&a) } else { &a };
        lanes[i] = source[index & (N - 1)];
    }
    lanes
}

macro_rules! merge_lanes {
    ($lane:ty, $count:literal; $fallback:expr, $permuted:expr, $mask:expr) => {{
        // SAFETY: both inputs have exactly the lane array's size and accept all bits.
        let fallback: [$lane; $count] = unsafe { transmute($fallback) };
        let permuted: [$lane; $count] = unsafe { transmute($permuted) };
        // SAFETY: selection returns an initialized value for every lane.
        unsafe { transmute(select_lanes(fallback, permuted, $mask as u64)) }
    }};
}

macro_rules! permute_one {
    (
        $($vec:ty, $indices:ty, $lane:ty, $count:literal, $mask:ty, $feature:literal;
        $name:ident; [$($merge:ident, $zero:ident)?];)+
    ) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(indices: $indices, a: $vec) -> $vec {
            // SAFETY: the arrays preserve both input vectors' complete lane representations.
            let indices: [$lane; $count] = unsafe { transmute(indices) };
            let a: [$lane; $count] = unsafe { transmute(a) };
            // SAFETY: every output lane comes from the initialized input.
            unsafe { transmute(permute(a, indices, None)) }
        }

        $(
            #[target_feature(enable = $feature)]
            pub fn $merge(source: $vec, mask: $mask, indices: $indices, a: $vec) -> $vec {
                merge_lanes!($lane, $count; source, $name(indices, a), mask)
            }

            #[target_feature(enable = $feature)]
            pub fn $zero(mask: $mask, indices: $indices, a: $vec) -> $vec {
                merge_lanes!($lane, $count; [0 as $lane; $count], $name(indices, a), mask)
            }
        )?
    )+};
}

macro_rules! permute_two {
    (
        $($vec:ty, $indices:ty, $lane:ty, $count:literal, $mask:ty, $feature:literal;
        $name:ident; [$($merge:ident, $merge_indices:ident, $zero:ident)?];)+
    ) => {$(
        #[target_feature(enable = $feature)]
        pub fn $name(a: $vec, indices: $indices, b: $vec) -> $vec {
            // SAFETY: the arrays preserve the three vectors' complete lane representations.
            let indices: [$lane; $count] = unsafe { transmute(indices) };
            let (a, b): ([$lane; $count], [$lane; $count]) = unsafe { (transmute(a), transmute(b)) };
            // SAFETY: every output lane comes from an initialized input.
            unsafe { transmute(permute(a, indices, Some(b))) }
        }

        $(
            #[target_feature(enable = $feature)]
            pub fn $merge(a: $vec, mask: $mask, indices: $indices, b: $vec) -> $vec {
                merge_lanes!($lane, $count; a, $name(a, indices, b), mask)
            }

            #[target_feature(enable = $feature)]
            pub fn $merge_indices(a: $vec, indices: $indices, mask: $mask, b: $vec) -> $vec {
                merge_lanes!($lane, $count; indices, $name(a, indices, b), mask)
            }

            #[target_feature(enable = $feature)]
            pub fn $zero(mask: $mask, a: $vec, indices: $indices, b: $vec) -> $vec {
                merge_lanes!($lane, $count; [0 as $lane; $count], $name(a, indices, b), mask)
            }
        )?
    )+};
}

fn align_lanes<T: Copy, const N: usize>(
    a: [T; N],
    b: [T; N],
    zero: T,
    block_size: usize,
    shift: usize,
) -> [T; N] {
    let mut output = [zero; N];
    for i in 0..N {
        let offset = i % block_size + shift;
        let block = i / block_size * block_size;
        if offset < block_size {
            output[i] = b[block + offset];
        } else if offset < 2 * block_size {
            output[i] = a[block + offset - block_size];
        }
    }
    output
}

macro_rules! align_words {
    ($($name:ident, $vec:ty, $lane:ty, $count:literal, $feature:literal;)+) => {$(
        #[rustc_legacy_const_generics(2)]
        #[target_feature(enable = $feature)]
        pub fn $name<const OFFSET: i32>(a: $vec, b: $vec) -> $vec {
            const { assert!(OFFSET >= 0 && OFFSET < 256); }
            // SAFETY: the two vectors have exactly this many initialized lanes.
            let (a, b): ([$lane; $count], [$lane; $count]) = unsafe { (transmute(a), transmute(b)) };
            let shift = OFFSET as usize % $count;
            // SAFETY: the output lanes cover the vector's entire representation.
            unsafe { transmute(align_lanes(a, b, 0, $count, shift)) }
        }
    )+};
}

#[rustc_legacy_const_generics(2)]
#[target_feature(enable = "avx512bw")]
pub fn _mm512_alignr_epi8<const OFFSET: i32>(a: __m512i, b: __m512i) -> __m512i {
    // Match Rust's handling of negative offsets and offsets beyond two blocks.
    let shift = if OFFSET < 0 { (OFFSET as u32 % 16) as usize } else { OFFSET.min(32) as usize };
    __m512i(align_lanes(a.0, b.0, 0, 16, shift))
}

macro_rules! masked_alignments {
    ($($vec:ty, $lane:ty, $count:literal, $mask:ty, $feature:literal;
        $base:ident, $merge:ident, $zero:ident;)+) => {$(
        #[rustc_legacy_const_generics(4)]
        #[target_feature(enable = $feature)]
        pub fn $merge<const OFFSET: i32>(source: $vec, mask: $mask, a: $vec, b: $vec) -> $vec {
            const { assert!(OFFSET >= 0 && OFFSET < 256); }
            merge_lanes!($lane, $count; source, super::$base::<OFFSET>(a, b), mask)
        }

        #[rustc_legacy_const_generics(3)]
        #[target_feature(enable = $feature)]
        pub fn $zero<const OFFSET: i32>(mask: $mask, a: $vec, b: $vec) -> $vec {
            const { assert!(OFFSET >= 0 && OFFSET < 256); }
            merge_lanes!($lane, $count; [0 as $lane; $count], super::$base::<OFFSET>(a, b), mask)
        }
    )+};
}

unpack! {
    __m128, f32, 4, __mmask8, true;
    _mm_unpackhi_ps, "sse"; _mm_mask_unpackhi_ps, _mm_maskz_unpackhi_ps, "avx512f,avx512vl";
    __m128, f32, 4, __mmask8, false;
    _mm_unpacklo_ps, "sse"; _mm_mask_unpacklo_ps, _mm_maskz_unpacklo_ps, "avx512f,avx512vl";
    __m128d, f64, 2, __mmask8, true;
    _mm_unpackhi_pd, "sse2"; _mm_mask_unpackhi_pd, _mm_maskz_unpackhi_pd, "avx512f,avx512vl";
    __m128d, f64, 2, __mmask8, false;
    _mm_unpacklo_pd, "sse2"; _mm_mask_unpacklo_pd, _mm_maskz_unpacklo_pd, "avx512f,avx512vl";
    __m128i, i16, 8, __mmask8, true;
    _mm_unpackhi_epi16, "sse2"; _mm_mask_unpackhi_epi16, _mm_maskz_unpackhi_epi16, "avx512bw,avx512vl";
    __m128i, i16, 8, __mmask8, false;
    _mm_unpacklo_epi16, "sse2"; _mm_mask_unpacklo_epi16, _mm_maskz_unpacklo_epi16, "avx512bw,avx512vl";
    __m128i, i32, 4, __mmask8, true;
    _mm_unpackhi_epi32, "sse2"; _mm_mask_unpackhi_epi32, _mm_maskz_unpackhi_epi32, "avx512f,avx512vl";
    __m128i, i32, 4, __mmask8, false;
    _mm_unpacklo_epi32, "sse2"; _mm_mask_unpacklo_epi32, _mm_maskz_unpacklo_epi32, "avx512f,avx512vl";
    __m128i, i64, 2, __mmask8, true;
    _mm_unpackhi_epi64, "sse2"; _mm_mask_unpackhi_epi64, _mm_maskz_unpackhi_epi64, "avx512f,avx512vl";
    __m128i, i64, 2, __mmask8, false;
    _mm_unpacklo_epi64, "sse2"; _mm_mask_unpacklo_epi64, _mm_maskz_unpacklo_epi64, "avx512f,avx512vl";
    __m128i, i8, 16, __mmask16, true;
    _mm_unpackhi_epi8, "sse2"; _mm_mask_unpackhi_epi8, _mm_maskz_unpackhi_epi8, "avx512bw,avx512vl";
    __m128i, i8, 16, __mmask16, false;
    _mm_unpacklo_epi8, "sse2"; _mm_mask_unpacklo_epi8, _mm_maskz_unpacklo_epi8, "avx512bw,avx512vl";
    __m256, f32, 8, __mmask8, true;
    _mm256_unpackhi_ps, "avx"; _mm256_mask_unpackhi_ps, _mm256_maskz_unpackhi_ps, "avx512f,avx512vl";
    __m256, f32, 8, __mmask8, false;
    _mm256_unpacklo_ps, "avx"; _mm256_mask_unpacklo_ps, _mm256_maskz_unpacklo_ps, "avx512f,avx512vl";
    __m256d, f64, 4, __mmask8, true;
    _mm256_unpackhi_pd, "avx"; _mm256_mask_unpackhi_pd, _mm256_maskz_unpackhi_pd, "avx512f,avx512vl";
    __m256d, f64, 4, __mmask8, false;
    _mm256_unpacklo_pd, "avx"; _mm256_mask_unpacklo_pd, _mm256_maskz_unpacklo_pd, "avx512f,avx512vl";
    __m256i, i16, 16, __mmask16, true;
    _mm256_unpackhi_epi16, "avx2"; _mm256_mask_unpackhi_epi16, _mm256_maskz_unpackhi_epi16, "avx512bw,avx512vl";
    __m256i, i16, 16, __mmask16, false;
    _mm256_unpacklo_epi16, "avx2"; _mm256_mask_unpacklo_epi16, _mm256_maskz_unpacklo_epi16, "avx512bw,avx512vl";
    __m256i, i32, 8, __mmask8, true;
    _mm256_unpackhi_epi32, "avx2"; _mm256_mask_unpackhi_epi32, _mm256_maskz_unpackhi_epi32, "avx512f,avx512vl";
    __m256i, i32, 8, __mmask8, false;
    _mm256_unpacklo_epi32, "avx2"; _mm256_mask_unpacklo_epi32, _mm256_maskz_unpacklo_epi32, "avx512f,avx512vl";
    __m256i, i64, 4, __mmask8, true;
    _mm256_unpackhi_epi64, "avx2"; _mm256_mask_unpackhi_epi64, _mm256_maskz_unpackhi_epi64, "avx512f,avx512vl";
    __m256i, i64, 4, __mmask8, false;
    _mm256_unpacklo_epi64, "avx2"; _mm256_mask_unpacklo_epi64, _mm256_maskz_unpacklo_epi64, "avx512f,avx512vl";
    __m256i, i8, 32, __mmask32, true;
    _mm256_unpackhi_epi8, "avx2"; _mm256_mask_unpackhi_epi8, _mm256_maskz_unpackhi_epi8, "avx512bw,avx512vl";
    __m256i, i8, 32, __mmask32, false;
    _mm256_unpacklo_epi8, "avx2"; _mm256_mask_unpacklo_epi8, _mm256_maskz_unpacklo_epi8, "avx512bw,avx512vl";
    __m512, f32, 16, __mmask16, true;
    _mm512_unpackhi_ps, "avx512f"; _mm512_mask_unpackhi_ps, _mm512_maskz_unpackhi_ps, "avx512f";
    __m512, f32, 16, __mmask16, false;
    _mm512_unpacklo_ps, "avx512f"; _mm512_mask_unpacklo_ps, _mm512_maskz_unpacklo_ps, "avx512f";
    __m512d, f64, 8, __mmask8, true;
    _mm512_unpackhi_pd, "avx512f"; _mm512_mask_unpackhi_pd, _mm512_maskz_unpackhi_pd, "avx512f";
    __m512d, f64, 8, __mmask8, false;
    _mm512_unpacklo_pd, "avx512f"; _mm512_mask_unpacklo_pd, _mm512_maskz_unpacklo_pd, "avx512f";
    __m512i, i16, 32, __mmask32, true;
    _mm512_unpackhi_epi16, "avx512bw"; _mm512_mask_unpackhi_epi16, _mm512_maskz_unpackhi_epi16, "avx512bw";
    __m512i, i16, 32, __mmask32, false;
    _mm512_unpacklo_epi16, "avx512bw"; _mm512_mask_unpacklo_epi16, _mm512_maskz_unpacklo_epi16, "avx512bw";
    __m512i, i32, 16, __mmask16, true;
    _mm512_unpackhi_epi32, "avx512f"; _mm512_mask_unpackhi_epi32, _mm512_maskz_unpackhi_epi32, "avx512f";
    __m512i, i32, 16, __mmask16, false;
    _mm512_unpacklo_epi32, "avx512f"; _mm512_mask_unpacklo_epi32, _mm512_maskz_unpacklo_epi32, "avx512f";
    __m512i, i64, 8, __mmask8, true;
    _mm512_unpackhi_epi64, "avx512f"; _mm512_mask_unpackhi_epi64, _mm512_maskz_unpackhi_epi64, "avx512f";
    __m512i, i64, 8, __mmask8, false;
    _mm512_unpacklo_epi64, "avx512f"; _mm512_mask_unpacklo_epi64, _mm512_maskz_unpacklo_epi64, "avx512f";
    __m512i, i8, 64, __mmask64, true;
    _mm512_unpackhi_epi8, "avx512bw"; _mm512_mask_unpackhi_epi8, _mm512_maskz_unpackhi_epi8, "avx512bw";
    __m512i, i8, 64, __mmask64, false;
    _mm512_unpacklo_epi8, "avx512bw"; _mm512_mask_unpacklo_epi8, _mm512_maskz_unpacklo_epi8, "avx512bw";
}

masked_blends! {
    _mm256_mask_blend_epi16, __m256i, i16, 16, __mmask16, "avx512bw,avx512vl";
    _mm256_mask_blend_epi32, __m256i, i32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_mask_blend_epi64, __m256i, i64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_mask_blend_epi8, __m256i, i8, 32, __mmask32, "avx512bw,avx512vl";
    _mm256_mask_blend_pd, __m256d, f64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_mask_blend_ph, __m256h, u16, 16, __mmask16, "avx512fp16,avx512vl";
    _mm256_mask_blend_ps, __m256, f32, 8, __mmask8, "avx512f,avx512vl";
    _mm512_mask_blend_epi16, __m512i, i16, 32, __mmask32, "avx512bw";
    _mm512_mask_blend_epi32, __m512i, i32, 16, __mmask16, "avx512f";
    _mm512_mask_blend_epi64, __m512i, i64, 8, __mmask8, "avx512f";
    _mm512_mask_blend_epi8, __m512i, i8, 64, __mmask64, "avx512bw";
    _mm512_mask_blend_pd, __m512d, f64, 8, __mmask8, "avx512f";
    _mm512_mask_blend_ph, __m512h, u16, 32, __mmask32, "avx512fp16";
    _mm512_mask_blend_ps, __m512, f32, 16, __mmask16, "avx512f";
    _mm_mask_blend_epi16, __m128i, i16, 8, __mmask8, "avx512bw,avx512vl";
    _mm_mask_blend_epi32, __m128i, i32, 4, __mmask8, "avx512f,avx512vl";
    _mm_mask_blend_epi64, __m128i, i64, 2, __mmask8, "avx512f,avx512vl";
    _mm_mask_blend_epi8, __m128i, i8, 16, __mmask16, "avx512bw,avx512vl";
    _mm_mask_blend_pd, __m128d, f64, 2, __mmask8, "avx512f,avx512vl";
    _mm_mask_blend_ph, __m128h, u16, 8, __mmask8, "avx512fp16,avx512vl";
    _mm_mask_blend_ps, __m128, f32, 4, __mmask8, "avx512f,avx512vl";
}

immediate_blends! {
    _mm256_blend_epi16, __m256i, i16, 16, 8, true, "avx2";
    _mm256_blend_epi32, __m256i, i32, 8, 8, false, "avx2";
    _mm256_blend_pd, __m256d, f64, 4, 4, false, "avx";
    _mm256_blend_ps, __m256, f32, 8, 8, false, "avx";
    _mm_blend_epi32, __m128i, i32, 4, 4, false, "avx2";
    _mm_blend_pd, __m128d, f64, 2, 2, false, "sse4.1";
    _mm_blend_ps, __m128, f32, 4, 4, false, "sse4.1";
}

vector_blends! {
    _mm256_blendv_epi8, __m256i, i8, 32, "avx2";
    _mm256_blendv_pd, __m256d, i64, 4, "avx";
    _mm256_blendv_ps, __m256, i32, 8, "avx";
    _mm_blendv_epi8, __m128i, i8, 16, "sse4.1";
    _mm_blendv_pd, __m128d, i64, 2, "sse4.1";
    _mm_blendv_ps, __m128, i32, 4, "sse4.1";
}

horizontal_ops! {
    _mm256_hadd_epi16, __m256i, i16, 16, i16::wrapping_add, "avx2";
    _mm256_hadd_epi32, __m256i, i32, 8, i32::wrapping_add, "avx2";
    _mm256_hadd_pd, __m256d, f64, 4, f64::add, "avx";
    _mm256_hadd_ps, __m256, f32, 8, f32::add, "avx";
    _mm256_hadds_epi16, __m256i, i16, 16, i16::saturating_add, "avx2";
    _mm256_hsub_epi16, __m256i, i16, 16, i16::wrapping_sub, "avx2";
    _mm256_hsub_epi32, __m256i, i32, 8, i32::wrapping_sub, "avx2";
    _mm256_hsub_pd, __m256d, f64, 4, f64::sub, "avx";
    _mm256_hsub_ps, __m256, f32, 8, f32::sub, "avx";
    _mm256_hsubs_epi16, __m256i, i16, 16, i16::saturating_sub, "avx2";
    _mm_hadd_epi16, __m128i, i16, 8, i16::wrapping_add, "ssse3";
    _mm_hadd_epi32, __m128i, i32, 4, i32::wrapping_add, "ssse3";
    _mm_hadd_pd, __m128d, f64, 2, f64::add, "sse3";
    _mm_hadd_ps, __m128, f32, 4, f32::add, "sse3";
    _mm_hadds_epi16, __m128i, i16, 8, i16::saturating_add, "ssse3";
    _mm_hsub_epi16, __m128i, i16, 8, i16::wrapping_sub, "ssse3";
    _mm_hsub_epi32, __m128i, i32, 4, i32::wrapping_sub, "ssse3";
    _mm_hsub_pd, __m128d, f64, 2, f64::sub, "sse3";
    _mm_hsub_ps, __m128, f32, 4, f32::sub, "sse3";
    _mm_hsubs_epi16, __m128i, i16, 8, i16::saturating_sub, "ssse3";
}

permute_one! {
    __m128h, __m128i, u16, 8, __mmask8, "avx512fp16,avx512vl";
    _mm_permutexvar_ph; [];
    __m128i, __m128i, u16, 8, __mmask8, "avx512bw,avx512vl";
    _mm_permutexvar_epi16; [_mm_mask_permutexvar_epi16, _mm_maskz_permutexvar_epi16];
    __m128i, __m128i, u8, 16, __mmask16, "avx512vbmi,avx512vl";
    _mm_permutexvar_epi8; [_mm_mask_permutexvar_epi8, _mm_maskz_permutexvar_epi8];
    __m256, __m256i, u32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_permutexvar_ps; [_mm256_mask_permutexvar_ps, _mm256_maskz_permutexvar_ps];
    __m256d, __m256i, u64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_permutexvar_pd; [_mm256_mask_permutexvar_pd, _mm256_maskz_permutexvar_pd];
    __m256h, __m256i, u16, 16, __mmask16, "avx512fp16,avx512vl";
    _mm256_permutexvar_ph; [];
    __m256i, __m256i, u16, 16, __mmask16, "avx512bw,avx512vl";
    _mm256_permutexvar_epi16; [_mm256_mask_permutexvar_epi16, _mm256_maskz_permutexvar_epi16];
    __m256i, __m256i, u32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_permutexvar_epi32; [_mm256_mask_permutexvar_epi32, _mm256_maskz_permutexvar_epi32];
    __m256i, __m256i, u64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_permutexvar_epi64; [_mm256_mask_permutexvar_epi64, _mm256_maskz_permutexvar_epi64];
    __m256i, __m256i, u8, 32, __mmask32, "avx512vbmi,avx512vl";
    _mm256_permutexvar_epi8; [_mm256_mask_permutexvar_epi8, _mm256_maskz_permutexvar_epi8];
    __m512, __m512i, u32, 16, __mmask16, "avx512f";
    _mm512_permutexvar_ps; [_mm512_mask_permutexvar_ps, _mm512_maskz_permutexvar_ps];
    __m512d, __m512i, u64, 8, __mmask8, "avx512f";
    _mm512_permutexvar_pd; [_mm512_mask_permutexvar_pd, _mm512_maskz_permutexvar_pd];
    __m512h, __m512i, u16, 32, __mmask32, "avx512fp16";
    _mm512_permutexvar_ph; [];
    __m512i, __m512i, u16, 32, __mmask32, "avx512bw";
    _mm512_permutexvar_epi16; [_mm512_mask_permutexvar_epi16, _mm512_maskz_permutexvar_epi16];
    __m512i, __m512i, u32, 16, __mmask16, "avx512f";
    _mm512_permutexvar_epi32; [_mm512_mask_permutexvar_epi32, _mm512_maskz_permutexvar_epi32];
    __m512i, __m512i, u64, 8, __mmask8, "avx512f";
    _mm512_permutexvar_epi64; [_mm512_mask_permutexvar_epi64, _mm512_maskz_permutexvar_epi64];
    __m512i, __m512i, u8, 64, __mmask64, "avx512vbmi";
    _mm512_permutexvar_epi8; [_mm512_mask_permutexvar_epi8, _mm512_maskz_permutexvar_epi8];
}

permute_two! {
    __m128, __m128i, u32, 4, __mmask8, "avx512f,avx512vl";
    _mm_permutex2var_ps; [_mm_mask_permutex2var_ps, _mm_mask2_permutex2var_ps, _mm_maskz_permutex2var_ps];
    __m128d, __m128i, u64, 2, __mmask8, "avx512f,avx512vl";
    _mm_permutex2var_pd; [_mm_mask_permutex2var_pd, _mm_mask2_permutex2var_pd, _mm_maskz_permutex2var_pd];
    __m128h, __m128i, u16, 8, __mmask8, "avx512fp16,avx512vl";
    _mm_permutex2var_ph; [];
    __m128i, __m128i, u16, 8, __mmask8, "avx512bw,avx512vl";
    _mm_permutex2var_epi16; [_mm_mask_permutex2var_epi16, _mm_mask2_permutex2var_epi16, _mm_maskz_permutex2var_epi16];
    __m128i, __m128i, u32, 4, __mmask8, "avx512f,avx512vl";
    _mm_permutex2var_epi32; [_mm_mask_permutex2var_epi32, _mm_mask2_permutex2var_epi32, _mm_maskz_permutex2var_epi32];
    __m128i, __m128i, u64, 2, __mmask8, "avx512f,avx512vl";
    _mm_permutex2var_epi64; [_mm_mask_permutex2var_epi64, _mm_mask2_permutex2var_epi64, _mm_maskz_permutex2var_epi64];
    __m128i, __m128i, u8, 16, __mmask16, "avx512vbmi,avx512vl";
    _mm_permutex2var_epi8; [_mm_mask_permutex2var_epi8, _mm_mask2_permutex2var_epi8, _mm_maskz_permutex2var_epi8];
    __m256, __m256i, u32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_permutex2var_ps; [_mm256_mask_permutex2var_ps, _mm256_mask2_permutex2var_ps, _mm256_maskz_permutex2var_ps];
    __m256d, __m256i, u64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_permutex2var_pd; [_mm256_mask_permutex2var_pd, _mm256_mask2_permutex2var_pd, _mm256_maskz_permutex2var_pd];
    __m256h, __m256i, u16, 16, __mmask16, "avx512fp16,avx512vl";
    _mm256_permutex2var_ph; [];
    __m256i, __m256i, u16, 16, __mmask16, "avx512bw,avx512vl";
    _mm256_permutex2var_epi16; [_mm256_mask_permutex2var_epi16, _mm256_mask2_permutex2var_epi16, _mm256_maskz_permutex2var_epi16];
    __m256i, __m256i, u32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_permutex2var_epi32; [_mm256_mask_permutex2var_epi32, _mm256_mask2_permutex2var_epi32, _mm256_maskz_permutex2var_epi32];
    __m256i, __m256i, u64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_permutex2var_epi64; [_mm256_mask_permutex2var_epi64, _mm256_mask2_permutex2var_epi64, _mm256_maskz_permutex2var_epi64];
    __m256i, __m256i, u8, 32, __mmask32, "avx512vbmi,avx512vl";
    _mm256_permutex2var_epi8; [_mm256_mask_permutex2var_epi8, _mm256_mask2_permutex2var_epi8, _mm256_maskz_permutex2var_epi8];
    __m512, __m512i, u32, 16, __mmask16, "avx512f";
    _mm512_permutex2var_ps; [_mm512_mask_permutex2var_ps, _mm512_mask2_permutex2var_ps, _mm512_maskz_permutex2var_ps];
    __m512d, __m512i, u64, 8, __mmask8, "avx512f";
    _mm512_permutex2var_pd; [_mm512_mask_permutex2var_pd, _mm512_mask2_permutex2var_pd, _mm512_maskz_permutex2var_pd];
    __m512h, __m512i, u16, 32, __mmask32, "avx512fp16";
    _mm512_permutex2var_ph; [];
    __m512i, __m512i, u16, 32, __mmask32, "avx512bw";
    _mm512_permutex2var_epi16; [_mm512_mask_permutex2var_epi16, _mm512_mask2_permutex2var_epi16, _mm512_maskz_permutex2var_epi16];
    __m512i, __m512i, u32, 16, __mmask16, "avx512f";
    _mm512_permutex2var_epi32; [_mm512_mask_permutex2var_epi32, _mm512_mask2_permutex2var_epi32, _mm512_maskz_permutex2var_epi32];
    __m512i, __m512i, u64, 8, __mmask8, "avx512f";
    _mm512_permutex2var_epi64; [_mm512_mask_permutex2var_epi64, _mm512_mask2_permutex2var_epi64, _mm512_maskz_permutex2var_epi64];
    __m512i, __m512i, u8, 64, __mmask64, "avx512vbmi";
    _mm512_permutex2var_epi8; [_mm512_mask_permutex2var_epi8, _mm512_mask2_permutex2var_epi8, _mm512_maskz_permutex2var_epi8];
}

align_words! {
    _mm_alignr_epi32, __m128i, i32, 4, "avx512f,avx512vl";
    _mm_alignr_epi64, __m128i, i64, 2, "avx512f,avx512vl";
    _mm256_alignr_epi32, __m256i, i32, 8, "avx512f,avx512vl";
    _mm256_alignr_epi64, __m256i, i64, 4, "avx512f,avx512vl";
    _mm512_alignr_epi32, __m512i, i32, 16, "avx512f";
    _mm512_alignr_epi64, __m512i, i64, 8, "avx512f";
}

masked_alignments! {
    __m128i, i8, 16, __mmask16, "avx512bw,avx512vl";
    _mm_alignr_epi8, _mm_mask_alignr_epi8, _mm_maskz_alignr_epi8;
    __m128i, i32, 4, __mmask8, "avx512f,avx512vl";
    _mm_alignr_epi32, _mm_mask_alignr_epi32, _mm_maskz_alignr_epi32;
    __m128i, i64, 2, __mmask8, "avx512f,avx512vl";
    _mm_alignr_epi64, _mm_mask_alignr_epi64, _mm_maskz_alignr_epi64;
    __m256i, i8, 32, __mmask32, "avx512bw,avx512vl";
    _mm256_alignr_epi8, _mm256_mask_alignr_epi8, _mm256_maskz_alignr_epi8;
    __m256i, i32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_alignr_epi32, _mm256_mask_alignr_epi32, _mm256_maskz_alignr_epi32;
    __m256i, i64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_alignr_epi64, _mm256_mask_alignr_epi64, _mm256_maskz_alignr_epi64;
    __m512i, i8, 64, __mmask64, "avx512bw";
    _mm512_alignr_epi8, _mm512_mask_alignr_epi8, _mm512_maskz_alignr_epi8;
    __m512i, i32, 16, __mmask16, "avx512f";
    _mm512_alignr_epi32, _mm512_mask_alignr_epi32, _mm512_maskz_alignr_epi32;
    __m512i, i64, 8, __mmask8, "avx512f";
    _mm512_alignr_epi64, _mm512_mask_alignr_epi64, _mm512_maskz_alignr_epi64;
}
