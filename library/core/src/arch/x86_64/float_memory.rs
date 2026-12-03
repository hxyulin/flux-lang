//! Constructors, loads and stores for packed single and double precision.
use super::{__m128, __m128d, __m128h, __m256, __m256d, __m256h, __m512, __m512d, __m512h, __mmask8};
use crate::ptr;

pub use _mm512_setzero_ps as _mm512_setzero;
pub use _mm512_undefined_ps as _mm512_undefined;

#[target_feature(enable = "avx")]
pub fn _mm256_set_m128(hi: __m128, lo: __m128) -> __m256 {
    __m256([lo.0[0], lo.0[1], lo.0[2], lo.0[3], hi.0[0], hi.0[1], hi.0[2], hi.0[3]])
}

#[target_feature(enable = "avx")]
pub fn _mm256_set_m128d(hi: __m128d, lo: __m128d) -> __m256d {
    __m256d([lo.0[0], lo.0[1], hi.0[0], hi.0[1]])
}

#[target_feature(enable = "avx")]
pub fn _mm256_setr_m128(lo: __m128, hi: __m128) -> __m256 {
    _mm256_set_m128(hi, lo)
}

#[target_feature(enable = "avx")]
pub fn _mm256_setr_m128d(lo: __m128d, hi: __m128d) -> __m256d {
    _mm256_set_m128d(hi, lo)
}

#[target_feature(enable = "avx512f")]
pub fn _mm512_set4_pd(d: f64, c: f64, b: f64, a: f64) -> __m512d {
    __m512d([a, b, c, d, a, b, c, d])
}

#[target_feature(enable = "avx512f")]
pub fn _mm512_set4_ps(d: f32, c: f32, b: f32, a: f32) -> __m512 {
    __m512([a, b, c, d, a, b, c, d, a, b, c, d, a, b, c, d])
}

#[target_feature(enable = "avx512f")]
pub fn _mm512_setr4_pd(d: f64, c: f64, b: f64, a: f64) -> __m512d {
    _mm512_set4_pd(a, b, c, d)
}

#[target_feature(enable = "avx512f")]
pub fn _mm512_setr4_ps(d: f32, c: f32, b: f32, a: f32) -> __m512 {
    _mm512_set4_ps(a, b, c, d)
}

macro_rules! scalar_masked_moves {
    ($($merge:ident, $zero:ident, $vec:ty);+ $(;)?) => {$(
        #[target_feature(enable = "avx512f")]
        pub fn $merge(source: $vec, mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            a.0[0] = if mask & 1 == 0 { source.0[0] } else { b.0[0] };
            a
        }

        #[target_feature(enable = "avx512f")]
        pub fn $zero(mask: __mmask8, mut a: $vec, b: $vec) -> $vec {
            a.0[0] = if mask & 1 == 0 { 0.0 } else { b.0[0] };
            a
        }
    )+};
}

scalar_masked_moves! {
    _mm_mask_move_sd, _mm_maskz_move_sd, __m128d;
    _mm_mask_move_ss, _mm_maskz_move_ss, __m128;
}

macro_rules! memory_ops {
    (
        $vec:ident, $lane:ty, $count:literal, $feature:literal;
        $zero:ident, $broadcast:ident, $set:ident, $setr:ident;
        [$($index:ident),+]; $load:ident, $loadu:ident, $store:ident, $storeu:ident
    ) => {
        #[target_feature(enable = $feature)]
        pub fn $zero() -> $vec { $vec([0.0; $count]) }

        #[target_feature(enable = $feature)]
        pub fn $broadcast(value: $lane) -> $vec { $vec([value; $count]) }

        #[target_feature(enable = $feature)]
        pub fn $set($($index: $lane),+) -> $vec {
            let mut lanes = [$($index),+];
            lanes.reverse();
            $vec(lanes)
        }

        #[target_feature(enable = $feature)]
        pub fn $setr($($index: $lane),+) -> $vec { $vec([$($index),+]) }

        #[target_feature(enable = $feature)]
        pub unsafe fn $load(address: *const $lane) -> $vec {
            // SAFETY: the caller provides a readable vector-aligned region.
            unsafe { ptr::read(address.cast::<$vec>()) }
        }

        #[target_feature(enable = $feature)]
        pub unsafe fn $loadu(address: *const $lane) -> $vec {
            // SAFETY: the caller provides readable storage for every lane.
            unsafe { ptr::read_unaligned(address.cast::<$vec>()) }
        }

        #[target_feature(enable = $feature)]
        pub unsafe fn $store(address: *mut $lane, value: $vec) {
            // SAFETY: the caller provides a writable vector-aligned region.
            unsafe { ptr::write(address.cast::<$vec>(), value) };
        }

        #[target_feature(enable = $feature)]
        pub unsafe fn $storeu(address: *mut $lane, value: $vec) {
            // SAFETY: the caller provides writable storage for every lane.
            unsafe { ptr::write_unaligned(address.cast::<$vec>(), value) };
        }
    };
}

