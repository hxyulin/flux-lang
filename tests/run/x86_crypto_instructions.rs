#[cfg(target_arch = "x86_64")]
use core::{arch::x86_64::*, mem::transmute};

#[cfg(target_arch = "x86_64")]
fn main() {
    if std::is_x86_feature_detected!("aes") {
        // SAFETY: AES-NI is available.
        unsafe { aes() };
    }
    if std::is_x86_feature_detected!("sha") {
        // SAFETY: SHA-NI is available.
        unsafe { sha1() };
    }
    if std::is_x86_feature_detected!("sha512") {
        // SAFETY: SHA-512 instructions and AVX state are available.
        unsafe { sha512() };
    }
    if std::is_x86_feature_detected!("sm3") {
        // SAFETY: SM3 instructions and AVX state are available.
        unsafe { sm3() };
    }
    if std::is_x86_feature_detected!("sm4") {
        // SAFETY: SM4 instructions and AVX state are available.
        unsafe { sm4() };
    }
    if std::is_x86_feature_detected!("kl") {
        // SAFETY: the CPU and OS permit Key Locker instructions.
        unsafe { key_locker() };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "aes")]
fn aes() {
    let zero = _mm_setzero_si128();
    let encrypted = _mm_aesenclast_si128(zero, zero);
    // SAFETY: each array represents the complete initialized bits of a vector.
    unsafe {
        let bytes: [u8; 16] = transmute(encrypted);
        let decrypted: [u8; 16] = transmute(_mm_aesdeclast_si128(encrypted, zero));
        let schedule: [u32; 4] = transmute(_mm_aeskeygenassist_si128(zero, 1));
        assert_eq!(bytes, [0x63; 16]);
        assert_eq!(decrypted, [0; 16]);
        assert_eq!(schedule, [0x6363_6363, 0x6363_6362, 0x6363_6363, 0x6363_6362]);
        println!("{bytes:?} {schedule:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sha")]
fn sha1() {
    let a = _mm_set_epi32(4, 3, 2, 1);
    let b = _mm_set_epi32(8, 7, 6, 5);
    // SAFETY: the arrays have the vector layout with all bits initialized.
    unsafe {
        let scheduled: [u32; 4] = transmute(_mm_sha1msg2_epu32(_mm_sha1msg1_epu32(a, b), b));
        let next: [u32; 4] = transmute(_mm_sha1rnds4_epu32(a, _mm_sha1nexte_epu32(a, b), 2));
        println!("{scheduled:?} {next:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sha512,avx")]
fn sha512() {
    let a = _mm256_setr_epi64x(1, 2, 3, 4);
    let b = _mm256_setr_epi64x(5, 6, 7, 8);
    let k = _mm_set_epi64x(9, 10);
    // SAFETY: the arrays have the vector layout with all bits initialized.
    unsafe {
        let schedule = _mm256_sha512msg2_epi64(_mm256_sha512msg1_epi64(a, k), b);
        let result: [u64; 4] = transmute(_mm256_sha512rnds2_epi64(schedule, b, k));
        println!("{result:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sm3,avx")]
fn sm3() {
    let a = _mm_set_epi32(1, 2, 3, 4);
    let b = _mm_set_epi32(5, 6, 7, 8);
    let c = _mm_set_epi32(9, 10, 11, 12);
    let schedule = _mm_sm3msg2_epi32(_mm_sm3msg1_epi32(a, b, c), b, c);
    // SAFETY: the array accounts for all sixteen result bytes.
    let result: [u32; 4] = unsafe { transmute(_mm_sm3rnds2_epi32(a, b, schedule, 6)) };
    println!("{result:?}");
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sm4,avx")]
fn sm4() {
    let a = _mm256_setr_epi32(1, 2, 3, 4, 5, 6, 7, 8);
    let b = _mm256_setr_epi32(9, 10, 11, 12, 13, 14, 15, 16);
    let round_keys = _mm256_sm4key4_epi32(a, b);
    // SAFETY: the array accounts for all 32 result bytes.
    let result: [u32; 8] = unsafe { transmute(_mm256_sm4rnds4_epi32(b, round_keys)) };
    println!("{result:?}");
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "kl")]
fn key_locker() {
    let key = _mm_set_epi64x(7, 11);
    let input = _mm_set_epi64x(101, 204);
    let mut handle = [0u8; 48];
    let mut encrypted = _mm_setzero_si128();
    let mut decoded = _mm_setzero_si128();
    // SAFETY: the handle and aligned vectors have the required storage.
    unsafe {
        _mm_encodekey128_u32(0, key, handle.as_mut_ptr());
        assert_eq!(_mm_aesenc128kl_u8(&raw mut encrypted, input, handle.as_ptr()), 0);
        assert_eq!(_mm_aesdec128kl_u8(&raw mut decoded, encrypted, handle.as_ptr()), 0);
        assert_eq!(transmute::<_, [u64; 2]>(decoded), [204, 101]);
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
