//! Partial vector loads and stores, masks, and streaming accesses.
use super::{__m128, __m128d, __m128i, __m256, __m256d, __m256i, __m512, __m512d, __m512i, __mmask8};
use crate::{arch::asm, mem::transmute, ptr};

macro_rules! short_transfers {
    ($($load:ident, $store:ident, $pointer:ty, $bytes:literal;)+) => {$(
        #[target_feature(enable = "sse2")]
        pub unsafe fn $load(address: *const $pointer) -> __m128i {
            let mut value = __m128i([0; 16]);
            // SAFETY: the caller provides the indicated number of readable bytes.
            unsafe { ptr::copy_nonoverlapping(address.cast::<u8>(), value.0.as_mut_ptr(), $bytes) };
            value
        }

        #[target_feature(enable = "sse2")]
        pub unsafe fn $store(address: *mut $pointer, value: __m128i) {
            // SAFETY: the caller provides the indicated number of writable bytes.
            unsafe { ptr::copy_nonoverlapping(value.0.as_ptr(), address.cast::<u8>(), $bytes) };
        }
    )+};
}

short_transfers! {
    _mm_loadu_si16, _mm_storeu_si16, u8, 2;
    _mm_loadu_si32, _mm_storeu_si32, u8, 4;
    _mm_loadu_si64, _mm_storeu_si64, u8, 8;
    _mm_loadl_epi64, _mm_storel_epi64, __m128i, 8;
}

#[target_feature(enable = "sse3")]
pub unsafe fn _mm_lddqu_si128(address: *const __m128i) -> __m128i {
    // SAFETY: an unaligned access to a complete readable vector is part of the contract.
    unsafe { ptr::read_unaligned(address) }
}

#[target_feature(enable = "avx")]
pub unsafe fn _mm256_lddqu_si256(address: *const __m256i) -> __m256i {
    // SAFETY: an unaligned access to a complete readable vector is part of the contract.
    unsafe { ptr::read_unaligned(address) }
}

macro_rules! split_transfers {
    ($($load:ident, $store:ident, $vec:ty, $pointer:ty;)+) => {$(
        #[target_feature(enable = "avx")]
        pub unsafe fn $load(high: *const $pointer, low: *const $pointer) -> $vec {
            let mut bytes = [0u8; 32];
            // SAFETY: each pointer covers sixteen readable bytes and the result is initialized.
            unsafe {
                ptr::copy_nonoverlapping(low.cast::<u8>(), bytes.as_mut_ptr(), 16);
                ptr::copy_nonoverlapping(high.cast::<u8>(), bytes.as_mut_ptr().add(16), 16);
                transmute(bytes)
            }
        }

        #[target_feature(enable = "avx")]
        pub unsafe fn $store(high: *mut $pointer, low: *mut $pointer, value: $vec) {
            // SAFETY: both locations cover sixteen writable bytes. A local copy
            // lets the two destinations overlap without altering the input.
            unsafe {
                let bytes: [u8; 32] = transmute(value);
                ptr::copy_nonoverlapping(bytes.as_ptr(), low.cast::<u8>(), 16);
                ptr::copy_nonoverlapping(bytes.as_ptr().add(16), high.cast::<u8>(), 16);
            }
        }
    )+};
}

split_transfers! {
    _mm256_loadu2_m128, _mm256_storeu2_m128, __m256, f32;
    _mm256_loadu2_m128d, _mm256_storeu2_m128d, __m256d, f64;
    _mm256_loadu2_m128i, _mm256_storeu2_m128i, __m256i, __m128i;
}

