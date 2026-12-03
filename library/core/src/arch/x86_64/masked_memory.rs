//! Masked copies of lanes between vectors and memory.
use super::{
    __m128, __m128d, __m128i, __m256, __m256d, __m256i, __m512, __m512d, __m512i, __mmask8,
    __mmask16, __mmask32, __mmask64,
};
use super::rearrange::select_lanes;
use crate::mem::transmute;
use crate::ptr;

macro_rules! masked_copies {
    (
        $vec:ident, $lane:ty, $count:literal, $mask:ty, $feature:literal;
        $mov:ident, $movz:ident;
        $loadu:ident, $loaduz:ident, $storeu:ident;
        [$($load:ident, $loadz:ident, $store:ident)?]
    ) => {
        #[target_feature(enable = $feature)]
        pub fn $mov(source: $vec, mask: $mask, value: $vec) -> $vec {
            // SAFETY: the vectors and lane arrays have equal size and identical lane bytes.
            let (lanes, value): ([$lane; $count], [$lane; $count]) =
                unsafe { (transmute(source), transmute(value)) };
            // SAFETY: the array holds every byte of an initialized vector.
            unsafe { transmute(select_lanes(lanes, value, mask as u64)) }
        }

        #[target_feature(enable = $feature)]
        pub fn $movz(mask: $mask, value: $vec) -> $vec {
            // SAFETY: all-zero bits are valid for every packed integer and float lane.
            $mov(unsafe { transmute([0 as $lane; $count]) }, mask, value)
        }

        $(
        /// Loads selected lanes from a vector-aligned address.
        ///
        /// # Safety
        /// The target features must be available and each selected lane must be readable.
        #[target_feature(enable = $feature)]
        pub unsafe fn $load(source: $vec, mask: $mask, address: *const $lane) -> $vec {
            // SAFETY: all selected lanes satisfy the read requirements.
            unsafe { $loadu(source, mask, address) }
        }

        /// Loads selected lanes from a vector-aligned address and zeroes the rest.
        ///
        /// # Safety
        /// The target features must be available and each selected lane must be readable.
        #[target_feature(enable = $feature)]
        pub unsafe fn $loadz(mask: $mask, address: *const $lane) -> $vec {
            // SAFETY: the aligned address and all selected lanes meet the load requirements.
            unsafe { $loaduz(mask, address) }
        }

        /// Writes selected lanes to a vector-aligned address.
        ///
        /// # Safety
        /// The target features must be available and each selected lane must be writable.
        #[target_feature(enable = $feature)]
        pub unsafe fn $store(address: *mut $lane, mask: $mask, value: $vec) {
            // SAFETY: all selected lanes satisfy the write requirements.
            unsafe { $storeu(address, mask, value) };
        }
        )?

        /// Loads selected lanes from an address with any alignment.
        ///
        /// # Safety
        /// The target features must be available and each selected lane must be readable.
        #[target_feature(enable = $feature)]
        pub unsafe fn $loadu(source: $vec, mask: $mask, address: *const $lane) -> $vec {
            // SAFETY: the lane array preserves all the source bytes.
            let mut lanes: [$lane; $count] = unsafe { transmute(source) };
            for i in 0..$count {
                if (mask >> i) & 1 != 0 {
                    // SAFETY: only addresses of selected lanes are read.
                    lanes[i] = unsafe { address.wrapping_add(i).read_unaligned() };
                }
            }
            // SAFETY: the array contains every byte of an initialized vector.
            unsafe { transmute(lanes) }
        }

        /// Loads selected lanes from an address with any alignment and zeroes the rest.
        ///
        /// # Safety
        /// The target features must be available and each selected lane must be readable.
        #[target_feature(enable = $feature)]
        pub unsafe fn $loaduz(mask: $mask, address: *const $lane) -> $vec {
            // SAFETY: the lane array initializes the complete vector, and all selected lanes are readable.
            unsafe { $loadu(transmute([0 as $lane; $count]), mask, address) }
        }

        /// Writes selected lanes to an address with any alignment.
        ///
        /// # Safety
        /// The target features must be available and each selected lane must be writable.
        #[target_feature(enable = $feature)]
        pub unsafe fn $storeu(address: *mut $lane, mask: $mask, value: $vec) {
            // SAFETY: the lane array preserves all the vector bytes.
            let lanes: [$lane; $count] = unsafe { transmute(value) };
            for i in 0..$count {
                if (mask >> i) & 1 != 0 {
                    // SAFETY: only addresses of selected lanes are written.
                    unsafe { address.wrapping_add(i).write_unaligned(lanes[i]) };
                }
            }
        }
    };
}

