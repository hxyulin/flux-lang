//! Extract or replace one scalar lane or one group of consecutive lanes.
use super::{
    __m128, __m128d, __m128i, __m256, __m256d, __m256i, __m512, __m512d, __m512i,
    __mmask8, __mmask16,
};
use crate::{arch::asm, mem::transmute};

fn extract_group<T: Copy, const N: usize, const M: usize>(
    input: [T; N], mut output: [T; M], index: usize, mask: u64,
) -> [T; M] {
    let start = index * M;
    for i in 0..M {
        if (mask >> i) & 1 != 0 {
            output[i] = input[start + i];
        }
    }
    output
}

fn insert_group<T: Copy, const N: usize, const M: usize>(
    input: [T; N], patch: [T; M], mut output: [T; N], index: usize, mask: u64,
) -> [T; N] {
    let start = index * M;
    for i in 0..N {
        if (mask >> i) & 1 != 0 {
            output[i] = if i >= start && i < start + M { patch[i - start] } else { input[i] };
        }
    }
    output
}

macro_rules! extract_block {
    ($wide:ty, $narrow:ty, $lane:ty, $full:literal, $part:literal, $index:ident;
        $input:expr, $fallback:expr, $mask:expr) => {{
        const { assert!($index >= 0 && $index < $full / $part); }
        // SAFETY: the arrays match the full input and output vector layouts.
        unsafe {
            let input = transmute::<$wide, [$lane; $full]>($input);
            let result = extract_group(input, $fallback, $index as usize, $mask);
            transmute::<[$lane; $part], $narrow>(result)
        }
    }};
}

macro_rules! extract_blocks {
    ($($wide:ty, $narrow:ty, $lane:ty, $full:literal, $part:literal, $mask:ty;
        [$($plain:ident, $feature:literal)?] [$($merge:ident, $merge_feature:literal)?]
        [$($zero:ident, $zero_feature:literal)?];)+) => {$(
        $(
            #[target_feature(enable = $feature)]
            #[rustc_legacy_const_generics(1)]
            pub fn $plain<const INDEX: i32>(input: $wide) -> $narrow {
                extract_block!($wide, $narrow, $lane, $full, $part, INDEX;
                    input, [0 as $lane; $part], u64::MAX)
            }
        )?

        $(
            #[target_feature(enable = $merge_feature)]
            #[rustc_legacy_const_generics(3)]
            pub fn $merge<const INDEX: i32>(source: $narrow, mask: $mask, input: $wide) -> $narrow {
                // SAFETY: the array covers every lane of the fallback vector.
                let source = unsafe { transmute(source) };
                extract_block!($wide, $narrow, $lane, $full, $part, INDEX; input, source, mask as u64)
            }
        )?

        $(
            #[target_feature(enable = $zero_feature)]
            #[rustc_legacy_const_generics(2)]
            pub fn $zero<const INDEX: i32>(mask: $mask, input: $wide) -> $narrow {
                extract_block!($wide, $narrow, $lane, $full, $part, INDEX;
                    input, [0 as $lane; $part], mask as u64)
            }
        )?
    )+};
}

macro_rules! insert_block {
    ($wide:ty, $narrow:ty, $lane:ty, $full:literal, $part:literal, $index:ident;
        $input:expr, $patch:expr, $fallback:expr, $mask:expr) => {{
        const { assert!($index >= 0 && $index < $full / $part); }
        // SAFETY: each lane array matches the complete initialized vector.
        unsafe {
            let input = transmute::<$wide, [$lane; $full]>($input);
            let patch = transmute::<$narrow, [$lane; $part]>($patch);
            let result = insert_group(input, patch, $fallback, $index as usize, $mask);
            transmute::<[$lane; $full], $wide>(result)
        }
    }};
}

macro_rules! insert_blocks {
    ($($wide:ty, $narrow:ty, $lane:ty, $full:literal, $part:literal, $mask:ty;
        [$($plain:ident, $feature:literal)?] [$($merge:ident, $merge_feature:literal)?]
        [$($zero:ident, $zero_feature:literal)?];)+) => {$(
        $(
            #[target_feature(enable = $feature)]
            #[rustc_legacy_const_generics(2)]
            pub fn $plain<const INDEX: i32>(input: $wide, patch: $narrow) -> $wide {
                insert_block!($wide, $narrow, $lane, $full, $part, INDEX;
                    input, patch, [0 as $lane; $full], u64::MAX)
            }
        )?

        $(
            #[target_feature(enable = $merge_feature)]
            #[rustc_legacy_const_generics(4)]
            pub fn $merge<const INDEX: i32>(source: $wide, mask: $mask, input: $wide, patch: $narrow) -> $wide {
                // SAFETY: the array covers every lane of the fallback vector.
                let source = unsafe { transmute(source) };
                insert_block!($wide, $narrow, $lane, $full, $part, INDEX; input, patch, source, mask as u64)
            }
        )?

        $(
            #[target_feature(enable = $zero_feature)]
            #[rustc_legacy_const_generics(3)]
            pub fn $zero<const INDEX: i32>(mask: $mask, input: $wide, patch: $narrow) -> $wide {
                insert_block!($wide, $narrow, $lane, $full, $part, INDEX;
                    input, patch, [0 as $lane; $full], mask as u64)
            }
        )?
    )+};
}

