#[cfg(target_arch = "aarch64")]
fn check() {
    use core::arch::aarch64::*;

    let accumulators = [u64::MAX - 15, 0x0000_0111_0000_0042];
    let lhs = [9, 10, u32::MAX, 0x8000_0000];
    let rhs = [11, 12, u32::MAX, 8];
    // SAFETY: NEON is available on arm64 macOS and each array has the required lanes.
    unsafe {
        let acc = vld1q_u64(accumulators.as_ptr());
        let duplicate = vmov_n_u32(6);
        let low = vmlal_u32(acc, duplicate, duplicate);
        let high = vmlal_high_u32(acc, vld1q_u32(lhs.as_ptr()), vld1q_u32(rhs.as_ptr()));
        let narrow = vmovn_u64(high);
        let combined = vcombine_u64(vcreate_u64(u64::MAX - 17), vcreate_u64(0x0908_0706_0504_0302));

        assert_eq!(vgetq_lane_u64::<0>(low), 20);
        assert_eq!(vgetq_lane_u64::<1>(low), accumulators[1] + 36);
        assert_eq!(
            vgetq_lane_u64::<0>(high),
            accumulators[0].wrapping_add(u32::MAX as u64 * u32::MAX as u64)
        );
        assert_eq!(vgetq_lane_u64::<1>(high), accumulators[1] + 0x4_0000_0000);
        assert_eq!(vget_lane_u32::<0>(narrow), vgetq_lane_u64::<0>(high) as u32);
        assert_eq!(vget_lane_u32::<1>(narrow), 0x42);
        assert_eq!(vgetq_lane_u64::<0>(combined), u64::MAX - 17);
        assert_eq!(vgetq_lane_u64::<1>(combined), 0x0908_0706_0504_0302);
        println!("{} {}", vgetq_lane_u64::<0>(high), vgetq_lane_u64::<1>(high));
    }
}

fn main() {
    #[cfg(target_arch = "aarch64")]
    check();
}