memory_ops! {
    __m128, f32, 4, "sse";
    _mm_setzero_ps, _mm_set1_ps, _mm_set_ps, _mm_setr_ps;
    [a, b, c, d]; _mm_load_ps, _mm_loadu_ps, _mm_store_ps, _mm_storeu_ps
}
memory_ops! {
    __m128d, f64, 2, "sse2";
    _mm_setzero_pd, _mm_set1_pd, _mm_set_pd, _mm_setr_pd;
    [a, b]; _mm_load_pd, _mm_loadu_pd, _mm_store_pd, _mm_storeu_pd
}
memory_ops! {
    __m256, f32, 8, "avx";
    _mm256_setzero_ps, _mm256_set1_ps, _mm256_set_ps, _mm256_setr_ps;
    [a, b, c, d, e, f, g, h]; _mm256_load_ps, _mm256_loadu_ps, _mm256_store_ps, _mm256_storeu_ps
}
memory_ops! {
    __m256d, f64, 4, "avx";
    _mm256_setzero_pd, _mm256_set1_pd, _mm256_set_pd, _mm256_setr_pd;
    [a, b, c, d]; _mm256_load_pd, _mm256_loadu_pd, _mm256_store_pd, _mm256_storeu_pd
}
memory_ops! {
    __m512, f32, 16, "avx512f";
    _mm512_setzero_ps, _mm512_set1_ps, _mm512_set_ps, _mm512_setr_ps;
    [a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p];
    _mm512_load_ps, _mm512_loadu_ps, _mm512_store_ps, _mm512_storeu_ps
}
memory_ops! {
    __m512d, f64, 8, "avx512f";
    _mm512_setzero_pd, _mm512_set1_pd, _mm512_set_pd, _mm512_setr_pd;
    [a, b, c, d, e, f, g, h]; _mm512_load_pd, _mm512_loadu_pd, _mm512_store_pd, _mm512_storeu_pd
}

macro_rules! broadcast_aliases {
    (
        $vec:ident, $lane:ty, $count:literal, $feature:literal;
        $set:ident, $store:ident;
        $set_alias:ident; [$($load_alias:ident),+]; [$($store_alias:ident),+]
    ) => {
        #[target_feature(enable = $feature)]
        pub fn $set_alias(value: $lane) -> $vec { $set(value) }

        $(
            #[target_feature(enable = $feature)]
            pub unsafe fn $load_alias(address: *const $lane) -> $vec {
                // SAFETY: the caller provides one readable scalar lane.
                $set(unsafe { ptr::read(address) })
            }
        )+

        $(
            #[target_feature(enable = $feature)]
            pub unsafe fn $store_alias(address: *mut $lane, value: $vec) {
                // SAFETY: the caller provides space for a vector-aligned broadcast.
                unsafe { $store(address, $vec([value.0[0]; $count])) };
            }
        )+
    };
}

broadcast_aliases! {
    __m128, f32, 4, "sse";
    _mm_set1_ps, _mm_store_ps;
    _mm_set_ps1; [_mm_load1_ps, _mm_load_ps1]; [_mm_store1_ps, _mm_store_ps1]
}
broadcast_aliases! {
    __m128d, f64, 2, "sse2";
    _mm_set1_pd, _mm_store_pd;
    _mm_set_pd1; [_mm_load1_pd, _mm_load_pd1]; [_mm_store1_pd, _mm_store_pd1]
}

macro_rules! reverse_memory {
    ($vec:ident, $lane:ty, $feature:literal; $loadr:ident, $storer:ident, $load:ident, $store:ident) => {
        #[target_feature(enable = $feature)]
        pub unsafe fn $loadr(address: *const $lane) -> $vec {
            // SAFETY: the caller provides the complete aligned vector.
            let mut lanes = unsafe { $load(address) }.0;
            lanes.reverse();
            $vec(lanes)
        }

        #[target_feature(enable = $feature)]
        pub unsafe fn $storer(address: *mut $lane, value: $vec) {
            let mut lanes = value.0;
            lanes.reverse();
            // SAFETY: the caller provides the complete aligned vector.
            unsafe { $store(address, $vec(lanes)) };
        }
    };
}