macro_rules! extract_integer_lanes {
    ($($name:ident, $vec:ty, $lane:ty, $count:literal, $result:ty, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(1)]
        pub fn $name<const INDEX: i32>(input: $vec) -> $result {
            const { assert!(INDEX >= 0 && INDEX < $count); }
            // SAFETY: the array covers every byte of the input vector.
            let lanes: [$lane; $count] = unsafe { transmute(input) };
            lanes[INDEX as usize] as $result
        }
    )+};
}

macro_rules! insert_integer_lanes {
    ($($name:ident, $vec:ty, $lane:ty, $count:literal, $param:ty, $feature:literal;)+) => {$(
        #[target_feature(enable = $feature)]
        #[rustc_legacy_const_generics(2)]
        pub fn $name<const INDEX: i32>(input: $vec, value: $param) -> $vec {
            const { assert!(INDEX >= 0 && INDEX < $count); }
            // SAFETY: the array has the vector's complete initialized layout.
            let mut lanes: [$lane; $count] = unsafe { transmute(input) };
            lanes[INDEX as usize] = value as $lane;
            // SAFETY: every lane of the output is initialized.
            unsafe { transmute(lanes) }
        }
    )+};
}

#[target_feature(enable = "sse4.1")]
#[rustc_legacy_const_generics(1)]
pub fn _mm_extract_ps<const INDEX: i32>(input: __m128) -> i32 {
    const { assert!(INDEX >= 0 && INDEX < 4); }
    input.0[INDEX as usize].to_bits() as i32
}

#[target_feature(enable = "sse4.1")]
#[rustc_legacy_const_generics(2)]
pub fn _mm_insert_ps<const CONTROL: i32>(mut a: __m128, b: __m128) -> __m128 {
    const { assert!(CONTROL >= 0 && CONTROL < 256); }
    a.0[((CONTROL >> 4) & 3) as usize] = b.0[(CONTROL >> 6) as usize];
    for i in 0..4 {
        if (CONTROL >> i) & 1 != 0 {
            a.0[i] = 0.0;
        }
    }
    a
}

extract_integer_lanes! {
    _mm256_extract_epi16, __m256i, u16, 16, i32, "avx2";
    _mm256_extract_epi32, __m256i, i32, 8, i32, "avx";
    _mm256_extract_epi64, __m256i, i64, 4, i64, "avx";
    _mm256_extract_epi8, __m256i, u8, 32, i32, "avx2";
    _mm_extract_epi16, __m128i, u16, 8, i32, "sse2";
    _mm_extract_epi64, __m128i, i64, 2, i64, "sse4.1";
    _mm_extract_epi8, __m128i, u8, 16, i32, "sse4.1";
}

