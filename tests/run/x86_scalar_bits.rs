#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;

#[cfg(target_arch = "x86_64")]
fn main() {
    let mut sum = 0u64;
    let mut difference = 0u64;
    for carry in [0, 1, 2, 127, 128, 255] {
        let expected = (carry != 0) as u8;
        assert_eq!(_addcarry_u64(carry, u64::MAX, 0, &mut sum), expected);
        assert_eq!(_subborrow_u64(carry, 0, 0, &mut difference), expected);
        assert_eq!(sum, if expected == 0 { u64::MAX } else { 0 });
        assert_eq!(difference, 0u64.wrapping_sub(u64::from(expected)));
    }
    let mut word = 0;
    assert_eq!(_addcarry_u32(2, u32::MAX, 1, &mut word), 1);
    assert_eq!(word, 1);
    assert_eq!(_subborrow_u32(0, 6, 2, &mut word), 0);
    assert_eq!(word, 4);
    assert_eq!(_bswap(0x0102_0304), 0x0403_0201);
    assert_eq!(_bswap64(0x0102_0304_0506_0708), 0x0807_0605_0403_0201);
    let leaf = __cpuid(0);
    assert_eq!(__get_cpuid_max(0), (leaf.eax, leaf.ebx));
    // SAFETY: SSE2 is guaranteed on x86-64.
    unsafe {
        assert_eq!(_mm_cvtsi128_si64x(_mm_cvtsi64x_si128(-123)), -123);
        assert_eq!(_mm_cvtsi128_si32(_mm_slli_si128(_mm_cvtsi32_si128(0x0102), 1)), 0x010200);
    }

    if std::is_x86_feature_detected!("sse4.2") {
        // SAFETY: SSE4.2 is available.
        unsafe {
            crc();
            packed_strings();
        }
    }
    if std::is_x86_feature_detected!("sse4a") {
        // SAFETY: SSE4a is available.
        unsafe { packed_bitfields() };
    }
    if std::is_x86_feature_detected!("popcnt") {
        // SAFETY: POPCNT is available.
        assert_eq!(unsafe { _popcnt64(i64::MIN | 0xff) }, 9);
    }
    if std::is_x86_feature_detected!("bmi1") {
        // SAFETY: BMI1 is available.
        unsafe { bit_extracts() };
    }
    if std::is_x86_feature_detected!("bmi2") {
        // SAFETY: BMI2 is available.
        unsafe { deposits() };
    }
    if std::is_x86_feature_detected!("tbm") {
        // SAFETY: TBM is available.
        unsafe { trailing_masks() };
    }
    // SAFETY: all signed bit offsets select one of the two live words.
    unsafe {
        let mut words = [i64::MIN, 0];
        let base = words.as_mut_ptr();
        assert_eq!(_bittest64(base.add(1), -1), 1);
        assert_eq!(_bittestandset64(base, 67), 0);
        assert_eq!(_bittestandcomplement64(base, 67), 1);
        assert_eq!(words, [i64::MIN, 0]);
        let mut words = [0i32, 1];
        let base = words.as_mut_ptr();
        assert_eq!(_bittest(base, 32), 1);
        assert_eq!(_bittestandreset(base.add(1), 0), 1);
        assert_eq!(words, [0, 0]);
    }
    if std::is_x86_feature_detected!("rdrand") {
        let mut sample = u64::MAX;
        // SAFETY: RDRAND is available.
        let status = unsafe { _rdrand64_step(&mut sample) };
        assert!(status == 1 || status == 0 && sample == 0);
    }
    if std::is_x86_feature_detected!("rdseed") {
        let mut sample = u16::MAX;
        // SAFETY: RDSEED is available.
        let status = unsafe { _rdseed16_step(&mut sample) };
        assert!(status == 1 || status == 0 && sample == 0);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
fn crc() {
    let seed = 0x1234_5678u32;
    let word = 0xf0e1_d2c3_b4a5_9687u64;
    let mut sequential = seed;
    for byte in word.to_le_bytes() {
        sequential = _mm_crc32_u8(sequential, byte);
    }
    let whole = _mm_crc32_u64(u64::from(seed) | 0xfedc_ba98_0000_0000, word);
    assert_eq!(whole, u64::from(sequential));
    assert_eq!(_mm_crc32_u16(seed, 0x9687), _mm_crc32_u8(_mm_crc32_u8(seed, 0x87), 0x96));
    println!("{whole:#x}");
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
fn packed_strings() {
    let a: __m128i = unsafe { core::mem::transmute(*b"o\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0") };
    let b: __m128i = unsafe { core::mem::transmute(*b"hello\0\0\0\0\0\0\0\0\0\0\0") };
    let explicit: [u64; 2] = unsafe { core::mem::transmute(_mm_cmpestrm(a, 1, b, 5, 0)) };
    let implicit: [u64; 2] = unsafe { core::mem::transmute(_mm_cmpistrm::<0>(a, b)) };
    assert_eq!(explicit, [16, 0]);
    assert_eq!(implicit, explicit);
    assert_eq!(_mm_cmpestri::<0>(a, -1, b, 5), 4);
    assert_eq!(_mm_cmpistri(a, b, 0), 4);
    assert_eq!(_mm_cmpestrc::<0>(a, 1, b, 5), 1);
    assert_eq!(_mm_cmpestrs::<0>(a, 1, b, 5), 1);
    assert_eq!(_mm_cmpistrz::<0>(a, b), 1);
    assert_eq!(_mm_cmpistro::<0>(a, b), 0);
    assert_eq!(_mm_cmpistra::<0>(a, b), 0);
    println!("{explicit:?}");
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4a")]
fn packed_bitfields() {
    let x = _mm_set_epi64x(0, 0xf80);
    let y = _mm_set_epi64x(0x705, 0x1f);
    assert_eq!(_mm_cvtsi128_si64(_mm_extracti_si64(x, 5, 7)), 0x1f);
    assert_eq!(_mm_cvtsi128_si64(_mm_extract_si64(x, _mm_set_epi64x(0, 0x705))), 0x1f);
    assert_eq!(_mm_cvtsi128_si64(_mm_inserti_si64::<5, 7>(_mm_setzero_si128(), y)), 0xf80);
    assert_eq!(_mm_cvtsi128_si64(_mm_insert_si64(_mm_setzero_si128(), y)), 0xf80);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "bmi1")]
fn bit_extracts() {
    let value = 0xfedc_ba98_7654_3210;
    assert_eq!(_bextr2_u64(value, 0xffff_ffff_0000_0808), 0x32);
    assert_eq!(_bextr_u64(value, 264, 9), 0x32);
    assert_eq!(_bextr_u64(value, 63, 255), 1);
    assert_eq!(_bextr_u64(value, 64, 1), 0);
    assert_eq!(_blsmsk_u32(0), u32::MAX);
    assert_eq!(_blsi_u64(0b10110000), 0b00010000);
    assert_eq!(_tzcnt_u16(0), 16);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "bmi2")]
fn deposits() {
    let mask = (1 << 63) | 0x21;
    let deposited = _pdep_u64(0b101, mask);
    assert_eq!(deposited, (1 << 63) | 1);
    assert_eq!(_pext_u64(deposited, mask), 0b101);
    assert_eq!(_bzhi_u64(0xbeef, 260), 0xf);
    assert_eq!(_bzhi_u64(0xbeef, 255), 0xbeef);
    let mut high = 0;
    assert_eq!(_mulx_u64(u64::MAX, u64::MAX, &mut high), 1);
    assert_eq!(high, u64::MAX - 1);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "tbm")]
fn trailing_masks() {
    assert_eq!(_bextri_u64(0xf0, 0x0404), 0xf);
    assert_eq!(_t1mskc_u64(3), !3);
    assert_eq!(_blcic_u64(u64::MAX), 0);
    assert_eq!(_blsic_u64(0), u64::MAX);
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