masked_copies! {
    __m128, f32, 4, __mmask8, "avx512f,avx512vl";
    _mm_mask_mov_ps, _mm_maskz_mov_ps;
    _mm_mask_loadu_ps, _mm_maskz_loadu_ps, _mm_mask_storeu_ps;
    [_mm_mask_load_ps, _mm_maskz_load_ps, _mm_mask_store_ps]
}
masked_copies! {
    __m128d, f64, 2, __mmask8, "avx512f,avx512vl";
    _mm_mask_mov_pd, _mm_maskz_mov_pd;
    _mm_mask_loadu_pd, _mm_maskz_loadu_pd, _mm_mask_storeu_pd;
    [_mm_mask_load_pd, _mm_maskz_load_pd, _mm_mask_store_pd]
}
masked_copies! {
    __m256, f32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_mask_mov_ps, _mm256_maskz_mov_ps;
    _mm256_mask_loadu_ps, _mm256_maskz_loadu_ps, _mm256_mask_storeu_ps;
    [_mm256_mask_load_ps, _mm256_maskz_load_ps, _mm256_mask_store_ps]
}
masked_copies! {
    __m256d, f64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_mask_mov_pd, _mm256_maskz_mov_pd;
    _mm256_mask_loadu_pd, _mm256_maskz_loadu_pd, _mm256_mask_storeu_pd;
    [_mm256_mask_load_pd, _mm256_maskz_load_pd, _mm256_mask_store_pd]
}
masked_copies! {
    __m512, f32, 16, __mmask16, "avx512f";
    _mm512_mask_mov_ps, _mm512_maskz_mov_ps;
    _mm512_mask_loadu_ps, _mm512_maskz_loadu_ps, _mm512_mask_storeu_ps;
    [_mm512_mask_load_ps, _mm512_maskz_load_ps, _mm512_mask_store_ps]
}
masked_copies! {
    __m512d, f64, 8, __mmask8, "avx512f";
    _mm512_mask_mov_pd, _mm512_maskz_mov_pd;
    _mm512_mask_loadu_pd, _mm512_maskz_loadu_pd, _mm512_mask_storeu_pd;
    [_mm512_mask_load_pd, _mm512_maskz_load_pd, _mm512_mask_store_pd]
}

macro_rules! whole_loads {
    ($($name:ident, $feature:literal, $lane:ty, $vec:ty, $read:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub unsafe fn $name(address: *const $lane) -> $vec {
            // SAFETY: the caller supplies initialized storage and the required alignment.
            unsafe { ptr::$read(address.cast::<$vec>()) }
        }
    )+};
}

macro_rules! whole_stores {
    ($($name:ident, $feature:literal, $lane:ty, $vec:ty, $write:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub unsafe fn $name(address: *mut $lane, value: $vec) {
            // SAFETY: the caller supplies writable storage and the required alignment.
            unsafe { ptr::$write(address.cast::<$vec>(), value) };
        }
    )+};
}

fn compact<T: Copy, const N: usize>(mut lanes: [T; N], value: [T; N], mask: u64) -> [T; N] {
    let mut next = 0;
    for i in 0..N {
        if (mask >> i) & 1 != 0 {
            lanes[next] = value[i];
            next += 1;
        }
    }
    lanes
}

fn expand<T: Copy, const N: usize>(mut lanes: [T; N], value: [T; N], mask: u64) -> [T; N] {
    let mut next = 0;
    for i in 0..N {
        if (mask >> i) & 1 != 0 {
            lanes[i] = value[next];
            next += 1;
        }
    }
    lanes
}

