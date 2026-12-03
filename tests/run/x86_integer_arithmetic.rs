#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;

#[cfg(target_arch = "x86_64")]
fn main() {
    use core::mem::transmute;

    // SAFETY: SSE2 is guaranteed on x86-64. The arrays and vector values
    // have sixteen bytes and allow every integer bit pattern.
    unsafe {
        let a = transmute::<[i16; 8], __m128i>([-32768, -8, 8, 32767, -1, 1, 0, 500]);
        let b = transmute::<[i16; 8], __m128i>([-2, -9, 4, 2, 32767, -32768, 4, 400]);
        let wrapped: [i16; 8] = transmute(_mm_add_epi16(a, b));
        let saturated: [i16; 8] = transmute(_mm_adds_epi16(a, b));
        let min: [i16; 8] = transmute(_mm_min_epi16(a, b));
        let high: [i16; 8] = transmute(_mm_mulhi_epi16(a, b));
        assert_eq!(wrapped, [32766, -17, 12, -32767, 32766, -32767, 4, 900]);
        assert_eq!(saturated, [-32768, -17, 12, 32767, 32766, -32767, 4, 900]);
        assert_eq!(min, [-32768, -9, 4, 2, -1, -32768, 0, 400]);
        assert_eq!(high, [1, 0, 0, 0, -1, -1, 0, 3]);
        let unsigned_a = transmute::<[u8; 16], __m128i>([255; 16]);
        let unsigned_b = transmute::<[u8; 16], __m128i>([8; 16]);
        let difference: [u8; 16] = transmute(_mm_subs_epu8(unsigned_b, unsigned_a));
        let max: [u8; 16] = transmute(_mm_max_epu8(unsigned_a, unsigned_b));
        let average: [u8; 16] = transmute(_mm_avg_epu8(unsigned_a, unsigned_b));
        assert_eq!(difference, [0; 16]);
        assert_eq!(max, [255; 16]);
        assert_eq!(average, [132; 16]);
        let distance: [u64; 2] = transmute(_mm_sad_epu8(unsigned_a, unsigned_b));
        assert_eq!(distance, [8 * (255 - 8); 2]);
        let descending: [i16; 8] = transmute(_mm_set_epi16(8, 7, 6, 5, 4, 3, 2, 1));
        let ascending: [i16; 8] = transmute(_mm_setr_epi16(1, 2, 3, 4, 5, 6, 7, 8));
        let broadcast: [i64; 2] = transmute(_mm_set1_epi64x(-3));
        let packed: [u8; 16] = transmute(_mm_packus_epi16(a, b));
        let narrowest = _mm_set1_epi16(i16::MIN);
        let madd: [i32; 4] = transmute(_mm_madd_epi16(narrowest, narrowest));
        assert_eq!(descending, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(ascending, descending);
        assert_eq!(broadcast, [-3; 2]);
        assert_eq!(packed, [0, 0, 8, 255, 0, 1, 0, 255, 0, 0, 4, 2, 255, 0, 4, 255]);
        assert_eq!(madd, [i32::MIN; 4]);
        if std::is_x86_feature_detected!("ssse3") {
            let absolute: [i16; 8] = transmute(_mm_abs_epi16(a));
            assert_eq!(absolute, [-32768, 8, 8, 32767, 1, 1, 0, 500]);
            let signed: [i16; 8] = transmute(_mm_sign_epi16(a, b));
            assert_eq!(signed, [-32768, 8, 8, 32767, -1, -1, 0, 500]);
            let value = transmute::<[i16; 8], __m128i>([-32768, -129, -128, 128, 0, 0, 0, 0]);
            let scale = transmute::<[i16; 8], __m128i>([-32768, 128, 128, 128, 0, 0, 0, 0]);
            let rounded: [i16; 8] = transmute(_mm_mulhrs_epi16(value, scale));
            assert_eq!(rounded, [-32768, -1, 0, 1, 0, 0, 0, 0]);
            let factors = transmute([127i8, 127, -128, -128, 1, -1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            let mixed: [i16; 8] = transmute(_mm_maddubs_epi16(unsigned_a, factors));
            assert_eq!(mixed, [i16::MAX, i16::MIN, 0, 0, 0, 0, 0, 0]);
        }
        if std::is_x86_feature_detected!("sse4.1") {
            let a = transmute([2i32, 999, -3, 999]);
            let b = transmute([-4i32, 999, 5, 999]);
            let even: [i64; 2] = transmute(_mm_mul_epi32(a, b));
            assert_eq!(even, [-8, -15]);
            let a = transmute([0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
            let b = transmute([0u8, 0, 0, 0, 0, 0, 0, 0, 7, 8, 9, 10, 0, 0, 0, 0]);
            let window: [u16; 8] = transmute(_mm_mpsadbw_epu8(a, b, 6));
            assert_eq!(window, [12, 8, 4, 0, 4, 8, 12, 16]);
            let tied = transmute::<[u16; 8], __m128i>([6, 4, 5, 4, 7, 8, 9, 10]);
            let minimum: [u16; 8] = transmute(_mm_minpos_epu16(tied));
            assert_eq!(minimum, [4, 1, 0, 0, 0, 0, 0, 0]);
        }
        println!("{wrapped:?} {saturated:?} {high:?} {packed:?} {madd:?}");
    }

    if std::is_x86_feature_detected!("avx512bw") {
        // SAFETY: AVX-512BW was detected.
        unsafe { masked_bytes() };
    }

    if std::is_x86_feature_detected!("avx512vpopcntdq") && std::is_x86_feature_detected!("avx512cd") {
        // SAFETY: both AVX-512 features were detected.
        unsafe { count_bits() };
    }
    if std::is_x86_feature_detected!("avx512bitalg") {
        // SAFETY: AVX-512BITALG was detected.
        unsafe { count_byte_bits() };
    }
    if std::is_x86_feature_detected!("avx512cd") {
        // SAFETY: AVX-512CD and its foundation are available.
        unsafe { truth_tables_and_conflicts() };
    }
    if std::is_x86_feature_detected!("avx512bitalg") && std::is_x86_feature_detected!("avx512vbmi") {
        // SAFETY: both bit-selection features are available.
        unsafe { select_bits() };
    }
    if std::is_x86_feature_detected!("avx512vnni") {
        // SAFETY: AVX-512VNNI is available.
        unsafe { dot_products() };
    }
    if std::is_x86_feature_detected!("avxvnniint16") {
        // SAFETY: AVX-VNNI-INT16 is available.
        unsafe { unsigned_word_products() };
    }
    if std::is_x86_feature_detected!("avx512ifma") {
        // SAFETY: AVX-512IFMA is available.
        unsafe { products52() };
    }
    if std::is_x86_feature_detected!("gfni") {
        // SAFETY: GFNI is available.
        unsafe { byte_field() };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "gfni")]
fn byte_field() {
    use core::mem::transmute;

    // SAFETY: the arrays cover all sixteen initialized vector bytes.
    unsafe {
        let a = transmute([0x57u8; 16]);
        let b = transmute([0x83u8; 16]);
        let product: [u8; 16] = transmute(_mm_gf2p8mul_epi8(a, b));
        let identity = transmute([0x0102_0408_1020_4080u64; 2]);
        let affine: [u8; 16] = transmute(_mm_gf2p8affine_epi64_epi8(a, identity, 0x63));
        let inverse: [u8; 16] = transmute(_mm_gf2p8affineinv_epi64_epi8::<0>(transmute([0x53u8; 16]), identity));
        assert_eq!(product, [0xc1; 16]);
        assert_eq!(affine, [0x34; 16]);
        assert_eq!(inverse, [0xca; 16]);
        println!("{product:?} {affine:?} {inverse:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512vnni")]
fn dot_products() {
    use core::mem::transmute;

    // SAFETY: the arrays contain complete initialized vectors.
    unsafe {
        let sum = transmute([i32::MAX - 1; 16]);
        let a = transmute([255u8; 64]);
        let b = transmute([127i8; 64]);
        let saturated: [i32; 16] = transmute(_mm512_maskz_dpbusds_epi32(0x8000, sum, a, b));
        let wrapped: [i32; 16] = transmute(_mm512_dpbusd_epi32(sum, a, b));
        assert_eq!(&saturated[..15], &[0; 15]);
        assert_eq!(saturated[15], i32::MAX);
        assert_eq!(wrapped, [(i32::MAX - 1).wrapping_add(4 * 255 * 127); 16]);
        println!("{saturated:?} {wrapped:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avxvnniint16")]
fn unsigned_word_products() {
    use core::mem::transmute;

    // SAFETY: the arrays contain exactly one initialized vector each.
    unsafe {
        let a = transmute([u16::MAX; 8]);
        let sum = transmute([0x8000_0000u32; 4]);
        let saturated: [u32; 4] = transmute(_mm_dpwuuds_epi32(sum, a, a));
        assert_eq!(saturated, [u32::MAX; 4]);
        println!("{saturated:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512ifma")]
fn products52() {
    use core::mem::transmute;

    // SAFETY: the arrays contain exactly one initialized vector each.
    unsafe {
        let max = transmute([u64::MAX; 8]);
        let next: [u64; 8] = transmute(_mm512_madd52lo_epu64(max, max, max));
        let high: [u64; 8] = transmute(_mm512_maskz_madd52hi_epu64(0x81, max, max, max));
        assert_eq!(next, [0; 8]);
        assert_eq!(high[0], (1 << 52) - 3);
        assert_eq!(high[7], (1 << 52) - 3);
        assert_eq!(&high[1..7], &[0; 6]);
        println!("{next:?} {high:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512cd,avx512f")]
fn truth_tables_and_conflicts() {
    use core::mem::transmute;

    // SAFETY: each array contains the complete initialized vector.
    unsafe {
        let a = transmute([0x10u64; 8]);
        let b = transmute([0x20u64; 8]);
        let c = transmute([0x40u64; 8]);
        let parity: [u64; 8] = transmute(_mm512_mask_ternarylogic_epi64(a, 0x81, b, c, 0x96));
        assert_eq!(parity, [0x70, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x70]);
        let input = transmute([3u64, 4, 3, 5, 3, 2, 3, 3]);
        let earlier: [u64; 8] = transmute(_mm512_maskz_conflict_epi64(0x94, input));
        assert_eq!(earlier, [0, 0, 1, 0, 5, 0, 0, 85]);
        println!("{parity:?} {earlier:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512bitalg,avx512vbmi")]
fn select_bits() {
    use core::mem::transmute;

    // SAFETY: each array contains the complete initialized vector.
    unsafe {
        let controls = transmute([124u8; 64]);
        let data = transmute([0x0123_4567_89ab_cdefu64; 8]);
        let shifted: [u8; 64] = transmute(_mm512_maskz_multishift_epi64_epi8(0x8000_0000_0000_0001, controls, data));
        assert_eq!(shifted[0], 0xf0);
        assert_eq!(shifted[63], 0xf0);
        assert_eq!(&shifted[1..63], &[0; 62]);
        let indices = transmute([63u8; 64]);
        let signs = _mm512_mask_bitshuffle_epi64_mask(0x8000_0000_0000_0001, transmute([1u64 << 63; 8]), indices);
        assert_eq!(signs, 0x8000_0000_0000_0001);
        println!("{} {} {signs}", shifted[0], shifted[63]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512bw")]
fn masked_bytes() {
    use core::mem::transmute;

    // SAFETY: each vector and byte array has the same fully initialized layout.
    unsafe {
        let a = transmute::<[i8; 64], __m512i>([127; 64]);
        let b = transmute::<[i8; 64], __m512i>([2; 64]);
        let source = transmute::<[i8; 64], __m512i>([11; 64]);
        let wrapped: [i8; 64] = transmute(_mm512_mask_add_epi8(source, 1 << 63, a, b));
        let saturated: [i8; 64] = transmute(_mm512_maskz_adds_epi8(1 << 63, a, b));
        assert_eq!(&wrapped[..63], &[11; 63]);
        assert_eq!(wrapped[63], -127);
        assert_eq!(&saturated[..63], &[0; 63]);
        assert_eq!(saturated[63], 127);
        let a = transmute([53u8; 64]);
        let b = transmute([43u8; 64]);
        let distance: [u16; 32] = transmute(_mm512_maskz_dbsad_epu8(1 << 31, a, b, 0x1b));
        assert_eq!(&distance[..31], &[0; 31]);
        assert_eq!(distance[31], 40);
        println!("{} {}", wrapped[63], saturated[63]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512vpopcntdq,avx512cd")]
fn count_bits() {
    use core::mem::transmute;

    // SAFETY: the arrays occupy the full vector and all bit patterns are valid.
    unsafe {
        let value = transmute::<[u64; 8], __m512i>([0, u64::MAX, 1, 2, 4, 8, 15, 1 << 63]);
        let set: [u64; 8] = transmute(_mm512_maskz_popcnt_epi64(0b1100_1010, value));
        let leading: [u64; 8] = transmute(_mm512_lzcnt_epi64(value));
        assert_eq!(set, [0, 64, 0, 1, 0, 0, 4, 1]);
        assert_eq!(leading, [64, 0, 63, 62, 61, 60, 60, 0]);
        println!("{set:?} {leading:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512bitalg")]
fn count_byte_bits() {
    use core::mem::transmute;

    // SAFETY: each vector and array contains 64 initialized bytes.
    let input = unsafe { transmute::<[u8; 64], __m512i>([3; 64]) };
    let doubled = _mm512_add_epi8(input, input);
    // SAFETY: the array preserves the vector's full byte representation.
    let counts: [u8; 64] = unsafe { transmute(_mm512_popcnt_epi8(doubled)) };
    assert_eq!(counts, [2; 64]);

    // SAFETY: the array provides the full vector as sixteen initialized words.
    let mut lanes = [0; 16];
    lanes[..4].copy_from_slice(&[i32::MAX, 1, -4, 6]);
    let words = unsafe { transmute::<[i32; 16], __m512i>(lanes) };
    assert_eq!(_mm512_reduce_min_epi32(words), -4);
    assert_eq!(_mm512_mask_reduce_add_epi32(0b0011, words), i32::MIN);
    assert_eq!(_mm512_mask_reduce_min_epi32(0, words), i32::MAX);
    assert_eq!(_mm512_mask_reduce_max_epi32(0, words), i32::MIN);
    assert_eq!(_mm512_mask_reduce_mul_epi32(0, words), 1);
    assert_eq!(_mm512_mask_reduce_and_epi32(0, words), -1);

    // SAFETY: the arrays contain a vector's worth of initialized lanes.
    unsafe {
        let repeated: [i64; 8] = transmute(_mm512_setr4_epi64(1, 2, 3, 4));
        let ordered: [i64; 8] = transmute(_mm512_set4_epi64(4, 3, 2, 1));
        let selected: [i8; 64] = transmute(_mm512_mask_set1_epi8(input, 1 << 63, -2));
        assert_eq!(repeated, [1, 2, 3, 4, 1, 2, 3, 4]);
        assert_eq!(ordered, repeated);
        assert_eq!(&selected[..63], &[3; 63]);
        assert_eq!(selected[63], -2);
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
