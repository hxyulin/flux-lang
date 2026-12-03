//! Gathers and scatters through signed, scaled byte offsets.
use super::{__m128, __m128d, __m128i, __m256, __m256d, __m256i, __m512, __m512d, __m512i, __mmask8, __mmask16};
use crate::mem::transmute;

use super::casts::_mm512_castsi512_si256;

macro_rules! index_low_half {
    ($($vec:ty, $lane:ty;
        $low_gather:ident, $gather:ident, $low_mask_gather:ident, $mask_gather:ident;
        $low_scatter:ident, $scatter:ident, $low_mask_scatter:ident, $mask_scatter:ident;)+) => {$(
        /// Gathers from the signed 32-bit offsets in the lower half of `offsets`.
        ///
        /// # Safety
        /// AVX-512F must be available and every gathered address must be readable.
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(2)]
        pub unsafe fn $low_gather<const SCALE: i32>(offsets: __m512i, base: *const $lane) -> $vec {
            // SAFETY: the caller supplies the readable addresses.
            unsafe { $gather::<SCALE>(_mm512_castsi512_si256(offsets), base) }
        }

        /// Gathers selected lanes using the lower half of `offsets`.
        ///
        /// # Safety
        /// AVX-512F must be available and each selected address must be readable.
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4)]
        pub unsafe fn $low_mask_gather<const SCALE: i32>(
            source: $vec, mask: __mmask8, offsets: __m512i, base: *const $lane,
        ) -> $vec {
            // SAFETY: the caller supplies the readable addresses for the active mask lanes.
            unsafe { $mask_gather::<SCALE>(source, mask, _mm512_castsi512_si256(offsets), base) }
        }

        /// Scatters to the signed 32-bit offsets in the lower half of `offsets`.
        ///
        /// # Safety
        /// AVX-512F must be available and every scattered address must be writable.
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(3)]
        pub unsafe fn $low_scatter<const SCALE: i32>(base: *mut $lane, offsets: __m512i, a: $vec) {
            // SAFETY: the caller supplies the writable addresses.
            unsafe { $scatter::<SCALE>(base, _mm512_castsi512_si256(offsets), a) }
        }

        /// Scatters selected lanes using the lower half of `offsets`.
        ///
        /// # Safety
        /// AVX-512F must be available and each selected address must be writable.
        #[target_feature(enable = "avx512f")]
        #[rustc_legacy_const_generics(4)]
        pub unsafe fn $low_mask_scatter<const SCALE: i32>(base: *mut $lane, mask: __mmask8, offsets: __m512i, a: $vec) {
            // SAFETY: the caller supplies the writable addresses for the active mask lanes.
            unsafe { $mask_scatter::<SCALE>(base, mask, _mm512_castsi512_si256(offsets), a) }
        }
    )+};
}

index_low_half! {
    __m512i, i64;
    _mm512_i32logather_epi64, _mm512_i32gather_epi64, _mm512_mask_i32logather_epi64, _mm512_mask_i32gather_epi64;
    _mm512_i32loscatter_epi64, _mm512_i32scatter_epi64, _mm512_mask_i32loscatter_epi64, _mm512_mask_i32scatter_epi64;
    __m512d, f64;
    _mm512_i32logather_pd, _mm512_i32gather_pd, _mm512_mask_i32logather_pd, _mm512_mask_i32gather_pd;
    _mm512_i32loscatter_pd, _mm512_i32scatter_pd, _mm512_mask_i32loscatter_pd, _mm512_mask_i32scatter_pd;
}

unsafe fn gather_lanes<T: Copy, I: Copy + Into<i64>, const N: usize, const M: usize>(
    base: *const T,
    offsets: [I; M],
    fallback: [T; N],
    zero: T,
    mask: u64,
    scale: isize,
) -> [T; N] {
    let mut lanes = [zero; N];
    for i in 0..N.min(M) {
        lanes[i] = if (mask >> i) & 1 != 0 {
            let offset: i64 = offsets[i].into();
            let offset = (offset as isize).wrapping_mul(scale);
            let address = base.cast::<u8>().wrapping_offset(offset).cast::<T>();
            // SAFETY: the caller ensures this selected lane's address is readable.
            unsafe { address.read_unaligned() }
        } else {
            fallback[i]
        };
    }
    lanes
}

