#[cfg(target_arch = "aarch64")]
fn main() {
    use std::arch::aarch64::*;
    use std::mem::transmute;

    let samples = [1u16, 10, 100, 2, 20, 200, 3, 30, 300, 4, 40, 400];
    let update = [5u16, 50, 500];
    let mut output = [0u16; 12];
    // SAFETY: Apple arm64 has NEON and each array covers the requested lanes.
    unsafe {
        let values = vld3_u16(samples.as_ptr());
        assert_eq!(transmute::<uint16x4_t, [u16; 4]>(values.0), [1, 2, 3, 4]);
        assert_eq!(
            transmute::<uint16x4_t, [u16; 4]>(values.1),
            [10, 20, 30, 40]
        );
        assert_eq!(
            transmute::<uint16x4_t, [u16; 4]>(values.2),
            [100, 200, 300, 400]
        );
        let updated = vld3_lane_u16(update.as_ptr(), values, 2);
        vst3_u16(output.as_mut_ptr(), updated);
        assert_eq!(output, [1, 10, 100, 2, 20, 200, 5, 50, 500, 4, 40, 400]);

        let mut selected = [0u16; 3];
        vst3_lane_u16::<1>(selected.as_mut_ptr(), updated);
        assert_eq!(selected, [2, 20, 200]);

        let floats = [1.25f32, -0.0];
        let duplicates = vld2q_dup_f32(floats.as_ptr());
        let mut lanes = [0.0f32; 8];
        vst2q_f32(lanes.as_mut_ptr(), duplicates);
        let expected = [1.25f32, -0.0, 1.25, -0.0, 1.25, -0.0, 1.25, -0.0];
        assert_eq!(lanes.map(f32::to_bits), expected.map(f32::to_bits));

        let mut copied = [0u16; 12];
        let contiguous = vld1_u16_x3(samples.as_ptr());
        vst1_u16_x3(copied.as_mut_ptr(), contiguous);
        assert_eq!(copied, samples);

        let value = 0x1234_5678_90ab_cdef_1213_1415_1617_1819u128;
        let mut target = 0u128;
        vstrq_p128(&raw mut target, vldrq_p128(&raw const value));
        assert_eq!(target, value);
    }
    println!("{output:?}");
}

#[cfg(not(target_arch = "aarch64"))]
fn main() {}
