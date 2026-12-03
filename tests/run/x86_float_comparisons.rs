#[cfg(target_arch = "x86_64")]
use core::{arch::x86_64::*, mem::transmute};

#[cfg(target_arch = "x86_64")]
fn main() {
    // SAFETY: SSE and SSE2 are available, and the arrays preserve every bit of each vector.
    unsafe {
        let a = _mm_setr_ps(f32::from_bits(0x7fc0_0021), 1.0, 0.0, 2.0);
        let b = _mm_setr_ps(7.0, 1.0, -0.0, 3.0);
        let equal: [u32; 4] = transmute(_mm_cmpeq_ps(a, b));
        let not_less: [u32; 4] = transmute(_mm_cmpnlt_ps(a, b));
        let unordered: [u32; 4] = transmute(_mm_cmpunord_ps(a, b));
        assert_eq!(equal, [0, u32::MAX, u32::MAX, 0]);
        assert_eq!(not_less, [u32::MAX, u32::MAX, u32::MAX, 0]);
        assert_eq!(unordered, [u32::MAX, 0, 0, 0]);

        let greater: [u32; 4] =
            transmute(_mm_cmpgt_ss(_mm_setr_ps(2.0, -0.0, 7.0, 9.0), _mm_set1_ps(1.0)));
        assert_eq!(greater, [u32::MAX, 0x8000_0000, 7.0f32.to_bits(), 9.0f32.to_bits()]);
        let not_greater_equal: [u64; 2] =
            transmute(_mm_cmpnge_sd(_mm_setr_pd(1.0, 17.0), _mm_set1_pd(2.0)));
        assert_eq!(not_greater_equal, [u64::MAX, 17.0f64.to_bits()]);
        let unordered_flags = [_mm_comieq_ss(a, b), _mm_ucomineq_ss(a, b), _mm_comilt_ss(a, b)];
        let ordered_flags = [
            _mm_ucomieq_sd(_mm_set_sd(-0.0), _mm_set_sd(0.0)),
            _mm_comigt_sd(_mm_set_sd(3.0), _mm_set_sd(2.0)),
            _mm_ucomile_sd(_mm_set_sd(3.0), _mm_set_sd(2.0)),
        ];
        assert_eq!(unordered_flags, [0, 1, 0]);
        assert_eq!(ordered_flags, [1, 1, 0]);
        println!("{equal:?} {not_less:?} {greater:?} {unordered_flags:?} {ordered_flags:?}");
    }

    if std::is_x86_feature_detected!("avx") {
        // SAFETY: AVX is available.
        unsafe { avx_predicates() };
    }
    if std::is_x86_feature_detected!("avx512f") {
        // SAFETY: AVX-512F is available.
        unsafe { avx_masks() };
    }
    if std::is_x86_feature_detected!("avx512dq") {
        // SAFETY: AVX-512DQ is available.
        unsafe { class_masks() };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
fn avx_predicates() {
    let a = _mm_setr_ps(f32::NAN, 1.0, 2.0, 3.0);
    let b = _mm_setr_ps(7.0, 1.0, 8.0, 3.0);
    assert_eq!(_mm_movemask_ps(_mm_cmp_ps(a, b, _CMP_EQ_UQ)), 0b1011);
    assert_eq!(_mm_movemask_ps(_mm_cmp_ps::<_CMP_EQ_OQ>(a, b)), 0b1010);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
fn avx_masks() {
    let mut words = [1.0; 16];
    words[1] = f32::NAN;
    words[15] = 5.0;
    // SAFETY: the array holds exactly sixteen initialized lanes.
    let a: __m512 = unsafe { transmute(words) };
    let b = _mm512_set1_ps(1.0);
    assert_eq!(_mm512_cmpneq_ps_mask(a, b), 0x8002);
    assert_eq!(_mm512_mask_cmpneq_ps_mask(0xfffd, a, b), 0x8000);
    assert_eq!(_mm512_cmp_ps_mask::<_CMP_EQ_UQ>(a, b), 0x7fff);
    assert_eq!(_mm_mask_cmp_ss_mask(0xfe, _mm_set1_ps(1.0), _mm_set1_ps(1.0), _CMP_EQ_OQ), 0);
    assert_eq!(_mm512_mask_cmp_round_ps_mask(0x8003, a, b, _CMP_EQ_UQ, 12), 3);
    assert_eq!(_mm_comi_round_ss::<_CMP_NEQ_OQ, 8>(_mm_set_ss(f32::NAN), _mm_set_ss(1.0)), 0);
    assert_eq!(_mm_comi_round_ss::<_CMP_NEQ_UQ, 8>(_mm_set_ss(f32::NAN), _mm_set_ss(1.0)), 1);
}

#[cfg(target_arch = "x86_64")]
#[allow(deprecated)]
#[target_feature(enable = "avx512dq")]
fn class_masks() {
    let negative_subnormal = _mm_set_ss(f32::from_bits(0x8000_0001));
    // SAFETY: only the DAZ bit changes and the previous MXCSR is restored before returning.
    let (denormal, negative, zero, quiet_nan, signaling_nan) = unsafe {
        let state = _mm_getcsr();
        _mm_setcsr(state & !0x40);
        let denormal = _mm_fpclass_ss_mask::<0x20>(negative_subnormal);
        let negative = _mm_fpclass_ss_mask::<0x40>(negative_subnormal);
        _mm_setcsr(state | 0x40);
        let zero = _mm_fpclass_ss_mask::<4>(negative_subnormal);
        _mm_setcsr(state);
        (
            denormal,
            negative,
            zero,
            _mm_fpclass_sd_mask::<1>(_mm_set_sd(f64::from_bits(0x7ff8_0000_0000_0001))),
            _mm_fpclass_sd_mask::<0x80>(_mm_set_sd(f64::from_bits(0x7ff0_0000_0000_0001))),
        )
    };
    assert_eq!((denormal, negative, zero, quiet_nan, signaling_nan), (1, 1, 1, 1, 1));
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
