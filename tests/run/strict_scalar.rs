use std::num::{IntErrorKind, NonZeroI8, NonZeroU16, Saturating};

const SIGNED: i32 = (-3i32).strict_pow(3).strict_abs().strict_add_unsigned(15);
const SIGNED_DIFF: Option<i16> = 0u16.checked_signed_diff(32768);
const NONZERO: NonZeroU16 = match NonZeroU16::from_str_radix("2a", 16) {
    Ok(value) => value,
    Err(_) => panic!("valid nonzero integer"),
};

#[cfg(panic = "unwind")]
fn check_overflow_panics() {
    use std::panic::{catch_unwind, set_hook};

    set_hook(Box::new(|_| {}));
    assert!(catch_unwind(|| u8::MAX.strict_add(1)).is_err());
    assert!(catch_unwind(|| 16u8.strict_pow(2)).is_err());
    assert!(catch_unwind(|| i64::MIN.strict_div(-1)).is_err());
    assert!(catch_unwind(|| i64::MIN.strict_rem_euclid(-1)).is_err());
    assert!(catch_unwind(|| i64::MIN.strict_neg()).is_err());
    assert!(catch_unwind(|| 1u32.strict_shl(32)).is_err());
    assert!(catch_unwind(|| 0u32.strict_sub_signed(1)).is_err());
}

fn main() {
    assert_eq!(SIGNED, 42);
    assert_eq!(
        u128::MAX.carrying_mul_add(u128::MAX, u128::MAX, u128::MAX),
        (u128::MAX, u128::MAX)
    );
    assert_eq!(SIGNED_DIFF, Some(i16::MIN));
    assert_eq!(2u16.checked_signed_diff(u16::MAX), None);
    assert_eq!(128u8.highest_one(), Some(7));
    assert_eq!(0u128.highest_one(), None);
    assert_eq!((-1i64).isolate_highest_one(), i64::MIN);
    assert_eq!((-16i128).lowest_one(), Some(4));
    assert_eq!(8usize.bit_width(), 4);
    assert_eq!((-8isize).strict_div_euclid(3), -3);
    assert_eq!((-8isize).strict_rem_euclid(3), 1);
    assert_eq!(3u64.strict_add_signed(-2).strict_mul(6).strict_shr(1), 3);
    assert_eq!(0u128.wrapping_sub_signed(1), u128::MAX);
    assert_eq!(0u8.saturating_sub_signed(1), 0);
    assert_eq!(u8::MAX.saturating_sub_signed(-1), u8::MAX);
    assert_eq!(u128::MAX.checked_sub_signed(i128::MIN), None);
    assert_eq!(NONZERO.get(), 42);
    assert_eq!(NONZERO.count_ones().get(), 3);
    assert_eq!(NONZERO.isolate_highest_one().get(), 32);
    assert_eq!(NONZERO.isolate_lowest_one().get(), 2);
    assert_eq!(NONZERO.bit_width().get(), 6);
    assert_eq!(NONZERO.isqrt().get(), 6);
    assert_eq!(NONZERO.div_ceil(NonZeroU16::new(5).unwrap()).get(), 9);
    assert_eq!(NONZERO.midpoint(NonZeroU16::new(4).unwrap()).get(), 23);
    assert_eq!(
        NonZeroU16::from_str_radix("0", 2).unwrap_err().kind(),
        &IntErrorKind::Zero
    );
    let minimum = NonZeroI8::MIN;
    assert_eq!(minimum.checked_neg(), None);
    assert_eq!(minimum.saturating_neg(), NonZeroI8::MAX);
    assert_eq!(minimum.overflowing_abs(), (minimum, true));
    assert_eq!(minimum.unsigned_abs().cast_signed(), minimum);
    assert_eq!(minimum.cast_unsigned().get(), 128);
    assert_eq!(Saturating::<i16>::BITS, 16);
    assert_eq!(Saturating(i16::MIN).abs().0, i16::MAX);
    assert_eq!(Saturating(-42i16).signum().0, -1);
    assert!(Saturating(-1i16).is_negative());
    assert!(Saturating(1i16).is_positive());
    assert!(Saturating(8u32).is_power_of_two());
    assert_eq!(Saturating(8u32).rotate_right(4).rotate_left(4).0, 8);
    assert_eq!(Saturating::<u32>::from_be(Saturating(42u32).to_be()).0, 42);

    for a in 0..=u8::MAX {
        for b in 0..=u8::MAX {
            let carry = a ^ b;
            let add = a | b;
            let expected = a as u16 * b as u16 + carry as u16 + add as u16;
            let (low, high) = a.carrying_mul_add(b, carry, add);
            assert_eq!((low, high), (expected as u8, (expected >> 8) as u8));
        }
    }
    assert_eq!(u64::MAX.carrying_add(0, true), (0, true));
    assert_eq!(0u64.borrowing_sub(u64::MAX, true), (0, true));
    assert_eq!(usize::MAX.carrying_mul(2, 1), (usize::MAX, 1));
    #[cfg(panic = "unwind")]
    check_overflow_panics();
    println!("scalar arithmetic matches");
}
