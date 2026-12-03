#[cfg(target_arch = "aarch64")]
mod arm {
    use core::arch::aarch64::*;

    #[target_feature(enable = "neon")]
    fn words(value: uint32x4_t) -> [u32; 4] {
        [
            vgetq_lane_u32::<0>(value),
            vgetq_lane_u32::<1>(value),
            vgetq_lane_u32::<2>(value),
            vgetq_lane_u32::<3>(value),
        ]
    }

    pub fn run() {
        let mut seed = 0xd28f_5d11u32;
        for offset in 0..12 {
            let mut input = [0u32; 16];
            for item in &mut input {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                *item = seed;
            }
            // SAFETY: Apple arm64 provides the SHA2 target feature. Every
            // vector load reads four initialized words in the array.
            unsafe {
                let a = vld1q_u32(input.as_ptr());
                let b = vld1q_u32(input.as_ptr().add(4));
                let c = vld1q_u32(input.as_ptr().add(8));
                let d = vld1q_u32(input.as_ptr().add(12));
                let e = input[offset];
                println!(
                    "{:?} {:?} {:?}",
                    words(vsha1cq_u32(a, e, c)),
                    words(vsha1pq_u32(a, e, d)),
                    words(vsha1mq_u32(b, e, c))
                );
                let partial = vsha1su0q_u32(a, b, c);
                println!(
                    "{} {:?} {:?}",
                    vsha1h_u32(e),
                    words(partial),
                    words(vsha1su1q_u32(partial, d))
                );
            }
        }
    }
}

fn main() {
    #[cfg(target_arch = "aarch64")]
    arm::run();
}
