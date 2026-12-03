#[cfg(target_arch = "aarch64")]
use core::{arch::aarch64::*, mem::transmute};

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
fn transfer() {
    // SAFETY: the arrays and vectors have the same sizes, and all lane bits are valid.
    unsafe {
        let low = vcreate_s16(0x0004_0003_0002_0001);
        let high: int16x8_t = transmute([10_i16, 11, 12, 13, 14, 15, 16, 17]);
        let modern = vcopy_laneq_s16::<2, 7>(low, high);
        let legacy = vcopy_laneq_s16(low, 1 + 1, high, 3 + 4);
        assert_eq!(transmute::<_, [i16; 4]>(modern), [1, 2, 17, 4]);
        assert_eq!(transmute::<_, [i16; 4]>(legacy), [1, 2, 17, 4]);
        let replaced = vcopyq_lane_s16::<6, 2>(high, legacy);
        let replaced = vsetq_lane_s16::<0>(-12, replaced);
        assert_eq!(vgetq_lane_s16::<6>(replaced), 17);
        assert_eq!(vgetq_lane_s16::<0>(replaced), -12);
        let broadcast = vdupq_lane_s16::<1>(modern);
        let split = vextq_s16::<5>(replaced, broadcast);
        assert_eq!(transmute::<_, [i16; 8]>(split), [15, 17, 17, 2, 2, 2, 2, 2]);

        let first = vcreate_p16(0x0004_0003_0002_0001);
        let second = vmov_n_p16(0xaa55);
        let polynomial = vext_p16::<3>(first, second);
        assert_eq!(vget_lane_p16::<0>(polynomial), 4);
        assert_eq!(vget_lane_p16::<3>(polynomial), 0xaa55);

        let signed = vext_s64::<0>(vcreate_s64(17), vcreate_s64(23));
        let unsigned = vext_u64(vcreate_u64(29), vcreate_u64(31), 0);
        assert_eq!(vget_lane_s64::<0>(signed), 17);
        assert_eq!(vget_lane_u64::<0>(unsigned), 29);
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon,fp16")]
fn halfword_bits() {
    let one = vcreate_f16(0x7e01_8000_fc00_3c00);
    let duplicated = vdupq_lane_f16::<3>(one);
    let bits = vreinterpretq_u16_f16(duplicated);
    // SAFETY: these two 128-bit layouts have the same lane storage.
    assert_eq!(unsafe { transmute::<_, [u16; 8]>(bits) }, [0x7e01; 8]);
}

fn main() {
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            // SAFETY: the current CPU supports NEON.
            unsafe { transfer() };
        }
        if std::arch::is_aarch64_feature_detected!("fp16") {
            // SAFETY: the current CPU supports AArch64 FP16.
            unsafe { halfword_bits() };
        }
    }
    println!("lane transfers checked");
}