macro_rules! dense_lanes {
    (
        $($vec:ty, $lane:ty, $count:literal, $mask:ty, $feature:literal;
        $compress:ident, $compressz:ident, $store:ident;
        $expand:ident, $expandz:ident, $load:ident, $loadz:ident;)+
    ) => {$(
        #[target_feature(enable = $feature)]
        pub fn $compress(source: $vec, mask: $mask, value: $vec) -> $vec {
            // SAFETY: both lane arrays preserve the complete input layouts.
            let (source, value): ([$lane; $count], [$lane; $count]) =
                unsafe { (transmute(source), transmute(value)) };
            // SAFETY: compact returns one vector's worth of initialized lanes.
            unsafe { transmute(compact(source, value, mask as u64)) }
        }

        #[target_feature(enable = $feature)]
        pub fn $compressz(mask: $mask, value: $vec) -> $vec {
            // SAFETY: all-zero bits form a fully initialized vector.
            $compress(unsafe { transmute([0 as $lane; $count]) }, mask, value)
        }

        /// Stores the selected lanes consecutively in their original order.
        ///
        /// # Safety
        /// The target features must be available and there must be one writable
        /// lane at `address` for each selected input lane.
        #[target_feature(enable = $feature)]
        pub unsafe fn $store(address: *mut $lane, mask: $mask, value: $vec) {
            // SAFETY: the array covers the complete initialized input.
            let value: [$lane; $count] = unsafe { transmute(value) };
            let mut next = 0;
            for i in 0..$count {
                if (mask >> i) & 1 != 0 {
                    // SAFETY: the destination has room for all the selected lanes.
                    unsafe { address.wrapping_add(next).write_unaligned(value[i]) };
                    next += 1;
                }
            }
        }

        #[target_feature(enable = $feature)]
        pub fn $expand(source: $vec, mask: $mask, value: $vec) -> $vec {
            // SAFETY: both lane arrays preserve the complete input layouts.
            let (source, value): ([$lane; $count], [$lane; $count]) =
                unsafe { (transmute(source), transmute(value)) };
            // SAFETY: expand returns one vector's worth of initialized lanes.
            unsafe { transmute(expand(source, value, mask as u64)) }
        }

        #[target_feature(enable = $feature)]
        pub fn $expandz(mask: $mask, value: $vec) -> $vec {
            // SAFETY: all-zero bits form a fully initialized vector.
            $expand(unsafe { transmute([0 as $lane; $count]) }, mask, value)
        }

        /// Loads consecutive lanes and places them at the selected output positions.
        ///
        /// # Safety
        /// The target features must be available and there must be one
        /// readable lane at `address` for each selected output lane.
        #[target_feature(enable = $feature)]
        pub unsafe fn $load(source: $vec, mask: $mask, address: *const $lane) -> $vec {
            // SAFETY: the array preserves every byte of source.
            let mut lanes: [$lane; $count] = unsafe { transmute(source) };
            let mut next = 0;
            for i in 0..$count {
                if (mask >> i) & 1 != 0 {
                    // SAFETY: the caller supplies one readable lane per selected position.
                    lanes[i] = unsafe { address.wrapping_add(next).read_unaligned() };
                    next += 1;
                }
            }
            // SAFETY: the lane array initializes the complete output vector.
            unsafe { transmute(lanes) }
        }

        /// Loads consecutive lanes at selected positions and zeroes the other lanes.
        ///
        /// # Safety
        /// The target features must be available and there must be one
        /// readable lane at `address` for each selected output lane.
        #[target_feature(enable = $feature)]
        pub unsafe fn $loadz(mask: $mask, address: *const $lane) -> $vec {
            // SAFETY: the zero fallback is initialized and the caller supplies all selected lanes.
            unsafe { $load(transmute([0 as $lane; $count]), mask, address) }
        }
    )+};
}

masked_copies! {
    __m128i, i8, 16, __mmask16, "avx512bw,avx512vl";
    _mm_mask_mov_epi8, _mm_maskz_mov_epi8;
    _mm_mask_loadu_epi8, _mm_maskz_loadu_epi8, _mm_mask_storeu_epi8;
    []
}

masked_copies! {
    __m128i, i16, 8, __mmask8, "avx512bw,avx512vl";
    _mm_mask_mov_epi16, _mm_maskz_mov_epi16;
    _mm_mask_loadu_epi16, _mm_maskz_loadu_epi16, _mm_mask_storeu_epi16;
    []
}

masked_copies! {
    __m128i, i32, 4, __mmask8, "avx512f,avx512vl";
    _mm_mask_mov_epi32, _mm_maskz_mov_epi32;
    _mm_mask_loadu_epi32, _mm_maskz_loadu_epi32, _mm_mask_storeu_epi32;
    [_mm_mask_load_epi32, _mm_maskz_load_epi32, _mm_mask_store_epi32]
}

masked_copies! {
    __m128i, i64, 2, __mmask8, "avx512f,avx512vl";
    _mm_mask_mov_epi64, _mm_maskz_mov_epi64;
    _mm_mask_loadu_epi64, _mm_maskz_loadu_epi64, _mm_mask_storeu_epi64;
    [_mm_mask_load_epi64, _mm_maskz_load_epi64, _mm_mask_store_epi64]
}