reverse_memory!(__m128, f32, "sse"; _mm_loadr_ps, _mm_storer_ps, _mm_load_ps, _mm_store_ps);
reverse_memory!(__m128d, f64, "sse2"; _mm_loadr_pd, _mm_storer_pd, _mm_load_pd, _mm_store_pd);

#[target_feature(enable = "sse3")]
pub unsafe fn _mm_loaddup_pd(address: *const f64) -> __m128d {
    // SAFETY: the caller provides one readable scalar lane.
    unsafe { _mm_load1_pd(address) }
}

#[target_feature(enable = "sse2")]
pub unsafe fn _mm_loadh_pd(value: __m128d, address: *const f64) -> __m128d {
    // SAFETY: the caller provides one readable scalar lane.
    __m128d([value.0[0], unsafe { ptr::read(address) }])
}

#[target_feature(enable = "sse2")]
pub unsafe fn _mm_loadl_pd(value: __m128d, address: *const f64) -> __m128d {
    // SAFETY: the caller provides one readable scalar lane.
    __m128d([unsafe { ptr::read(address) }, value.0[1]])
}

#[target_feature(enable = "sse2")]
pub unsafe fn _mm_storeh_pd(address: *mut f64, value: __m128d) {
    // SAFETY: the caller provides one writable scalar lane.
    unsafe { ptr::write(address, value.0[1]) };
}

#[target_feature(enable = "sse2")]
pub unsafe fn _mm_storel_pd(address: *mut f64, value: __m128d) {
    // SAFETY: the caller provides one writable scalar lane.
    unsafe { ptr::write(address, value.0[0]) };
}

macro_rules! low_lane {
    (
        $vec:ident, $lane:ty, $count:literal, $feature:literal;
        $set:ident, $load:ident, $store:ident, $mov:ident
    ) => {
        #[target_feature(enable = $feature)]
        pub fn $set(value: $lane) -> $vec {
            let mut lanes = [0.0; $count];
            lanes[0] = value;
            $vec(lanes)
        }

        #[target_feature(enable = $feature)]
        pub unsafe fn $load(address: *const $lane) -> $vec {
            // SAFETY: the caller provides one readable, aligned scalar.
            $set(unsafe { ptr::read(address) })
        }

        #[target_feature(enable = $feature)]
        pub unsafe fn $store(address: *mut $lane, value: $vec) {
            // SAFETY: the caller provides one writable, aligned scalar.
            unsafe { ptr::write(address, value.0[0]) };
        }

        #[target_feature(enable = $feature)]
        pub fn $mov(destination: $vec, source: $vec) -> $vec {
            let mut lanes = destination.0;
            lanes[0] = source.0[0];
            $vec(lanes)
        }
    };
}

low_lane!(__m128, f32, 4, "sse"; _mm_set_ss, _mm_load_ss, _mm_store_ss, _mm_move_ss);
low_lane!(__m128d, f64, 2, "sse2"; _mm_set_sd, _mm_load_sd, _mm_store_sd, _mm_move_sd);

macro_rules! lane_and_defined_value {
    ($($vec:ident, $lane:ty, $feature:literal; $extract:ident, $undefined:ident, $zero:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub fn $extract(value: $vec) -> $lane { value.0[0] }

        /// Returns an arbitrary initialized vector value.
        #[target_feature(enable = $feature)]
        pub fn $undefined() -> $vec { $zero() }
    )+};
}

lane_and_defined_value! {
    __m128, f32, "sse"; _mm_cvtss_f32, _mm_undefined_ps, _mm_setzero_ps;
    __m128d, f64, "sse2"; _mm_cvtsd_f64, _mm_undefined_pd, _mm_setzero_pd;
    __m256, f32, "avx"; _mm256_cvtss_f32, _mm256_undefined_ps, _mm256_setzero_ps;
    __m256d, f64, "avx"; _mm256_cvtsd_f64, _mm256_undefined_pd, _mm256_setzero_pd;
    __m512, f32, "avx512f"; _mm512_cvtss_f32, _mm512_undefined_ps, _mm512_setzero_ps;
    __m512d, f64, "avx512f"; _mm512_cvtsd_f64, _mm512_undefined_pd, _mm512_setzero_pd;
}

#[target_feature(enable = "avx512fp16,avx512vl")]
pub fn _mm_setzero_ph() -> __m128h {
    __m128h([0; 8])
}

#[target_feature(enable = "avx512fp16,avx512vl")]
pub fn _mm256_setzero_ph() -> __m256h {
    __m256h([0; 16])
}

#[target_feature(enable = "avx512fp16")]
pub fn _mm512_setzero_ph() -> __m512h {
    __m512h([0; 32])
}