extract_blocks! {
    __m256d, __m128d, f64, 4, 2, __mmask8;
    [_mm256_extractf128_pd, "avx"] [] [];
    __m256, __m128, f32, 8, 4, __mmask8;
    [_mm256_extractf128_ps, "avx"] [] [];
    __m256i, __m128i, u64, 4, 2, __mmask8;
    [_mm256_extractf128_si256, "avx"] [] [];
    __m256, __m128, f32, 8, 4, __mmask8;
    [_mm256_extractf32x4_ps, "avx512f,avx512vl"] [_mm256_mask_extractf32x4_ps, "avx512f,avx512vl"] [_mm256_maskz_extractf32x4_ps, "avx512f,avx512vl"];
    __m256d, __m128d, f64, 4, 2, __mmask8;
    [_mm256_extractf64x2_pd, "avx512dq,avx512vl"] [_mm256_mask_extractf64x2_pd, "avx512dq,avx512vl"] [_mm256_maskz_extractf64x2_pd, "avx512dq,avx512vl"];
    __m256i, __m128i, u32, 8, 4, __mmask8;
    [_mm256_extracti32x4_epi32, "avx512f,avx512vl"] [_mm256_mask_extracti32x4_epi32, "avx512f,avx512vl"] [_mm256_maskz_extracti32x4_epi32, "avx512f,avx512vl"];
    __m256i, __m128i, u64, 4, 2, __mmask8;
    [_mm256_extracti64x2_epi64, "avx512dq,avx512vl"] [_mm256_mask_extracti64x2_epi64, "avx512dq,avx512vl"] [_mm256_maskz_extracti64x2_epi64, "avx512dq,avx512vl"];
    __m512, __m128, f32, 16, 4, __mmask8;
    [_mm512_extractf32x4_ps, "avx512f"] [_mm512_mask_extractf32x4_ps, "avx512f"] [_mm512_maskz_extractf32x4_ps, "avx512f"];
    __m512, __m256, f32, 16, 8, __mmask8;
    [_mm512_extractf32x8_ps, "avx512dq"] [_mm512_mask_extractf32x8_ps, "avx512dq"] [_mm512_maskz_extractf32x8_ps, "avx512dq"];
    __m512d, __m128d, f64, 8, 2, __mmask8;
    [_mm512_extractf64x2_pd, "avx512dq"] [_mm512_mask_extractf64x2_pd, "avx512dq"] [_mm512_maskz_extractf64x2_pd, "avx512dq"];
    __m512d, __m256d, f64, 8, 4, __mmask8;
    [_mm512_extractf64x4_pd, "avx512f"] [_mm512_mask_extractf64x4_pd, "avx512f"] [_mm512_maskz_extractf64x4_pd, "avx512f"];
    __m512i, __m128i, u32, 16, 4, __mmask8;
    [] [_mm512_mask_extracti32x4_epi32, "avx512f"] [_mm512_maskz_extracti32x4_epi32, "avx512f"];
    __m512i, __m256i, u32, 16, 8, __mmask8;
    [_mm512_extracti32x8_epi32, "avx512dq"] [_mm512_mask_extracti32x8_epi32, "avx512dq"] [_mm512_maskz_extracti32x8_epi32, "avx512dq"];
    __m512i, __m128i, u64, 8, 2, __mmask8;
    [_mm512_extracti64x2_epi64, "avx512dq"] [_mm512_mask_extracti64x2_epi64, "avx512dq"] [_mm512_maskz_extracti64x2_epi64, "avx512dq"];
    __m512i, __m256i, u64, 8, 4, __mmask8;
    [_mm512_extracti64x4_epi64, "avx512f"] [_mm512_mask_extracti64x4_epi64, "avx512f"] [_mm512_maskz_extracti64x4_epi64, "avx512f"];
}

insert_integer_lanes! {
    _mm256_insert_epi16, __m256i, u16, 16, i16, "avx";
    _mm256_insert_epi32, __m256i, i32, 8, i32, "avx";
    _mm256_insert_epi64, __m256i, i64, 4, i64, "avx";
    _mm256_insert_epi8, __m256i, u8, 32, i8, "avx";
    _mm_insert_epi16, __m128i, u16, 8, i32, "sse2";
    _mm_insert_epi32, __m128i, i32, 4, i32, "sse4.1";
    _mm_insert_epi64, __m128i, i64, 2, i64, "sse4.1";
    _mm_insert_epi8, __m128i, u8, 16, i32, "sse4.1";
}

