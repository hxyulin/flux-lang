#[cfg(target_arch = "x86_64")]
fn main() {
    if std::is_x86_feature_detected!("sse4.1") {
        // SAFETY: SSE4.1 is available.
        unsafe { rounding() };
    }
    if std::is_x86_feature_detected!("avx512f") {
        // SAFETY: AVX-512F is available.
        unsafe {
            exponent_and_mantissa();
            embedded_rounding();
            fixups();
        }
    }
    if std::is_x86_feature_detected!("avx512dq") {
        // SAFETY: AVX-512DQ is available.
        unsafe { range_reduce() };
    }
    if std::is_x86_feature_detected!("avx512vl") {
        // SAFETY: AVX-512VL and its AVX-512F prerequisite are available.
        unsafe { short_vector_scaling() };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
fn rounding() {
    use core::{arch::x86_64::*, mem::transmute};

    // SAFETY: the arrays hold the complete initialized vector bits.
    unsafe {
        let value = _mm_setr_ps(1.5, 2.5, -2.5, -0.0);
        let nearest: [f32; 4] = transmute(_mm_round_ps(value, _MM_FROUND_TO_NEAREST_INT));
        let down: [f32; 4] = transmute(_mm_floor_ps(value));
        let up: [f32; 4] = transmute(_mm_ceil_ps(value));
        assert_eq!(&nearest[..3], &[2.0, 2.0, -2.0]);
        assert_eq!(&down[..3], &[1.0, 2.0, -3.0]);
        assert_eq!(&up[..3], &[2.0, 3.0, -2.0]);
        assert_eq!(nearest[3].to_bits(), (-0.0f32).to_bits());
        let high: [f64; 2] = transmute(_mm_floor_sd(_mm_setr_pd(1.5, 31.0), _mm_set_sd(-1.25)));
        assert_eq!(high, [-2.0, 31.0]);
        println!("{nearest:?} {down:?} {up:?} {high:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
fn exponent_and_mantissa() {
    use core::{arch::x86_64::*, mem::transmute};

    // SAFETY: each array and vector has the same initialized layout.
    unsafe {
        let mut elements = [0.0f32; 16];
        elements[..4].copy_from_slice(&[0.0, 0.25, -8.0, f32::INFINITY]);
        let exponent: [f32; 16] = transmute(_mm512_maskz_getexp_ps(0xf, transmute(elements)));
        assert_eq!(&exponent[..4], &[f32::NEG_INFINITY, -2.0, 3.0, f32::INFINITY]);
        assert_eq!(&exponent[4..], &[0.0; 12]);

        let a = _mm_setr_ps(0.0, 31.0, 37.0, 41.0);
        let b = _mm_set_ss(-6.0);
        let mantissa: [f32; 4] = transmute(_mm_getmant_ss(a, b, _MM_MANT_NORM_1_2, _MM_MANT_SIGN_ZERO));
        assert_eq!(mantissa, [1.5, 31.0, 37.0, 41.0]);
        let mantissa_sae: [f32; 4] = transmute(_mm_getmant_round_ss(
            a, b, _MM_MANT_NORM_1_2, _MM_MANT_SIGN_ZERO, 12,
        ));
        let exponent_sae: [f32; 4] = transmute(_mm_getexp_round_ss::<_MM_FROUND_NO_EXC>(a, b));
        assert_eq!(mantissa_sae, mantissa);
        assert_eq!(exponent_sae, [2.0, 31.0, 37.0, 41.0]);

        let value = _mm_setr_pd(3.5, 31.0);
        let rounded: [f64; 2] = transmute(_mm_roundscale_sd::<16>(value, _mm_set_sd(1.75)));
        let rounded_sae: [f64; 2] = transmute(_mm_roundscale_round_sd::<16, 12>(value, _mm_set_sd(1.75)));
        let reciprocal: [f64; 2] = transmute(_mm_rcp14_sd(value, _mm_set_sd(-0.0)));
        let masked: [f64; 2] = transmute(_mm_maskz_rsqrt14_sd(0xfe, value, _mm_set_sd(-1.0)));
        assert_eq!(rounded, [2.0, 31.0]);
        assert_eq!(rounded_sae, rounded);
        assert_eq!(reciprocal, [f64::NEG_INFINITY, 31.0]);
        assert_eq!(masked, [0.0, 31.0]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512dq")]
fn range_reduce() {
    use core::{arch::x86_64::*, mem::transmute};

    // SAFETY: the array holds two initialized lanes.
    unsafe {
        let a = _mm_setr_pd(0.0, 3.0);
        let b = _mm_set_sd(1.25);
        let result: [f64; 2] = transmute(_mm_reduce_sd::<16>(a, b));
        let suppressed: [f64; 2] = transmute(_mm_reduce_round_sd(a, b, 16, _MM_FROUND_NO_EXC));
        let selected: [f64; 2] = transmute(_mm_range_round_sd::<5, _MM_FROUND_NO_EXC>(
            _mm_setr_pd(-4.0, 11.0), _mm_set_sd(3.0),
        ));
        assert_eq!(result, [0.25, 3.0]);
        assert_eq!(suppressed, result);
        assert_eq!(selected, [3.0, 11.0]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
fn fixups() {
    use core::{arch::x86_64::*, mem::transmute};

    // SAFETY: the arrays cover the complete initialized vector layouts.
    unsafe {
        let a = _mm_setr_ps(2.0, 3.0, 5.0, 7.0);
        let b = _mm_setr_ps(11.0, 13.0, 17.0, 19.0);
        let keep_a: [f32; 4] = transmute(_mm_fixupimm_round_ss::<0, 12>(a, b, _mm_setzero_si128()));
        let take_b: [f32; 4] = transmute(_mm_fixupimm_ss(a, b, _mm_set1_epi32(0x1111_1111), 0));
        let masked: [f32; 4] = transmute(_mm_maskz_fixupimm_ss::<0>(0xfe, a, b, _mm_setzero_si128()));
        assert_eq!(keep_a, [2.0, 13.0, 17.0, 19.0]);
        assert_eq!(take_b, [11.0, 13.0, 17.0, 19.0]);
        assert_eq!(masked, [0.0, 13.0, 17.0, 19.0]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl")]
fn short_vector_scaling() {
    use core::{arch::x86_64::*, mem::transmute};

    let a = _mm_setr_pd(3.0, 5.0);
    let b = _mm_setr_pd(-0.25, 2.5);
    // SAFETY: the array holds two initialized lanes.
    let result: [f64; 2] = unsafe { transmute(_mm_mask_scalef_pd(_mm_set1_pd(10.0), 1, a, b)) };
    assert_eq!(result, [1.5, 10.0]);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
fn embedded_rounding() {
    use core::{arch::x86_64::*, mem::transmute};

    const NEAREST: i32 = _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC;
    const DOWN: i32 = _MM_FROUND_TO_NEG_INF | _MM_FROUND_NO_EXC;
    const UP: i32 = _MM_FROUND_TO_POS_INF | _MM_FROUND_NO_EXC;
    let a = _mm_setr_ps(1.0, 9.0, 11.0, 13.0);
    let half_ulp = f32::from_bits(0x3380_0000);

    // SAFETY: the arrays preserve the complete initialized register values.
    unsafe {
        let nearest: [f32; 4] = transmute(_mm_add_round_ss(a, _mm_set_ss(half_ulp), NEAREST));
        let up: [f32; 4] = transmute(_mm_add_round_ss::<UP>(a, _mm_set_ss(half_ulp)));
        assert_eq!(nearest, [1.0, 9.0, 11.0, 13.0]);
        assert_eq!(up[0].to_bits(), 1.0f32.to_bits() + 1);
        assert_eq!(&up[1..], &nearest[1..]);

        let a = _mm_setr_pd(0.0, 19.0);
        let down: [f64; 2] = transmute(_mm_sqrt_round_sd::<DOWN>(a, _mm_set_sd(2.0)));
        let up: [f64; 2] = transmute(_mm_sqrt_round_sd::<UP>(a, _mm_set_sd(2.0)));
        assert_eq!(up[0].to_bits(), down[0].to_bits() + 1);
        assert_eq!(down[1], 19.0);

        let packed: [f32; 16] = transmute(_mm512_maskz_add_round_ps::<UP>(
            1, _mm512_set1_ps(1.0), _mm512_set1_ps(half_ulp),
        ));
        assert_eq!(packed[0].to_bits(), 1.0f32.to_bits() + 1);
        assert_eq!(&packed[1..], &[0.0; 15]);
        let min: [u64; 2] = transmute(_mm_min_round_sd::<_MM_FROUND_NO_EXC>(
            a, _mm_set_sd(f64::from_bits(0x7ff8_0000_0000_002a)),
        ));
        assert_eq!(min, [0x7ff8_0000_0000_002a, 19.0f64.to_bits()]);
        let scaled: [f64; 8] = transmute(_mm512_maskz_scalef_round_pd::<NEAREST>(
            0x81, _mm512_set1_pd(3.0), _mm512_set1_pd(-1.25),
        ));
        assert_eq!(scaled, [0.75, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.75]);
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
