#[cfg(target_arch = "x86_64")]
fn main() {
    if std::is_x86_feature_detected!("avx512fp16") {
        // SAFETY: AVX-512FP16 is available.
        unsafe {
            scalar_and_wide();
            fused();
            complex_pairs();
            packed_conversions();
            scalar_conversions();
            compare_masks();
        }
        if std::is_x86_feature_detected!("avx512vl") {
            // SAFETY: AVX-512FP16 and AVX-512VL are both available.
            unsafe { short_vectors() };
        }
    }
    if std::is_x86_feature_detected!("avx512bf16") && std::is_x86_feature_detected!("avx512vl") {
        // SAFETY: both BF16 and its short-vector instructions are available.
        unsafe { bfloat() };
    }
    if std::is_x86_feature_detected!("avxneconvert") {
        // SAFETY: AVX-NE-CONVERT is available.
        unsafe { memory_conversions() };
    }
    if std::is_x86_feature_detected!("f16c") {
        // SAFETY: F16C is available.
        unsafe { legacy_conversions() };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "f16c")]
fn legacy_conversions() {
    use core::{arch::x86_64::*, mem::transmute};

    let a = _mm_setr_ps(1.0, -0.0, -2.5, f32::INFINITY);
    let halves = _mm_cvtps_ph(a, _MM_FROUND_TO_NEAREST_INT);
    // SAFETY: the arrays contain the complete initialized vectors.
    unsafe {
        let lanes: [u16; 8] = transmute(halves);
        let round_trip: [f32; 4] = transmute(_mm_cvtph_ps(halves));
        assert_eq!(lanes, [0x3c00, 0x8000, 0xc100, 0x7c00, 0, 0, 0, 0]);
        assert_eq!(round_trip, [1.0, -0.0, -2.5, f32::INFINITY]);
        assert_eq!(round_trip[1].to_bits(), 0x8000_0000);
        println!("{lanes:?} {round_trip:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512bf16,avx512vl")]
fn bfloat() {
    use core::{arch::x86_64::*, mem::transmute};

    // SAFETY: these arrays contain exactly the initialized lanes of each vector.
    unsafe {
        let midpoint = _mm_setr_ps(
            -0.0, f32::from_bits(0x3f80_8000), f32::from_bits(0x3f81_8000), f32::from_bits(0x7f80_0001),
        );
        let halfway: [u16; 8] = transmute(_mm_cvtneps_pbh(midpoint));
        assert_eq!(halfway, [0x8000, 0x3f80, 0x3f82, 0x7fc0, 0, 0, 0, 0]);
        let a = _mm_set1_ps(1.0);
        let b = _mm_set1_ps(2.0);
        let pair: [u16; 8] = transmute(_mm_cvtne2ps_pbh(a, b));
        assert_eq!(pair, [0x4000, 0x4000, 0x4000, 0x4000, 0x3f80, 0x3f80, 0x3f80, 0x3f80]);
        let dot: [f32; 4] = transmute(_mm_maskz_dpbf16_ps(5, b, transmute([0x3f80u16; 8]), transmute([0x4000u16; 8])));
        assert_eq!(dot, [6.0, 0.0, 6.0, 0.0]);
        let widened: [f32; 4] = transmute(_mm_cvtpbh_ps(transmute(pair)));
        assert_eq!(widened, [2.0; 4]);
        println!("{halfway:?} {pair:?} {dot:?} {widened:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avxneconvert")]
fn memory_conversions() {
    use core::{arch::x86_64::*, mem::transmute};

    // SAFETY: the vector addresses are live and contain a full vector each.
    unsafe {
        let bf = transmute([0x3f80u16, 0x4000, 0x4040, 0x4080, 0x40a0, 0x40c0, 0x40e0, 0x4100]);
        let fp = transmute([0x3c00u16, 0x4000, 0x4200, 0x4400, 0x4500, 0x4600, 0x4700, 0x4800]);
        let even: [f32; 4] = transmute(_mm_cvtneebf16_ps(&raw const bf));
        let odd: [f32; 4] = transmute(_mm_cvtneoph_ps(&raw const fp));
        let narrow: [u16; 8] = transmute(_mm_cvtneps_avx_pbh(_mm_set1_ps(3.0)));
        assert_eq!(even, [1.0, 3.0, 5.0, 7.0]);
        assert_eq!(odd, [2.0, 4.0, 6.0, 8.0]);
        assert_eq!(narrow, [0x4040, 0x4040, 0x4040, 0x4040, 0, 0, 0, 0]);
        println!("{even:?} {odd:?} {narrow:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512fp16")]
fn scalar_and_wide() {
    use core::{arch::x86_64::*, mem::transmute};

    const UP: i32 = _MM_FROUND_TO_POS_INF | _MM_FROUND_NO_EXC;
    // SAFETY: initialized binary16 lanes accept every 16-bit pattern.
    unsafe {
        let a = transmute([0x3c00u16, 0x4000, 3, 4, 5, 6, 7, 8]);
        let b = transmute([0x1000u16; 8]);
        let upper: [u16; 8] = transmute(_mm_add_round_sh(a, b, UP));
        let masked: [u16; 8] = transmute(_mm_maskz_add_round_sh::<UP>(0xfe, a, b));
        let moved: [u16; 8] = transmute(_mm_move_sh(a, b));
        assert_eq!(upper, [0x3c01, 0x4000, 3, 4, 5, 6, 7, 8]);
        assert_eq!(masked, [0, 0x4000, 3, 4, 5, 6, 7, 8]);
        assert_eq!(moved, [0x1000, 0x4000, 3, 4, 5, 6, 7, 8]);

        let a = transmute([0x3c00u16; 32]);
        let b = transmute([0x1000u16; 32]);
        let mask = 0x8000_0001;
        let source = transmute([0x3800u16; 32]);
        let round: [u16; 32] = transmute(_mm512_mask_add_round_ph(source, mask, a, b, UP));
        assert_eq!(round[0], 0x3c01);
        assert_eq!(round[31], 0x3c01);
        assert_eq!(&round[1..31], &[0x3800; 30]);
        let root: [u16; 32] = transmute(_mm512_maskz_sqrt_ph(mask, transmute([0x4400u16; 32])));
        assert_eq!(root[0], 0x4000);
        assert_eq!(root[31], 0x4000);
        assert_eq!(&root[1..31], &[0; 30]);
        let reduced: [u16; 32] = transmute(_mm512_maskz_reduce_round_ph::<16, _MM_FROUND_NO_EXC>(
            mask, transmute([0x3d00u16; 32]),
        ));
        assert_eq!(reduced[0], 0x3400);
        assert_eq!(reduced[31], 0x3400);
        assert_eq!(&reduced[1..31], &[0; 30]);

        let base = transmute([0x3c00u16, 0x4000, 3, 4, 5, 6, 7, 8]);
        let mantissa: [u16; 8] = transmute(_mm_getmant_round_sh(
            base, transmute([0xc600u16; 8]), _MM_MANT_NORM_1_2, _MM_MANT_SIGN_ZERO, _MM_FROUND_NO_EXC,
        ));
        assert_eq!(mantissa, [0x3e00, 0x4000, 3, 4, 5, 6, 7, 8]);
        println!("{upper:?} {round:?} {root:?} {reduced:?} {mantissa:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512fp16")]
fn fused() {
    use core::{arch::x86_64::*, mem::transmute};

    // SAFETY: initialized binary16 lanes accept every 16-bit pattern.
    unsafe {
        let a = transmute([0x4000u16; 32]);
        let b = transmute([0x4200u16; 32]);
        let c = transmute([0x4400u16; 32]);
        let mask = 0x8000_0001;
        let alternating: [u16; 32] = transmute(_mm512_fmaddsub_ph(a, b, c));
        assert_eq!(&alternating[..4], &[0x4000, 0x4900, 0x4000, 0x4900]);
        let merge: [u16; 32] = transmute(_mm512_mask3_fmadd_round_ph(a, b, c, mask, _MM_FROUND_NO_EXC));
        assert_eq!(merge[0], 0x4900);
        assert_eq!(merge[31], 0x4900);
        assert_eq!(&merge[1..31], &[0x4400; 30]);
        let negate: [u16; 32] = transmute(_mm512_maskz_fnmsub_round_ph::<_MM_FROUND_NO_EXC>(mask, a, b, c));
        assert_eq!(negate[0], 0xc900);
        assert_eq!(negate[31], 0xc900);
        assert_eq!(&negate[1..31], &[0; 30]);

        let a = transmute([0x4000u16, 11, 12, 13, 14, 15, 16, 17]);
        let b = transmute([0x4200u16; 8]);
        let c = transmute([0x4400u16, 21, 22, 23, 24, 25, 26, 27]);
        let scalar: [u16; 8] = transmute(_mm_mask3_fnmadd_sh(a, b, c, 1));
        let clear: [u16; 8] = transmute(_mm_maskz_fmadd_sh(0xfe, a, b, c));
        assert_eq!(scalar, [0xc000, 21, 22, 23, 24, 25, 26, 27]);
        assert_eq!(clear, [0, 11, 12, 13, 14, 15, 16, 17]);
        println!("{alternating:?} {merge:?} {negate:?} {scalar:?} {clear:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512fp16")]
fn complex_pairs() {
    use core::{arch::x86_64::*, mem::transmute};

    // SAFETY: initialized binary16 lanes accept every 16-bit pattern.
    unsafe {
        let a = transmute([0x3c00u16, 0x4000, 3, 4, 5, 6, 7, 8]);
        let b = transmute([0x4200u16, 0x4400, 0, 0, 0, 0, 0, 0]);
        let c = transmute([0x3c00u16, 0x4200, 11, 12, 13, 14, 15, 16]);
        let mul: [u16; 8] = transmute(_mm_mul_sch(a, b));
        let conjugate: [u16; 8] = transmute(_mm_fcmul_sch(a, b));
        let fused: [u16; 8] = transmute(_mm_mask3_fcmadd_round_sch::<_MM_FROUND_NO_EXC>(a, b, c, 1));
        assert_eq!(mul, [0xc500, 0x4900, 3, 4, 5, 6, 7, 8]);
        assert_eq!(conjugate, [0x4980, 0x4000, 3, 4, 5, 6, 7, 8]);
        assert_eq!(fused, [0x4a00, 0x4500, 11, 12, 13, 14, 15, 16]);

        let a = transmute([[0x3c00u16, 0x4000]; 16]);
        let b = transmute([[0x4200u16, 0x4400]; 16]);
        let c = transmute([[0x3c00u16, 0x4200]; 16]);
        let merge: [[u16; 2]; 16] = transmute(_mm512_mask_fmadd_round_pch(a, 0x8000, b, c, _MM_FROUND_NO_EXC));
        assert_eq!(&merge[..15], &[[0x3c00, 0x4000]; 15]);
        assert_eq!(merge[15], [0xc400, 0x4a80]);
        let sign: [[u16; 2]; 16] = transmute(_mm512_maskz_conj_pch(1, a));
        assert_eq!(sign[0], [0x3c00, 0xc000]);
        assert_eq!(&sign[1..], &[[0, 0]; 15]);
        println!("{mul:?} {conjugate:?} {fused:?} {merge:?} {sign:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512fp16")]
fn packed_conversions() {
    use core::{arch::x86_64::*, mem::transmute};

    const DOWN: i32 = _MM_FROUND_TO_NEG_INF | _MM_FROUND_NO_EXC;
    const UP: i32 = _MM_FROUND_TO_POS_INF | _MM_FROUND_NO_EXC;
    // SAFETY: the arrays contain the complete initialized vectors.
    unsafe {
        let value = transmute([0x3e00u16, 0xbe00, 0x7e00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let floor: [i32; 16] = transmute(_mm512_maskz_cvt_roundph_epi32(7, value, DOWN));
        let trunc: [i32; 16] = transmute(_mm512_maskz_cvtt_roundph_epi32::<_MM_FROUND_NO_EXC>(7, value));
        assert_eq!(&floor[..3], &[1, -2, i32::MIN]);
        assert_eq!(&trunc[..3], &[1, -1, i32::MIN]);
        assert_eq!(&floor[3..], &[0; 13]);
        assert_eq!(&trunc[3..], &[0; 13]);

        let mid = _mm512_set1_ps(f32::from_bits(0x3f80_1000));
        let rounded: [u16; 16] = transmute(_mm512_maskz_cvtx_roundps_ph::<UP>(0x8001, mid));
        assert_eq!(rounded[0], 0x3c01);
        assert_eq!(rounded[15], 0x3c01);
        assert_eq!(&rounded[1..15], &[0; 14]);

        let widened: [f64; 8] = transmute(_mm512_maskz_cvt_roundph_pd(0x81, transmute([0x4000u16; 8]), _MM_FROUND_NO_EXC));
        assert_eq!(widened, [2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 2.0]);
        let legacy = _mm512_maskz_cvt_roundps_ph(0x8001, mid, UP);
        let legacy_halves: [u16; 16] = transmute(legacy);
        let legacy_floats: [f32; 16] = transmute(_mm512_maskz_cvt_roundph_ps::<_MM_FROUND_NO_EXC>(1, legacy));
        assert_eq!(legacy_halves, rounded);
        assert_eq!(legacy_floats[0].to_bits(), 0x3f80_2000);
        assert_eq!(&legacy_floats[1..], &[0.0; 15]);
        println!("{floor:?} {trunc:?} {rounded:?} {widened:?} {legacy_floats:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512fp16")]
fn scalar_conversions() {
    use core::{arch::x86_64::*, mem::transmute};

    const DOWN: i32 = _MM_FROUND_TO_NEG_INF | _MM_FROUND_NO_EXC;
    const UP: i32 = _MM_FROUND_TO_POS_INF | _MM_FROUND_NO_EXC;
    // SAFETY: the arrays contain exactly the initialized lanes of each vector.
    unsafe {
        let a = transmute([0xbe00u16, 11, 12, 13, 14, 15, 16, 17]);
        let integer: [u16; 8] = transmute(_mm_cvt_roundi64_sh(a, 2049, UP));
        assert_eq!(integer, [0x6801, 11, 12, 13, 14, 15, 16, 17]);
        assert_eq!(_mm_cvt_roundsh_i64::<DOWN>(a), -2);
        assert_eq!(_mm_cvtt_roundsh_i64::<_MM_FROUND_NO_EXC>(a), -1);

        let b = _mm_setr_pd(1.00048828125, 19.0);
        let narrowed: [u16; 8] = transmute(_mm_cvt_roundsd_sh::<UP>(a, b));
        assert_eq!(narrowed, [0x3c01, 11, 12, 13, 14, 15, 16, 17]);
        let widened: [f64; 2] = transmute(_mm_cvt_roundsh_sd::<_MM_FROUND_NO_EXC>(b, a));
        assert_eq!(widened, [-1.5, 19.0]);
        let masked: [f32; 4] = transmute(_mm_maskz_cvt_roundsh_ss::<_MM_FROUND_NO_EXC>(
            0xfe, _mm_setr_ps(3.0, 5.0, 7.0, 9.0), a,
        ));
        assert_eq!(masked, [0.0, 5.0, 7.0, 9.0]);
        println!("{integer:?} {narrowed:?} {widened:?} {masked:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512fp16")]
fn compare_masks() {
    use core::{arch::x86_64::*, mem::transmute};

    // SAFETY: the arrays contain exactly the initialized lanes of each vector.
    unsafe {
        let positive_zero = transmute([0u16; 8]);
        let negative_zero = transmute([0x8000u16; 8]);
        let nan = transmute([0x7e01u16; 8]);
        let a = transmute([0x3c00u16; 32]);
        let b = transmute([0x4000u16; 32]);
        let less_than = _mm512_mask_cmp_round_ph_mask(0x8000_0003, a, b, _CMP_LT_OQ, _MM_FROUND_NO_EXC);
        let equal = _mm_cmp_sh_mask::<_CMP_EQ_OQ>(positive_zero, negative_zero);
        let not_equal = _mm_ucomineq_sh(nan, positive_zero);
        let classes = _mm_fpclass_sh_mask::<1>(nan);
        assert_eq!(less_than, 0x8000_0003);
        assert_eq!(equal, 1);
        assert_eq!(not_equal, 1);
        assert_eq!(classes, 1);
        println!("{less_than} {equal} {not_equal} {classes}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512fp16,avx512vl")]
fn short_vectors() {
    use core::{arch::x86_64::*, mem::transmute};

    // SAFETY: initialized binary16 lanes accept every 16-bit pattern.
    unsafe {
        let abs: [u16; 8] = transmute(_mm_abs_ph(transmute([0xfe01u16; 8])));
        let a = transmute([0x3c00u16; 16]);
        let b = transmute([0x4000u16; 16]);
        let add: [u16; 16] = transmute(_mm256_add_ph(a, b));
        let mul: [u16; 8] = transmute(_mm_mul_ph(transmute([0x4000u16; 8]), transmute([0x4200u16; 8])));
        let rounded: [u16; 8] = transmute(_mm_maskz_roundscale_ph::<16>(0x80, transmute([0x3f00u16; 8])));
        let narrowed: [u16; 8] = transmute(_mm_mask_cvtepi64_ph(
            transmute([0x4200u16; 8]), 1, transmute([1i64, 2]),
        ));
        let classes = _mm_mask_fpclass_ph_mask::<0xc1>(0xbf, transmute([
            0x7e01u16, 0, 0x8000, 0x7c00, 0xfc00, 1, 0xbc00, 0x7c01,
        ]));
        assert_eq!(abs, [0x7e01; 8]);
        assert_eq!(add, [0x4200; 16]);
        assert_eq!(mul, [0x4600; 8]);
        assert_eq!(rounded, [0, 0, 0, 0, 0, 0, 0, 0x4000]);
        assert_eq!(narrowed, [0x3c00, 0x4200, 0, 0, 0, 0, 0, 0]);
        assert_eq!(classes, 0x81);
        println!("{abs:?} {add:?} {mul:?} {rounded:?} {narrowed:?} {classes}");
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