masked_copies! {
    __m256i, i8, 32, __mmask32, "avx512bw,avx512vl";
    _mm256_mask_mov_epi8, _mm256_maskz_mov_epi8;
    _mm256_mask_loadu_epi8, _mm256_maskz_loadu_epi8, _mm256_mask_storeu_epi8;
    []
}

masked_copies! {
    __m256i, i16, 16, __mmask16, "avx512bw,avx512vl";
    _mm256_mask_mov_epi16, _mm256_maskz_mov_epi16;
    _mm256_mask_loadu_epi16, _mm256_maskz_loadu_epi16, _mm256_mask_storeu_epi16;
    []
}

masked_copies! {
    __m256i, i32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_mask_mov_epi32, _mm256_maskz_mov_epi32;
    _mm256_mask_loadu_epi32, _mm256_maskz_loadu_epi32, _mm256_mask_storeu_epi32;
    [_mm256_mask_load_epi32, _mm256_maskz_load_epi32, _mm256_mask_store_epi32]
}

masked_copies! {
    __m256i, i64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_mask_mov_epi64, _mm256_maskz_mov_epi64;
    _mm256_mask_loadu_epi64, _mm256_maskz_loadu_epi64, _mm256_mask_storeu_epi64;
    [_mm256_mask_load_epi64, _mm256_maskz_load_epi64, _mm256_mask_store_epi64]
}

masked_copies! {
    __m512i, i8, 64, __mmask64, "avx512bw";
    _mm512_mask_mov_epi8, _mm512_maskz_mov_epi8;
    _mm512_mask_loadu_epi8, _mm512_maskz_loadu_epi8, _mm512_mask_storeu_epi8;
    []
}

masked_copies! {
    __m512i, i16, 32, __mmask32, "avx512bw";
    _mm512_mask_mov_epi16, _mm512_maskz_mov_epi16;
    _mm512_mask_loadu_epi16, _mm512_maskz_loadu_epi16, _mm512_mask_storeu_epi16;
    []
}

masked_copies! {
    __m512i, i32, 16, __mmask16, "avx512f";
    _mm512_mask_mov_epi32, _mm512_maskz_mov_epi32;
    _mm512_mask_loadu_epi32, _mm512_maskz_loadu_epi32, _mm512_mask_storeu_epi32;
    [_mm512_mask_load_epi32, _mm512_maskz_load_epi32, _mm512_mask_store_epi32]
}

masked_copies! {
    __m512i, i64, 8, __mmask8, "avx512f";
    _mm512_mask_mov_epi64, _mm512_maskz_mov_epi64;
    _mm512_mask_loadu_epi64, _mm512_maskz_loadu_epi64, _mm512_mask_storeu_epi64;
    [_mm512_mask_load_epi64, _mm512_maskz_load_epi64, _mm512_mask_store_epi64]
}

whole_loads! {
    _mm_loadu_epi16, "avx512bw,avx512vl", i16, __m128i, read_unaligned;
    _mm_load_epi32, "avx512f,avx512vl", i32, __m128i, read;
    _mm_loadu_epi32, "avx512f,avx512vl", i32, __m128i, read_unaligned;
    _mm_load_epi64, "avx512f,avx512vl", i64, __m128i, read;
    _mm_loadu_epi64, "avx512f,avx512vl", i64, __m128i, read_unaligned;
    _mm_loadu_epi8, "avx512bw,avx512vl", i8, __m128i, read_unaligned;
    _mm256_loadu_epi16, "avx512bw,avx512vl", i16, __m256i, read_unaligned;
    _mm256_load_epi32, "avx512f,avx512vl", i32, __m256i, read;
    _mm256_loadu_epi32, "avx512f,avx512vl", i32, __m256i, read_unaligned;
    _mm256_load_epi64, "avx512f,avx512vl", i64, __m256i, read;
    _mm256_loadu_epi64, "avx512f,avx512vl", i64, __m256i, read_unaligned;
    _mm256_loadu_epi8, "avx512bw,avx512vl", i8, __m256i, read_unaligned;
    _mm512_load_si512, "avx512f", __m512i, __m512i, read;
    _mm512_loadu_epi16, "avx512bw", i16, __m512i, read_unaligned;
    _mm512_load_epi32, "avx512f", i32, __m512i, read;
    _mm512_loadu_epi32, "avx512f", i32, __m512i, read_unaligned;
    _mm512_load_epi64, "avx512f", i64, __m512i, read;
    _mm512_loadu_epi64, "avx512f", i64, __m512i, read_unaligned;
    _mm512_loadu_epi8, "avx512bw", i8, __m512i, read_unaligned;
}