unsafe fn scatter_lanes<T: Copy, I: Copy + Into<i64>, const N: usize, const M: usize>(
    base: *mut T,
    offsets: [I; M],
    values: [T; N],
    mask: u64,
    scale: isize,
) {
    for i in 0..N.min(M) {
        if (mask >> i) & 1 != 0 {
            let offset: i64 = offsets[i].into();
            let offset = (offset as isize).wrapping_mul(scale);
            let address = base.cast::<u8>().wrapping_offset(offset).cast::<T>();
            // SAFETY: the caller ensures this selected lane's address is writable.
            unsafe { address.write_unaligned(values[i]) };
        }
    }
}

macro_rules! gather_result {
    ($lane:ty, $count:literal, $index:ty, $index_count:literal;
        $base:expr, $offsets:expr, $fallback:expr, $mask:expr; $scale:ident) => {{
        const { assert!(matches!($scale, 1 | 2 | 4 | 8)); }
        // SAFETY: each index vector has exactly this many initialized integer lanes.
        let offsets: [$index; $index_count] = unsafe { transmute($offsets) };
        let fallback: [$lane; $count] = $fallback;
        // SAFETY: the caller supplies readable addresses for all selected lanes.
        let result = unsafe { gather_lanes($base, offsets, fallback, 0 as $lane, $mask, $scale as isize) };
        // SAFETY: result fills the entire vector, including any unused upper lanes.
        unsafe { transmute(result) }
    }};
}

macro_rules! avx2_gathers {
    ($($vec:ty, $lane:ty, $count:literal, $mask_lane:ty;
        $index_vec:ty, $index:ty, $index_count:literal; $plain:ident, $masked:ident;)+) => {$(
        /// Loads lanes at signed offsets from `base`, scaled in bytes.
        ///
        /// # Safety
        /// AVX2 must be available and each gathered lane must be readable.
        #[target_feature(enable = "avx2")]
        #[rustc_legacy_const_generics(2)]
        pub unsafe fn $plain<const SCALE: i32>(base: *const $lane, offsets: $index_vec) -> $vec {
            gather_result!($lane, $count, $index, $index_count;
                base, offsets, [0 as $lane; $count], u64::MAX; SCALE)
        }

        /// Loads lanes whose corresponding mask lane has its sign bit set.
        ///
        /// # Safety
        /// AVX2 must be available and each selected lane must be readable.
        #[target_feature(enable = "avx2")]
        #[rustc_legacy_const_generics(4)]
        pub unsafe fn $masked<const SCALE: i32>(
            source: $vec, base: *const $lane, offsets: $index_vec, mask: $vec,
        ) -> $vec {
            // SAFETY: the signed mask lanes preserve every input bit.
            let mask: [$mask_lane; $count] = unsafe { transmute(mask) };
            let mut selected = 0u64;
            for i in 0..$count {
                selected |= ((mask[i] < 0) as u64) << i;
            }
            // SAFETY: source and the fallback array have identical bytes.
            let fallback = unsafe { transmute(source) };
            gather_result!($lane, $count, $index, $index_count;
                base, offsets, fallback, selected; SCALE)
        }
    )+};
}

macro_rules! avx512_gathers {
    ($($vec:ty, $lane:ty, $count:literal, $mask:ty;
        $index_vec:ty, $index:ty, $index_count:literal, $feature:literal;
        [$($plain:ident)?], $masked:ident;)+) => {$(
        $(
            /// Loads lanes at signed offsets from `base`, scaled in bytes.
            ///
            /// # Safety
            /// The target features must be available and each gathered lane must be readable.
            #[target_feature(enable = $feature)]
            #[rustc_legacy_const_generics(2)]
            pub unsafe fn $plain<const SCALE: i32>(offsets: $index_vec, base: *const $lane) -> $vec {
                gather_result!($lane, $count, $index, $index_count;
                    base, offsets, [0 as $lane; $count], u64::MAX; SCALE)
            }
        )?

        /// Loads selected lanes at signed offsets from `base`, scaled in bytes.
        ///
        /// # Safety
        /// The target features must be available and each selected lane must be readable.
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(4)]
        pub unsafe fn $masked<const SCALE: i32>(
            source: $vec, mask: $mask, offsets: $index_vec, base: *const $lane,
        ) -> $vec {
            // SAFETY: source and the fallback array have identical bytes.
            let fallback = unsafe { transmute(source) };
            gather_result!($lane, $count, $index, $index_count;
                base, offsets, fallback, mask as u64; SCALE)
        }
    )+};
}

