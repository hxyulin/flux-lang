#[cfg(target_arch = "aarch64")]
use core::{arch::aarch64::*, mem::transmute};

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
fn halfwords_and_rounding() {
    // SAFETY: the arrays and vectors have equal sizes and all bit patterns are valid.
    unsafe {
        let first: int16x4_t = transmute([i16::MAX, i16::MIN, -5_i16, 7]);
        let second: int16x4_t = transmute([1_i16, -1, 3, -4]);
        let added: [i16; 4] = transmute(vadd_s16(first, second));
        let subtracted: [i16; 4] = transmute(vsub_s16(first, second));
        let minimum: [i16; 4] = transmute(vmin_s16(first, second));
        let maximum: [i16; 4] = transmute(vmax_s16(first, second));
        let widened: [i32; 4] = transmute(vmovl_s16(first));
        let acc: int32x4_t = transmute([5_i32, -4, 100, 65_550]);
        let upper: int16x8_t = vcombine_s16(vdup_n_s16(0), first);
        let factors: int16x8_t = vcombine_s16(vdup_n_s16(0), second);
        let products = vmlal_s16(acc, first, second);
        assert_eq!(
            transmute::<int32x4_t, [i32; 4]>(products),
            transmute::<int32x4_t, [i32; 4]>(vmlal_high_s16(acc, upper, factors))
        );
        let narrowed = vmin_u16(vqmovun_s32(products), vdup_n_u16(65_000));
        let signed_lane = vget_lane_s16::<3>(vdup_n_s16(-17));
        let unsigned_lane = vget_lane_u16::<3>(narrowed);
        let floats: float32x4_t = transmute([-1.5_f32, 0.5, 12.5, f32::INFINITY]);
        let rounded: [u32; 4] = transmute(vcvtaq_u32_f32(floats));
        assert_eq!(rounded, [0, 1, 13, u32::MAX]);
        println!(
            "{added:?} {subtracted:?} {minimum:?} {maximum:?} {widened:?} {signed_lane} {unsigned_lane} {rounded:?}"
        );
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "rdm")]
fn rounding_multiply() {
    let c = vdup_n_s16(i16::MIN);
    // SAFETY: the arrays and vectors have equal sizes and all bit patterns are valid.
    unsafe {
        let a: int16x4_t = transmute([-1_i16, i16::MAX, i16::MIN, 3]);
        let b: int16x4_t = transmute([i16::MIN, i16::MAX, i16::MIN, 16_384]);
        let add = vqrdmlah_s16(a, b, c);
        let sub = vqrdmlsh_s16(a, b, c);
        let mul = vqrdmulh_s16(b, c);
        let a_wide = vcombine_s16(a, a);
        let b_wide = vcombine_s16(b, b);
        let c_wide = vcombine_s16(c, c);
        let add_wide = vqrdmlahq_s16(a_wide, b_wide, c_wide);
        let sub_wide = vqrdmlshq_s16(a_wide, b_wide, c_wide);
        let words_a: int32x4_t = transmute([-1_i32, i32::MAX, i32::MIN, 5]);
        let words_b: int32x4_t = transmute([i32::MIN, i32::MIN, i32::MAX, 1 << 30]);
        let words_c: int32x4_t = transmute([i32::MIN, i32::MIN, i32::MIN, 1]);
        let words = transmute::<[int32x4_t; 3], [[i32; 4]; 3]>([
            vqrdmlahq_s32(words_a, words_b, words_c),
            vqrdmlshq_s32(words_a, words_b, words_c),
            vqrdmulhq_s32(words_b, words_c),
        ]);
        let words_a = vget_low_s32(words_a);
        let words_b = vget_low_s32(words_b);
        let words_c = vget_low_s32(words_c);
        let low_words = transmute::<[int32x2_t; 3], [[i32; 2]; 3]>([
            vqrdmlah_s32(words_a, words_b, words_c),
            vqrdmlsh_s32(words_a, words_b, words_c),
            vqrdmulh_s32(words_b, words_c),
        ]);
        let half = transmute::<[int16x4_t; 3], [[i16; 4]; 3]>([add, sub, mul]);
        let wide = transmute::<[int16x8_t; 2], [[i16; 8]; 2]>([add_wide, sub_wide]);
        println!("{half:?} {wide:?} {words:?} {low_words:?}");
    }
}

fn main() {
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            // SAFETY: runtime feature detection confirms NEON support.
            unsafe { halfwords_and_rounding() };
        }
        if std::arch::is_aarch64_feature_detected!("rdm") {
            // SAFETY: runtime feature detection confirms RDM support.
            unsafe { rounding_multiply() };
        }
    }
}