macro_rules! sign_masked_transfers {
    ($($vec:ty, $lane:ty, $int:ty, $sign:ty, $count:literal, $zero:literal, $feature:literal;
        $load:ident, $store:ident;)+) => {$(
        #[target_feature(enable = $feature)]
        pub unsafe fn $load(address: *const $lane, mask: $int) -> $vec {
            // SAFETY: the mask array covers the full initialized vector.
            let mask: [$sign; $count] = unsafe { transmute(mask) };
            let mut lanes = [$zero; $count];
            for i in 0..$count {
                if mask[i] < 0 {
                    // SAFETY: only enabled addresses must be readable.
                    lanes[i] = unsafe { ptr::read_unaligned(address.add(i)) };
                }
            }
            // SAFETY: all lanes of the output are initialized.
            unsafe { transmute(lanes) }
        }

        #[target_feature(enable = $feature)]
        pub unsafe fn $store(address: *mut $lane, mask: $int, value: $vec) {
            // SAFETY: these arrays cover every lane of their vectors.
            let mask: [$sign; $count] = unsafe { transmute(mask) };
            let lanes: [$lane; $count] = unsafe { transmute(value) };
            for i in 0..$count {
                if mask[i] < 0 {
                    // SAFETY: only enabled addresses must be writable.
                    unsafe { ptr::write_unaligned(address.add(i), lanes[i]) };
                }
            }
        }
    )+};
}

sign_masked_transfers! {
    __m128, f32, __m128i, i32, 4, 0.0, "avx"; _mm_maskload_ps, _mm_maskstore_ps;
    __m128d, f64, __m128i, i64, 2, 0.0, "avx"; _mm_maskload_pd, _mm_maskstore_pd;
    __m128i, i32, __m128i, i32, 4, 0, "avx2"; _mm_maskload_epi32, _mm_maskstore_epi32;
    __m128i, i64, __m128i, i64, 2, 0, "avx2"; _mm_maskload_epi64, _mm_maskstore_epi64;
    __m256, f32, __m256i, i32, 8, 0.0, "avx"; _mm256_maskload_ps, _mm256_maskstore_ps;
    __m256d, f64, __m256i, i64, 4, 0.0, "avx"; _mm256_maskload_pd, _mm256_maskstore_pd;
    __m256i, i32, __m256i, i32, 8, 0, "avx2"; _mm256_maskload_epi32, _mm256_maskstore_epi32;
    __m256i, i64, __m256i, i64, 4, 0, "avx2"; _mm256_maskload_epi64, _mm256_maskstore_epi64;
}

macro_rules! scalar_masked_transfers {
    ($($vec:ident, $lane:ty, $count:literal; $load:ident, $zero:ident, $store:ident;)+) => {$(
        #[target_feature(enable = "avx512f")]
        pub unsafe fn $load(source: $vec, mask: __mmask8, address: *const $lane) -> $vec {
            let mut lanes = [0.0; $count];
            lanes[0] = if mask & 1 != 0 {
                // SAFETY: an enabled address points to a readable scalar.
                unsafe { ptr::read_unaligned(address) }
            } else {
                source.0[0]
            };
            $vec(lanes)
        }

        #[target_feature(enable = "avx512f")]
        pub unsafe fn $zero(mask: __mmask8, address: *const $lane) -> $vec {
            // SAFETY: the caller provides a readable scalar whenever the low mask bit is set.
            unsafe { $load($vec([0.0; $count]), mask, address) }
        }

        #[target_feature(enable = "avx512f")]
        pub unsafe fn $store(address: *mut $lane, mask: __mmask8, value: $vec) {
            if mask & 1 != 0 {
                // SAFETY: an enabled address points to a writable scalar.
                unsafe { ptr::write_unaligned(address, value.0[0]) };
            }
        }
    )+};
}

scalar_masked_transfers! {
    __m128, f32, 4; _mm_mask_load_ss, _mm_maskz_load_ss, _mm_mask_store_ss;
    __m128d, f64, 2; _mm_mask_load_sd, _mm_maskz_load_sd, _mm_mask_store_sd;
}

#[target_feature(enable = "sse2")]
pub unsafe fn _mm_maskmoveu_si128(value: __m128i, mask: __m128i, address: *mut i8) {
    // SAFETY: RDI supplies the destination for the bytes selected by the mask.
    unsafe { asm!(".byte 0x66, 0x0f, 0xf7, 0xc2", // maskmovdqu xmm0, xmm2
        in("rdi") address, in("xmm0") value, in("xmm2") mask, options(nostack, preserves_flags)); }
}