macro_rules! scatters {
    ($($vec:ty, $lane:ty, $count:literal, $mask:ty;
        $index_vec:ty, $index:ty, $index_count:literal, $feature:literal;
        $plain:ident, $masked:ident;)+) => {$(
        /// Stores lanes at signed offsets from `base`, scaled in bytes.
        ///
        /// # Safety
        /// The target features must be available and each destination must be writable.
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(3)]
        pub unsafe fn $plain<const SCALE: i32>(base: *mut $lane, offsets: $index_vec, value: $vec) {
            // SAFETY: every lane satisfies the masked form's write requirements.
            unsafe { $masked::<SCALE>(base, !0, offsets, value) };
        }

        /// Stores selected lanes at signed offsets from `base`, scaled in bytes.
        ///
        /// # Safety
        /// The target features must be available and each selected destination must be writable.
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(4)]
        pub unsafe fn $masked<const SCALE: i32>(base: *mut $lane, mask: $mask, offsets: $index_vec, value: $vec) {
            const { assert!(matches!(SCALE, 1 | 2 | 4 | 8)); }
            // SAFETY: the arrays cover the complete input vectors.
            let offsets: [$index; $index_count] = unsafe { transmute(offsets) };
            let values: [$lane; $count] = unsafe { transmute(value) };
            // SAFETY: each selected destination is writable according to the caller.
            unsafe { scatter_lanes(base, offsets, values, mask as u64, SCALE as isize) };
        }
    )+};
}

avx2_gathers! {
    __m128, f32, 4, i32; __m128i, i32, 4;
    _mm_i32gather_ps, _mm_mask_i32gather_ps;
    __m128, f32, 4, i32; __m128i, i64, 2;
    _mm_i64gather_ps, _mm_mask_i64gather_ps;
    __m128d, f64, 2, i64; __m128i, i32, 4;
    _mm_i32gather_pd, _mm_mask_i32gather_pd;
    __m128d, f64, 2, i64; __m128i, i64, 2;
    _mm_i64gather_pd, _mm_mask_i64gather_pd;
    __m128i, i32, 4, i32; __m128i, i32, 4;
    _mm_i32gather_epi32, _mm_mask_i32gather_epi32;
    __m128i, i32, 4, i32; __m128i, i64, 2;
    _mm_i64gather_epi32, _mm_mask_i64gather_epi32;
    __m128i, i64, 2, i64; __m128i, i32, 4;
    _mm_i32gather_epi64, _mm_mask_i32gather_epi64;
    __m128i, i64, 2, i64; __m128i, i64, 2;
    _mm_i64gather_epi64, _mm_mask_i64gather_epi64;
    __m128, f32, 4, i32; __m256i, i64, 4;
    _mm256_i64gather_ps, _mm256_mask_i64gather_ps;
    __m128i, i32, 4, i32; __m256i, i64, 4;
    _mm256_i64gather_epi32, _mm256_mask_i64gather_epi32;
    __m256, f32, 8, i32; __m256i, i32, 8;
    _mm256_i32gather_ps, _mm256_mask_i32gather_ps;
    __m256d, f64, 4, i64; __m128i, i32, 4;
    _mm256_i32gather_pd, _mm256_mask_i32gather_pd;
    __m256d, f64, 4, i64; __m256i, i64, 4;
    _mm256_i64gather_pd, _mm256_mask_i64gather_pd;
    __m256i, i32, 8, i32; __m256i, i32, 8;
    _mm256_i32gather_epi32, _mm256_mask_i32gather_epi32;
    __m256i, i64, 4, i64; __m128i, i32, 4;
    _mm256_i32gather_epi64, _mm256_mask_i32gather_epi64;
    __m256i, i64, 4, i64; __m256i, i64, 4;
    _mm256_i64gather_epi64, _mm256_mask_i64gather_epi64;
}

