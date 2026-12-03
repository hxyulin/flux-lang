#[cfg(target_arch = "x86_64")]
fn main() {
    if std::is_x86_feature_detected!("fma") {
        // SAFETY: FMA is available.
        unsafe { single_rounding() };
    }
    if std::is_x86_feature_detected!("avx512f") {
        // SAFETY: AVX-512F is available.
        unsafe {
            scalar_masks();
            embedded_rounding();
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "fma")]
fn single_rounding() {
    use core::{arch::x86_64::*, mem::transmute};

    // SAFETY: the arrays preserve all bits of the initialized vector results.
    unsafe {
        let a = _mm_set_ss(f32::from_bits(0x3f80_0001));
        let b = a;
        let c = _mm_set_ss(f32::from_bits(0xbf80_0002));
        let rounded: [u32; 4] = transmute(_mm_fmadd_ss(a, b, c));
        assert_eq!(rounded[0], 0x2880_0000);

        let a = _mm_set1_ps(2.0);
        let b = _mm_set1_ps(3.0);
        let c = _mm_setr_ps(1.0, 2.0, 3.0, 4.0);
        let addsub: [f32; 4] = transmute(_mm_fmaddsub_ps(a, b, c));
        let subadd: [f32; 4] = transmute(_mm_fmsubadd_ps(a, b, c));
        assert_eq!(addsub, [5.0, 8.0, 3.0, 10.0]);
        assert_eq!(subadd, [7.0, 4.0, 9.0, 2.0]);
        println!("{rounded:?} {addsub:?} {subadd:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
fn scalar_masks() {
    use core::{arch::x86_64::*, mem::transmute};

    let a = _mm_setr_pd(2.0, 7.0);
    let b = _mm_setr_pd(3.0, 11.0);
    let c = _mm_setr_pd(5.0, 13.0);
    // SAFETY: each double array and vector has the same initialized bits.
    unsafe {
        let ordinary: [f64; 2] = transmute(_mm_fmadd_sd(a, b, c));
        let third: [f64; 2] = transmute(_mm_mask3_fmadd_sd(a, b, c, 1));
        let merged: [f64; 2] = transmute(_mm_mask3_fmadd_sd(a, b, c, 0xfe));
        let zero: [f64; 2] = transmute(_mm_maskz_fmadd_sd(0xfe, a, b, c));
        assert_eq!(ordinary, [11.0, 7.0]);
        assert_eq!(third, [11.0, 13.0]);
        assert_eq!(merged, [5.0, 13.0]);
        assert_eq!(zero, [0.0, 7.0]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
fn embedded_rounding() {
    use core::{arch::x86_64::*, mem::transmute};

    const NEAREST: i32 = _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC;
    const UP: i32 = _MM_FROUND_TO_POS_INF | _MM_FROUND_NO_EXC;
    let a = _mm_setr_pd(1.0, 9.0);
    let c = _mm_setr_pd(f64::from_bits(0x3ca0_0000_0000_0000), 17.0);

    // SAFETY: the result arrays preserve the complete initialized registers.
    unsafe {
        let nearest: [f64; 2] = transmute(_mm_fmadd_round_sd::<NEAREST>(a, a, c));
        let up: [f64; 2] = transmute(_mm_mask3_fmadd_round_sd(a, a, c, 1, UP));
        let disabled: [f64; 2] = transmute(_mm_mask3_fmadd_round_sd::<UP>(a, a, c, 0xfe));
        assert_eq!(nearest, [1.0, 9.0]);
        assert_eq!(up[0].to_bits(), 1.0f64.to_bits() + 1);
        assert_eq!(up[1], 17.0);
        assert_eq!(disabled, [f64::from_bits(0x3ca0_0000_0000_0000), 17.0]);

        let packed: [f32; 16] = transmute(_mm512_maskz_fmaddsub_round_ps::<NEAREST>(
            3, _mm512_set1_ps(2.0), _mm512_set1_ps(3.0), _mm512_set1_ps(1.0),
        ));
        assert_eq!(&packed[..2], &[5.0, 7.0]);
        assert_eq!(&packed[2..], &[0.0; 14]);
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
