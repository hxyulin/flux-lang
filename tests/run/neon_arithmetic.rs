#[cfg(target_arch = "aarch64")]
use core::{arch::aarch64::*, mem::transmute};

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
fn integer_arithmetic() {
    // SAFETY: the source arrays have the same layout as their vector lanes.
    unsafe {
        let input: int8x8_t = transmute([-128_i8, -2, 3, 4, -5, -6, 0, 127]);
        let magnitudes: [i8; 8] = transmute(vqabs_s8(input));
        assert_eq!(magnitudes, [127, 2, 3, 4, 5, 6, 0, 127]);

        let maximum = vdup_n_s64(i64::MAX);
        let increment = vdup_n_s64(1);
        let wrapped = vadd_s64(maximum, increment);
        assert_eq!(vget_lane_s64::<0>(wrapped), i64::MIN);

        let large = vdup_n_u64(u64::MAX);
        let small = vdup_n_u64(7);
        assert_eq!(vget_lane_u64::<0>(vcgt_u64(large, small)), u64::MAX);
        assert_eq!(vget_lane_u64::<0>(vcgt_u64(small, large)), 0);
        assert_eq!(vaddq_p128(0b1010, 0b1100), 0b0110);
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon,fp16")]
fn half_precision() {
    let left = vcreate_f16(0x3c00_8000_0000_7e01);
    let right = vcreate_f16(0x4000_0000_8000_3c00);
    let equality = vceq_f16(left, right);
    let minimum = vreinterpret_u16_f16(vmin_f16(left, right));
    assert_eq!(vget_lane_u16::<0>(equality), 0);
    assert_eq!(vget_lane_u16::<1>(equality), u16::MAX);
    assert_eq!(vget_lane_u16::<1>(minimum), 0x8000);
    assert_eq!(vget_lane_u16::<3>(minimum), 0x3c00);
}

fn main() {
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            // SAFETY: runtime detection confirms NEON support.
            unsafe { integer_arithmetic() };
        }
        if std::arch::is_aarch64_feature_detected!("fp16") {
            // SAFETY: runtime detection confirms FP16 support.
            unsafe { half_precision() };
        }
    }
    println!("vector arithmetic checked");
}