avx512_gathers! {
    __m128, f32, 4, __mmask8; __m128i, i32, 4, "avx512f,avx512vl";
    [], _mm_mmask_i32gather_ps;
    __m128, f32, 4, __mmask8; __m128i, i64, 2, "avx512f,avx512vl";
    [], _mm_mmask_i64gather_ps;
    __m128d, f64, 2, __mmask8; __m128i, i32, 4, "avx512f,avx512vl";
    [], _mm_mmask_i32gather_pd;
    __m128d, f64, 2, __mmask8; __m128i, i64, 2, "avx512f,avx512vl";
    [], _mm_mmask_i64gather_pd;
    __m128i, i32, 4, __mmask8; __m128i, i32, 4, "avx512f,avx512vl";
    [], _mm_mmask_i32gather_epi32;
    __m128i, i32, 4, __mmask8; __m128i, i64, 2, "avx512f,avx512vl";
    [], _mm_mmask_i64gather_epi32;
    __m128i, i64, 2, __mmask8; __m128i, i32, 4, "avx512f,avx512vl";
    [], _mm_mmask_i32gather_epi64;
    __m128i, i64, 2, __mmask8; __m128i, i64, 2, "avx512f,avx512vl";
    [], _mm_mmask_i64gather_epi64;
    __m128, f32, 4, __mmask8; __m256i, i64, 4, "avx512f,avx512vl";
    [], _mm256_mmask_i64gather_ps;
    __m128i, i32, 4, __mmask8; __m256i, i64, 4, "avx512f,avx512vl";
    [], _mm256_mmask_i64gather_epi32;
    __m256, f32, 8, __mmask8; __m256i, i32, 8, "avx512f,avx512vl";
    [], _mm256_mmask_i32gather_ps;
    __m256d, f64, 4, __mmask8; __m128i, i32, 4, "avx512f,avx512vl";
    [], _mm256_mmask_i32gather_pd;
    __m256d, f64, 4, __mmask8; __m256i, i64, 4, "avx512f,avx512vl";
    [], _mm256_mmask_i64gather_pd;
    __m256i, i32, 8, __mmask8; __m256i, i32, 8, "avx512f,avx512vl";
    [], _mm256_mmask_i32gather_epi32;
    __m256i, i64, 4, __mmask8; __m128i, i32, 4, "avx512f,avx512vl";
    [], _mm256_mmask_i32gather_epi64;
    __m256i, i64, 4, __mmask8; __m256i, i64, 4, "avx512f,avx512vl";
    [], _mm256_mmask_i64gather_epi64;
    __m256, f32, 8, __mmask8; __m512i, i64, 8, "avx512f";
    [_mm512_i64gather_ps], _mm512_mask_i64gather_ps;
    __m256i, i32, 8, __mmask8; __m512i, i64, 8, "avx512f";
    [_mm512_i64gather_epi32], _mm512_mask_i64gather_epi32;
    __m512, f32, 16, __mmask16; __m512i, i32, 16, "avx512f";
    [_mm512_i32gather_ps], _mm512_mask_i32gather_ps;
    __m512d, f64, 8, __mmask8; __m256i, i32, 8, "avx512f";
    [_mm512_i32gather_pd], _mm512_mask_i32gather_pd;
    __m512d, f64, 8, __mmask8; __m512i, i64, 8, "avx512f";
    [_mm512_i64gather_pd], _mm512_mask_i64gather_pd;
    __m512i, i32, 16, __mmask16; __m512i, i32, 16, "avx512f";
    [_mm512_i32gather_epi32], _mm512_mask_i32gather_epi32;
    __m512i, i64, 8, __mmask8; __m256i, i32, 8, "avx512f";
    [_mm512_i32gather_epi64], _mm512_mask_i32gather_epi64;
    __m512i, i64, 8, __mmask8; __m512i, i64, 8, "avx512f";
    [_mm512_i64gather_epi64], _mm512_mask_i64gather_epi64;
}