whole_stores! {
    _mm_storeu_epi16, "avx512bw,avx512vl", i16, __m128i, write_unaligned;
    _mm_store_epi32, "avx512f,avx512vl", i32, __m128i, write;
    _mm_storeu_epi32, "avx512f,avx512vl", i32, __m128i, write_unaligned;
    _mm_store_epi64, "avx512f,avx512vl", i64, __m128i, write;
    _mm_storeu_epi64, "avx512f,avx512vl", i64, __m128i, write_unaligned;
    _mm_storeu_epi8, "avx512bw,avx512vl", i8, __m128i, write_unaligned;
    _mm256_store_si256, "avx", __m256i, __m256i, write;
    _mm256_storeu_si256, "avx", __m256i, __m256i, write_unaligned;
    _mm256_storeu_epi16, "avx512bw,avx512vl", i16, __m256i, write_unaligned;
    _mm256_store_epi32, "avx512f,avx512vl", i32, __m256i, write;
    _mm256_storeu_epi32, "avx512f,avx512vl", i32, __m256i, write_unaligned;
    _mm256_store_epi64, "avx512f,avx512vl", i64, __m256i, write;
    _mm256_storeu_epi64, "avx512f,avx512vl", i64, __m256i, write_unaligned;
    _mm256_storeu_epi8, "avx512bw,avx512vl", i8, __m256i, write_unaligned;
    _mm512_store_si512, "avx512f", __m512i, __m512i, write;
    _mm512_storeu_epi16, "avx512bw", i16, __m512i, write_unaligned;
    _mm512_store_epi32, "avx512f", i32, __m512i, write;
    _mm512_storeu_epi32, "avx512f", i32, __m512i, write_unaligned;
    _mm512_store_epi64, "avx512f", i64, __m512i, write;
    _mm512_storeu_epi64, "avx512f", i64, __m512i, write_unaligned;
    _mm512_storeu_epi8, "avx512bw", i8, __m512i, write_unaligned;
}

