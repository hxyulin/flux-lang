#[cfg(target_arch = "x86_64")]
fn main() {
    if std::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is available.
        unsafe { gather_floats() };
    }
    if std::is_x86_feature_detected!("avx512f") {
        // SAFETY: AVX-512F is available.
        unsafe { scatter_words() };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn gather_floats() {
    use core::{arch::x86_64::*, mem::transmute};

    let input = [11.0f32, 22.0, 33.0, 44.0];
    let base = input.as_ptr().wrapping_add(1);
    // SAFETY: every loaded lane is within input, and each conversion preserves
    // the initialized 128-bit representation.
    unsafe {
        let indices = transmute::<[i64; 2], __m128i>([-1, 2]);
        let result: [f32; 4] = transmute(_mm_i64gather_ps::<4>(base, indices));
        assert_eq!(result, [11.0, 44.0, 0.0, 0.0]);

        let indices = transmute::<[i64; 2], __m128i>([-1, i64::MAX]);
        let mask = _mm_setr_ps(-0.0, 1.0, -1.0, -1.0);
        let result: [f32; 4] =
            transmute(_mm_mask_i64gather_ps(_mm_set1_ps(7.0), base, indices, mask, 4));
        assert_eq!(result, [11.0, 7.0, 0.0, 0.0]);
        println!("{result:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
fn scatter_words() {
    use core::{arch::x86_64::*, mem::transmute};

    let mut storage = [10, 20, 30, 40, 50];
    let base = storage.as_mut_ptr().wrapping_add(2);
    let mut offsets = [i32::MAX; 16];
    offsets[0] = -2;
    offsets[2] = 2;
    // SAFETY: the selected offsets lie within storage, and the zero mask
    // never accesses the null address.
    unsafe {
        let offsets = transmute::<[i32; 16], __m512i>(offsets);
        let mut values = [0; 16];
        values[0] = 101;
        values[2] = 303;
        let values = transmute::<[i32; 16], __m512i>(values);
        _mm512_mask_i32scatter_epi32::<4>(base, 5, offsets, values);
        _mm512_mask_i32scatter_epi32::<4>(core::ptr::null_mut(), 0, offsets, values);
        assert_eq!(storage, [101, 20, 30, 40, 303]);
        let fallback = _mm512_set1_epi32(77);
        let result: [i32; 16] = transmute(_mm512_mask_i32gather_epi32::<4>(fallback, 5, offsets, base));
        assert_eq!(&result[..4], &[101, 77, 303, 77]);
        assert_eq!(&result[4..], &[77; 12]);
        println!("{storage:?}");
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
