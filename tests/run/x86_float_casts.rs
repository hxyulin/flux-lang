#[cfg(target_arch = "x86_64")]
fn main() {
    use core::arch::x86_64::*;
    // SAFETY: x86-64 guarantees SSE and SSE2.
    unsafe {
        let original = [0x7fc0_1234u32, 0x8000_0000, 0x3f80_0000, 0];
        let value: __m128 = core::mem::transmute(original);
        let round_trip = _mm_castsi128_ps(_mm_castpd_si128(_mm_castps_pd(value)));
        let bits: [u32; 4] = core::mem::transmute(round_trip);
        assert_eq!(bits, original);
        println!("{bits:x?}");
    }
    if std::is_x86_feature_detected!("avx") {
        // SAFETY: AVX was detected. The cast preserves the low lanes.
        unsafe {
            let value = _mm_setr_ps(1.0, 2.0, 3.0, 4.0);
            let extended = _mm256_zextps128_ps256(value);
            let lanes: [f32; 8] = core::mem::transmute(extended);
            assert_eq!(lanes, [1.0, 2.0, 3.0, 4.0, 0.0, 0.0, 0.0, 0.0]);
            let narrowed = _mm256_castps256_ps128(_mm256_castps128_ps256(value));
            let lanes: [f32; 4] = core::mem::transmute(narrowed);
            assert_eq!(lanes, [1.0, 2.0, 3.0, 4.0]);
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