dense_lanes! {
    __m128, f32, 4, __mmask8, "avx512f,avx512vl";
    _mm_mask_compress_ps, _mm_maskz_compress_ps, _mm_mask_compressstoreu_ps;
    _mm_mask_expand_ps, _mm_maskz_expand_ps, _mm_mask_expandloadu_ps, _mm_maskz_expandloadu_ps;
    __m128d, f64, 2, __mmask8, "avx512f,avx512vl";
    _mm_mask_compress_pd, _mm_maskz_compress_pd, _mm_mask_compressstoreu_pd;
    _mm_mask_expand_pd, _mm_maskz_expand_pd, _mm_mask_expandloadu_pd, _mm_maskz_expandloadu_pd;
    __m128i, i16, 8, __mmask8, "avx512vbmi2,avx512vl";
    _mm_mask_compress_epi16, _mm_maskz_compress_epi16, _mm_mask_compressstoreu_epi16;
    _mm_mask_expand_epi16, _mm_maskz_expand_epi16, _mm_mask_expandloadu_epi16, _mm_maskz_expandloadu_epi16;
    __m128i, i32, 4, __mmask8, "avx512f,avx512vl";
    _mm_mask_compress_epi32, _mm_maskz_compress_epi32, _mm_mask_compressstoreu_epi32;
    _mm_mask_expand_epi32, _mm_maskz_expand_epi32, _mm_mask_expandloadu_epi32, _mm_maskz_expandloadu_epi32;
    __m128i, i64, 2, __mmask8, "avx512f,avx512vl";
    _mm_mask_compress_epi64, _mm_maskz_compress_epi64, _mm_mask_compressstoreu_epi64;
    _mm_mask_expand_epi64, _mm_maskz_expand_epi64, _mm_mask_expandloadu_epi64, _mm_maskz_expandloadu_epi64;
    __m128i, i8, 16, __mmask16, "avx512vbmi2,avx512vl";
    _mm_mask_compress_epi8, _mm_maskz_compress_epi8, _mm_mask_compressstoreu_epi8;
    _mm_mask_expand_epi8, _mm_maskz_expand_epi8, _mm_mask_expandloadu_epi8, _mm_maskz_expandloadu_epi8;
    __m256, f32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_mask_compress_ps, _mm256_maskz_compress_ps, _mm256_mask_compressstoreu_ps;
    _mm256_mask_expand_ps, _mm256_maskz_expand_ps, _mm256_mask_expandloadu_ps, _mm256_maskz_expandloadu_ps;
    __m256d, f64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_mask_compress_pd, _mm256_maskz_compress_pd, _mm256_mask_compressstoreu_pd;
    _mm256_mask_expand_pd, _mm256_maskz_expand_pd, _mm256_mask_expandloadu_pd, _mm256_maskz_expandloadu_pd;
    __m256i, i16, 16, __mmask16, "avx512vbmi2,avx512vl";
    _mm256_mask_compress_epi16, _mm256_maskz_compress_epi16, _mm256_mask_compressstoreu_epi16;
    _mm256_mask_expand_epi16, _mm256_maskz_expand_epi16, _mm256_mask_expandloadu_epi16, _mm256_maskz_expandloadu_epi16;
    __m256i, i32, 8, __mmask8, "avx512f,avx512vl";
    _mm256_mask_compress_epi32, _mm256_maskz_compress_epi32, _mm256_mask_compressstoreu_epi32;
    _mm256_mask_expand_epi32, _mm256_maskz_expand_epi32, _mm256_mask_expandloadu_epi32, _mm256_maskz_expandloadu_epi32;
    __m256i, i64, 4, __mmask8, "avx512f,avx512vl";
    _mm256_mask_compress_epi64, _mm256_maskz_compress_epi64, _mm256_mask_compressstoreu_epi64;
    _mm256_mask_expand_epi64, _mm256_maskz_expand_epi64, _mm256_mask_expandloadu_epi64, _mm256_maskz_expandloadu_epi64;
    __m256i, i8, 32, __mmask32, "avx512vbmi2,avx512vl";
    _mm256_mask_compress_epi8, _mm256_maskz_compress_epi8, _mm256_mask_compressstoreu_epi8;
    _mm256_mask_expand_epi8, _mm256_maskz_expand_epi8, _mm256_mask_expandloadu_epi8, _mm256_maskz_expandloadu_epi8;
    __m512, f32, 16, __mmask16, "avx512f";
    _mm512_mask_compress_ps, _mm512_maskz_compress_ps, _mm512_mask_compressstoreu_ps;
    _mm512_mask_expand_ps, _mm512_maskz_expand_ps, _mm512_mask_expandloadu_ps, _mm512_maskz_expandloadu_ps;
    __m512d, f64, 8, __mmask8, "avx512f";
    _mm512_mask_compress_pd, _mm512_maskz_compress_pd, _mm512_mask_compressstoreu_pd;
    _mm512_mask_expand_pd, _mm512_maskz_expand_pd, _mm512_mask_expandloadu_pd, _mm512_maskz_expandloadu_pd;
    __m512i, i16, 32, __mmask32, "avx512vbmi2";
    _mm512_mask_compress_epi16, _mm512_maskz_compress_epi16, _mm512_mask_compressstoreu_epi16;
    _mm512_mask_expand_epi16, _mm512_maskz_expand_epi16, _mm512_mask_expandloadu_epi16, _mm512_maskz_expandloadu_epi16;
    __m512i, i32, 16, __mmask16, "avx512f";
    _mm512_mask_compress_epi32, _mm512_maskz_compress_epi32, _mm512_mask_compressstoreu_epi32;
    _mm512_mask_expand_epi32, _mm512_maskz_expand_epi32, _mm512_mask_expandloadu_epi32, _mm512_maskz_expandloadu_epi32;
    __m512i, i64, 8, __mmask8, "avx512f";
    _mm512_mask_compress_epi64, _mm512_maskz_compress_epi64, _mm512_mask_compressstoreu_epi64;
    _mm512_mask_expand_epi64, _mm512_maskz_expand_epi64, _mm512_mask_expandloadu_epi64, _mm512_maskz_expandloadu_epi64;
    __m512i, i8, 64, __mmask64, "avx512vbmi2";
    _mm512_mask_compress_epi8, _mm512_maskz_compress_epi8, _mm512_mask_compressstoreu_epi8;
    _mm512_mask_expand_epi8, _mm512_maskz_expand_epi8, _mm512_mask_expandloadu_epi8, _mm512_maskz_expandloadu_epi8;
}
