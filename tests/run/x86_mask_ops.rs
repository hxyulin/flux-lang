#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512dq,avx512bw")]
fn mask_examples() -> (u8, u8, u16, u64) {
    use core::arch::x86_64::*;
    let mut flag = 0u8;
    // SAFETY: the target features are enabled and the output points to a live byte.
    let zero = unsafe { _ktest_mask8_u8(0b1000, 0b0011, &raw mut flag) };
    let wrapped = _kadd_mask8(250, 48);
    assert_eq!(wrapped, 42);
    assert_eq!(_kshiftri_mask16::<2>(168), 42);
    assert_eq!(_kshiftli_mask64::<64>(1), 0);
    let unpacked = _mm512_kunpackb(1, 2);
    let packed = _mm512_kunpackd(17, 42);
    let expanded = _mm512_movm_epi8(1 << 63);
    assert_eq!(_mm512_movepi8_mask(expanded), 1 << 63);
    // SAFETY: the array has the complete initialized vector layout.
    let bytes: [i8; 64] = unsafe { core::mem::transmute(expanded) };
    assert_eq!(&bytes[..63], &[0; 63]);
    assert_eq!(bytes[63], -1);
    (zero, flag, unpacked, packed)
}

#[cfg(target_arch = "x86_64")]
fn main() {
    use core::{arch::x86_64::*, mem::transmute};

    // SAFETY: SSE is available and the array preserves all four floating-point lane bits.
    let signs = unsafe {
        let value = transmute::<[u32; 4], __m128>([0x8000_0000, 0x7fc0_0071, 0xffc0_0007, 0]);
        _mm_movemask_ps(value)
    };
    assert_eq!(signs, 0b0101);
    println!("{signs}");

    if std::is_x86_feature_detected!("sse4.1") {
        // SAFETY: SSE4.1 is present, and each input is one initialized vector.
        unsafe {
            let value = transmute::<[u64; 2], __m128i>([0x55, 1 << 63]);
            let mixed = transmute::<[u64; 2], __m128i>([0x0f, 1 << 63]);
            let disjoint = transmute::<[u64; 2], __m128i>([0xaa, 0]);
            assert_eq!(_mm_testnzc_si128(value, mixed), 1);
            assert_eq!(_mm_test_mix_ones_zeros(value, mixed), 1);
            assert_eq!(_mm_test_all_zeros(value, disjoint), 1);
            assert_eq!(_mm_testc_si128(value, mixed), 0);
            assert_eq!(_mm_test_all_ones(transmute([u64::MAX; 2])), 1);
            assert_eq!(_mm_test_all_ones(value), 0);
        }
    }
    if std::is_x86_feature_detected!("avx") {
        // SAFETY: AVX is present, and all four floating-point lanes have valid bit patterns.
        unsafe {
            let finite = transmute::<[u32; 4], __m128>([7; 4]);
            let mixed = transmute::<[u32; 4], __m128>([0x8000_0000, 7, 0, 0]);
            assert_eq!(_mm_testz_ps(finite, mixed), 1);
            assert_eq!(_mm_testc_ps(finite, mixed), 0);
        }
    }
    if std::is_x86_feature_detected!("avx512f")
        && std::is_x86_feature_detected!("avx512dq")
        && std::is_x86_feature_detected!("avx512bw")
    {
        // SAFETY: all features required by mask_examples were detected.
        println!("{:?}", unsafe { mask_examples() });
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