macro_rules! vector_stream_stores {
    ($($name:ident, $pointer:ty, $vec:ty, $width:tt, $feature:literal, $opcode:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub unsafe fn $name(address: *mut $pointer, value: $vec) {
            // SAFETY: the caller provides storage with the instruction's size and alignment.
            unsafe {
                asm!(load_v2_from_rsi!($width), $opcode,
                    in("rdi") address, in("rsi") &raw const value, out("xmm2") _,
                    options(nostack, preserves_flags));
            }
        }
    )+};
}

vector_stream_stores! {
    _mm_stream_ps, f32, __m128, 128, "sse", ".byte 0x0f, 0x2b, 0x17"; // movntps [rdi], xmm2
    _mm_stream_pd, f64, __m128d, 128, "sse2", ".byte 0x66, 0x0f, 0x2b, 0x17";
    _mm_stream_si128, __m128i, __m128i, 128, "sse2", ".byte 0x66, 0x0f, 0xe7, 0x17";
    _mm_stream_ss, f32, __m128, 128, "sse4a", ".byte 0xf3, 0x0f, 0x2b, 0x17";
    _mm_stream_sd, f64, __m128d, 128, "sse4a", ".byte 0xf2, 0x0f, 0x2b, 0x17";
    _mm256_stream_ps, f32, __m256, 256, "avx", ".byte 0xc5, 0xfc, 0x2b, 0x17";
    _mm256_stream_pd, f64, __m256d, 256, "avx", ".byte 0xc5, 0xfd, 0x2b, 0x17";
    _mm256_stream_si256, __m256i, __m256i, 256, "avx", ".byte 0xc5, 0xfd, 0xe7, 0x17";
    _mm512_stream_ps, f32, __m512, 512, "avx512f", ".byte 0x62, 0xf1, 0x7c, 0x48, 0x2b, 0x17";
    _mm512_stream_pd, f64, __m512d, 512, "avx512f", ".byte 0x62, 0xf1, 0xfd, 0x48, 0x2b, 0x17";
    _mm512_stream_si512, __m512i, __m512i, 512, "avx512f", ".byte 0x62, 0xf1, 0x7d, 0x48, 0xe7, 0x17";
}

macro_rules! vector_stream_loads {
    ($($name:ident, $vec:ident, $width:tt, $bytes:literal, $feature:literal, $opcode:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        pub unsafe fn $name(address: *const $vec) -> $vec {
            let mut result = $vec([0; $bytes]);
            // SAFETY: the caller provides a readable, aligned vector for MOVNTDQA.
            unsafe {
                asm!($opcode, store_v0_to_rdi!($width),
                    in("rdi") &raw mut result, in("rsi") address, out("xmm0") _,
                    options(nostack, preserves_flags));
            }
            result
        }
    )+};
}

vector_stream_loads! {
    _mm_stream_load_si128, __m128i, 128, 16, "sse4.1", ".byte 0x66, 0x0f, 0x38, 0x2a, 0x06";
    _mm256_stream_load_si256, __m256i, 256, 32, "avx2", ".byte 0xc4, 0xe2, 0x7d, 0x2a, 0x06";
    _mm512_stream_load_si512, __m512i, 512, 64, "avx512f", ".byte 0x62, 0xf2, 0x7d, 0x48, 0x2a, 0x06";
}

#[target_feature(enable = "sse2")]
pub unsafe fn _mm_stream_si32(address: *mut i32, value: i32) {
    // SAFETY: the caller provides writable storage for a 32-bit integer.
    unsafe { asm!("movnti dword ptr [{0}], {1:e}", in(reg) address, in(reg) value, options(nostack, preserves_flags)) };
}

#[target_feature(enable = "sse2")]
pub unsafe fn _mm_stream_si64(address: *mut i64, value: i64) {
    // SAFETY: the caller provides writable storage for a 64-bit integer.
    unsafe { asm!("movnti qword ptr [{0}], {1:r}", in(reg) address, in(reg) value, options(nostack, preserves_flags)) };
}