insert_blocks! {
    __m256d, __m128d, f64, 4, 2, __mmask8;
    [_mm256_insertf128_pd, "avx"] [] [];
    __m256, __m128, f32, 8, 4, __mmask8;
    [_mm256_insertf128_ps, "avx"] [] [];
    __m256, __m128, f32, 8, 4, __mmask8;
    [_mm256_insertf32x4, "avx512f,avx512vl"] [_mm256_mask_insertf32x4, "avx512f,avx512vl"] [_mm256_maskz_insertf32x4, "avx512f,avx512vl"];
    __m256d, __m128d, f64, 4, 2, __mmask8;
    [_mm256_insertf64x2, "avx512dq,avx512vl"] [_mm256_mask_insertf64x2, "avx512dq,avx512vl"] [_mm256_maskz_insertf64x2, "avx512dq,avx512vl"];
    __m256i, __m128i, u64, 4, 2, __mmask8;
    [_mm256_inserti128_si256, "avx2"] [] [];
    __m256i, __m128i, u32, 8, 4, __mmask8;
    [_mm256_inserti32x4, "avx512f,avx512vl"] [_mm256_mask_inserti32x4, "avx512f,avx512vl"] [_mm256_maskz_inserti32x4, "avx512f,avx512vl"];
    __m256i, __m128i, u64, 4, 2, __mmask8;
    [_mm256_inserti64x2, "avx512dq,avx512vl"] [_mm256_mask_inserti64x2, "avx512dq,avx512vl"] [_mm256_maskz_inserti64x2, "avx512dq,avx512vl"];
    __m512, __m128, f32, 16, 4, __mmask16;
    [_mm512_insertf32x4, "avx512f"] [_mm512_mask_insertf32x4, "avx512f"] [_mm512_maskz_insertf32x4, "avx512f"];
    __m512, __m256, f32, 16, 8, __mmask16;
    [_mm512_insertf32x8, "avx512dq"] [_mm512_mask_insertf32x8, "avx512dq"] [_mm512_maskz_insertf32x8, "avx512dq"];
    __m512d, __m128d, f64, 8, 2, __mmask8;
    [_mm512_insertf64x2, "avx512dq"] [_mm512_mask_insertf64x2, "avx512dq"] [_mm512_maskz_insertf64x2, "avx512dq"];
    __m512d, __m256d, f64, 8, 4, __mmask8;
    [_mm512_insertf64x4, "avx512f"] [_mm512_mask_insertf64x4, "avx512f"] [_mm512_maskz_insertf64x4, "avx512f"];
    __m512i, __m128i, u32, 16, 4, __mmask16;
    [_mm512_inserti32x4, "avx512f"] [_mm512_mask_inserti32x4, "avx512f"] [_mm512_maskz_inserti32x4, "avx512f"];
    __m512i, __m256i, u32, 16, 8, __mmask16;
    [_mm512_inserti32x8, "avx512dq"] [_mm512_mask_inserti32x8, "avx512dq"] [_mm512_maskz_inserti32x8, "avx512dq"];
    __m512i, __m128i, u64, 8, 2, __mmask8;
    [_mm512_inserti64x2, "avx512dq"] [_mm512_mask_inserti64x2, "avx512dq"] [_mm512_maskz_inserti64x2, "avx512dq"];
    __m512i, __m256i, u64, 8, 4, __mmask8;
    [_mm512_inserti64x4, "avx512f"] [_mm512_mask_inserti64x4, "avx512f"] [_mm512_maskz_inserti64x4, "avx512f"];
}

#[target_feature(enable = "sse4a")]
pub fn _mm_extract_si64(mut x: __m128i, y: __m128i) -> __m128i {
    // SAFETY: EXTRQ reads XMM1 and updates XMM0.
    unsafe {
        asm!(".byte 0x66, 0x0f, 0x79, 0xc1", inout("xmm0") x, in("xmm1") y,
            options(nomem, nostack, preserves_flags));
    }
    x
}

#[target_feature(enable = "sse4a")]
#[rustc_legacy_const_generics(1, 2)]
pub fn _mm_extracti_si64<const LEN: i32, const IDX: i32>(mut x: __m128i) -> __m128i {
    const {
        assert!(LEN >= 0 && LEN < 64 && IDX >= 0 && IDX < 64);
        assert!((LEN == 0 && IDX == 0) || (LEN != 0 && LEN + IDX <= 64));
    }
    // SAFETY: EXTRQ updates the declared XMM0 operand with the given immediates.
    unsafe {
        asm!(".byte 0x66, 0x0f, 0x78, 0xc0, {len}, {idx}",
            len = const LEN, idx = const IDX, inout("xmm0") x,
            options(nomem, nostack, preserves_flags));
    }
    x
}

#[target_feature(enable = "sse4a")]
pub fn _mm_insert_si64(mut x: __m128i, y: __m128i) -> __m128i {
    // SAFETY: INSERTQ reads XMM1 and updates XMM0.
    unsafe {
        asm!(".byte 0xf2, 0x0f, 0x79, 0xc1", inout("xmm0") x, in("xmm1") y,
            options(nomem, nostack, preserves_flags));
    }
    x
}

#[target_feature(enable = "sse4a")]
#[rustc_legacy_const_generics(2, 3)]
pub fn _mm_inserti_si64<const LEN: i32, const IDX: i32>(mut x: __m128i, y: __m128i) -> __m128i {
    const {
        assert!(LEN >= 0 && LEN < 64 && IDX >= 0 && IDX < 64);
        assert!((LEN == 0 && IDX == 0) || (LEN != 0 && LEN + IDX <= 64));
    }
    // SAFETY: INSERTQ reads XMM1 and updates XMM0 with the given immediates.
    unsafe {
        asm!(".byte 0xf2, 0x0f, 0x78, 0xc1, {len}, {idx}",
            len = const LEN, idx = const IDX, inout("xmm0") x, in("xmm1") y,
            options(nomem, nostack, preserves_flags));
    }
    x
}