scatters! {
    __m128, f32, 4, __mmask8; __m128i, i32, 4, "avx512f,avx512vl";
    _mm_i32scatter_ps, _mm_mask_i32scatter_ps;
    __m128, f32, 4, __mmask8; __m128i, i64, 2, "avx512f,avx512vl";
    _mm_i64scatter_ps, _mm_mask_i64scatter_ps;
    __m128d, f64, 2, __mmask8; __m128i, i32, 4, "avx512f,avx512vl";
    _mm_i32scatter_pd, _mm_mask_i32scatter_pd;
    __m128d, f64, 2, __mmask8; __m128i, i64, 2, "avx512f,avx512vl";
    _mm_i64scatter_pd, _mm_mask_i64scatter_pd;
    __m128i, i32, 4, __mmask8; __m128i, i32, 4, "avx512f,avx512vl";
    _mm_i32scatter_epi32, _mm_mask_i32scatter_epi32;
    __m128i, i32, 4, __mmask8; __m128i, i64, 2, "avx512f,avx512vl";
    _mm_i64scatter_epi32, _mm_mask_i64scatter_epi32;
    __m128i, i64, 2, __mmask8; __m128i, i32, 4, "avx512f,avx512vl";
    _mm_i32scatter_epi64, _mm_mask_i32scatter_epi64;
    __m128i, i64, 2, __mmask8; __m128i, i64, 2, "avx512f,avx512vl";
    _mm_i64scatter_epi64, _mm_mask_i64scatter_epi64;
    __m128, f32, 4, __mmask8; __m256i, i64, 4, "avx512f,avx512vl";
    _mm256_i64scatter_ps, _mm256_mask_i64scatter_ps;
    __m128i, i32, 4, __mmask8; __m256i, i64, 4, "avx512f,avx512vl";
    _mm256_i64scatter_epi32, _mm256_mask_i64scatter_epi32;
    __m256, f32, 8, __mmask8; __m256i, i32, 8, "avx512f,avx512vl";
    _mm256_i32scatter_ps, _mm256_mask_i32scatter_ps;
    __m256d, f64, 4, __mmask8; __m128i, i32, 4, "avx512f,avx512vl";
    _mm256_i32scatter_pd, _mm256_mask_i32scatter_pd;
    __m256d, f64, 4, __mmask8; __m256i, i64, 4, "avx512f,avx512vl";
    _mm256_i64scatter_pd, _mm256_mask_i64scatter_pd;
    __m256i, i32, 8, __mmask8; __m256i, i32, 8, "avx512f,avx512vl";
    _mm256_i32scatter_epi32, _mm256_mask_i32scatter_epi32;
    __m256i, i64, 4, __mmask8; __m128i, i32, 4, "avx512f,avx512vl";
    _mm256_i32scatter_epi64, _mm256_mask_i32scatter_epi64;
    __m256i, i64, 4, __mmask8; __m256i, i64, 4, "avx512f,avx512vl";
    _mm256_i64scatter_epi64, _mm256_mask_i64scatter_epi64;
    __m256, f32, 8, __mmask8; __m512i, i64, 8, "avx512f";
    _mm512_i64scatter_ps, _mm512_mask_i64scatter_ps;
    __m256i, i32, 8, __mmask8; __m512i, i64, 8, "avx512f";
    _mm512_i64scatter_epi32, _mm512_mask_i64scatter_epi32;
    __m512, f32, 16, __mmask16; __m512i, i32, 16, "avx512f";
    _mm512_i32scatter_ps, _mm512_mask_i32scatter_ps;
    __m512d, f64, 8, __mmask8; __m256i, i32, 8, "avx512f";
    _mm512_i32scatter_pd, _mm512_mask_i32scatter_pd;
    __m512d, f64, 8, __mmask8; __m512i, i64, 8, "avx512f";
    _mm512_i64scatter_pd, _mm512_mask_i64scatter_pd;
    __m512i, i32, 16, __mmask16; __m512i, i32, 16, "avx512f";
    _mm512_i32scatter_epi32, _mm512_mask_i32scatter_epi32;
    __m512i, i64, 8, __mmask8; __m256i, i32, 8, "avx512f";
    _mm512_i32scatter_epi64, _mm512_mask_i32scatter_epi64;
    __m512i, i64, 8, __mmask8; __m512i, i64, 8, "avx512f";
    _mm512_i64scatter_epi64, _mm512_mask_i64scatter_epi64;
}
