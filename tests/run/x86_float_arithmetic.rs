#[cfg(target_arch = "x86_64")]
fn main() {
    use core::arch::x86_64::*;
    // SAFETY: the x86-64 baseline provides SSE2.
    let (packed, scalar, double): ([f32; 4], [f32; 4], [f64; 2]) = unsafe {
        let a = _mm_setr_ps(1.5, -0.0, 4.0, 8.0);
        let b = _mm_setr_ps(2.0, 1.0, 3.0, 4.0);
        let packed = core::mem::transmute(_mm_add_ps(_mm_mul_ps(a, b), _mm_set1_ps(1.0)));
        let scalar = core::mem::transmute(_mm_sub_ss(a, b));
        let double =
            core::mem::transmute(_mm_div_pd(_mm_setr_pd(6.0, -0.0), _mm_setr_pd(2.0, 1.0)));
        (packed, scalar, double)
    };
    assert_eq!(packed, [4.0, 1.0, 13.0, 33.0]);
    assert_eq!(scalar[0], -0.5);
    assert_eq!(scalar[1].to_bits(), (-0.0f32).to_bits());
    assert_eq!(scalar[2..], [4.0, 8.0]);
    assert_eq!(double[0], 3.0);
    assert_eq!(double[1].to_bits(), (-0.0f64).to_bits());

    // SAFETY: SSE2 is available, and the conversions preserve all possible lane bits.
    let logical: [u32; 4] = unsafe {
        let a: __m128 = core::mem::transmute([0x8000_0000u32, 0x7fc0_0042, 0, u32::MAX]);
        let b: __m128 = core::mem::transmute([u32::MAX, 0x7fff_ffff, 0x8000_0000, u32::MAX]);
        core::mem::transmute(_mm_andnot_ps(a, b))
    };
    assert_eq!(logical, [0x7fff_ffff, 0x003f_ffbd, 0x8000_0000, 0]);

    if std::is_x86_feature_detected!("sse4.1") {
        // SAFETY: SSE4.1 also provides SSE3, and both arrays contain all four lanes.
        unsafe {
            let a = _mm_setr_ps(1.0, 2.0, 3.0, 4.0);
            let b = _mm_setr_ps(10.0, 20.0, 30.0, 40.0);
            let alternating: [f32; 4] = core::mem::transmute(_mm_addsub_ps(a, b));
            let dots: [f32; 4] = core::mem::transmute(_mm_dp_ps(a, b, 0xb5));
            assert_eq!(alternating, [-9.0, 22.0, -27.0, 44.0]);
            assert_eq!(dots, [210.0, 0.0, 210.0, 0.0]);
            println!("{alternating:?} {dots:?}");
        }
    }

    // SAFETY: SSE2 is available, and each conversion preserves a full vector's bits.
    unsafe {
        let a = _mm_setr_ps(0.0, -0.0, 5.0, f32::from_bits(0x7fc0_0021));
        let b = _mm_setr_ps(-0.0, 0.0, f32::from_bits(0x7fc0_0042), 2.0);
        let lowest: [u32; 4] = core::mem::transmute(_mm_min_ps(a, b));
        let highest: [u32; 4] = core::mem::transmute(_mm_max_ps(a, b));
        assert_eq!(lowest, [0x8000_0000, 0, 0x7fc0_0042, 2.0f32.to_bits()]);
        assert_eq!(highest, lowest);

        let root: [f32; 4] =
            core::mem::transmute(_mm_sqrt_ps(_mm_setr_ps(-0.0, 4.0, 9.0, f32::INFINITY)));
        let scalar_root: [f64; 2] =
            core::mem::transmute(_mm_sqrt_sd(_mm_setr_pd(2.0, 7.0), _mm_setr_pd(81.0, -1.0)));
        assert_eq!(root[0].to_bits(), (-0.0f32).to_bits());
        assert_eq!(&root[1..], &[2.0, 3.0, f32::INFINITY]);
        assert_eq!(scalar_root, [9.0, 7.0]);

        let x = _mm_setr_ps(3.0, 11.0, 37.0, -0.0);
        let reciprocals: [u32; 4] = core::mem::transmute(_mm_rcp_ps(x));
        let scalar: [u32; 4] = core::mem::transmute(_mm_rsqrt_ss(x));
        assert_eq!(&scalar[1..], &[11.0f32.to_bits(), 37.0f32.to_bits(), 0x8000_0000]);
        println!("{reciprocals:?} {scalar:?}");
    }

    if std::is_x86_feature_detected!("avx512f") {
        // SAFETY: AVX-512F was detected.
        let lanes: [f32; 16] = unsafe {
            core::mem::transmute(_mm512_maskz_add_ps(
                0b101,
                _mm512_set1_ps(1.0),
                _mm512_set1_ps(2.0),
            ))
        };
        assert_eq!(lanes[..4], [3.0, 0.0, 3.0, 0.0]);
        // SAFETY: AVX-512F was detected and the arrays cover every lane.
        unsafe {
            let mut summands = [0.0f32; 16];
            summands[0] = 1.0e20;
            summands[1] = 1.0;
            summands[8] = -1.0e20;
            assert_eq!(_mm512_reduce_add_ps(core::mem::transmute(summands)), 1.0);
            assert_eq!(_mm512_mask_reduce_mul_pd(0, _mm512_set1_pd(7.0)), 1.0);
            assert_eq!(_mm512_mask_reduce_min_ps(1, _mm512_set1_ps(f32::INFINITY)), f32::MAX);
            assert_eq!(_mm512_mask_reduce_max_pd(1, _mm512_set1_pd(f64::NEG_INFINITY)), f64::MIN);
        }
    }
    println!("{packed:?} {scalar:?} {double:?}");
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
