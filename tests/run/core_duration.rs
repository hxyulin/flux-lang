use core::time::Duration;
use std::time::Duration as Std;
const NORMALIZED: Duration = Duration::new(7, 2_500_000_123);
const SUM: Option<Duration> = Duration::new(1, 999_999_999).checked_add(Duration::from_nanos(2));
const PRODUCT: Duration = Duration::new(1, 750_000_000).saturating_mul(3);
const CHECKED_PRODUCT: Option<Duration> = Duration::new(1, 750_000_000).checked_mul(3);
const QUOTIENT: Option<Duration> = Duration::new(4, 7).checked_div(3);
const RATIO: f64 = Duration::new(2, 700_000_000)
    .div_duration_f64(Duration::new(5, 400_000_000));
fn hash(mut state: u64, text: &str) -> u64 {
    for byte in text.as_bytes() {
        state = (state ^ (*byte as u64)).wrapping_mul(1099511628211);
    }
    state
}
fn identity(value: Std) -> Duration {
    value
}
fn main() {
    assert_eq!(identity(NORMALIZED), Std::new(9, 500_000_123));
    assert_eq!(SUM, Some(Std::new(2, 1)));
    assert_eq!(Duration::default(), Std::ZERO);
    assert_eq!(Duration::MAX.checked_add(Std::from_nanos(1)), None);
    assert_eq!(PRODUCT, Duration::new(5, 250_000_000));
    assert_eq!(CHECKED_PRODUCT, Some(PRODUCT));
    let mut duration = Duration::new(1, 750_000_000);
    assert_eq!(duration * 3, PRODUCT);
    assert_eq!(3 * duration, PRODUCT);
    duration *= 3;
    assert_eq!(duration, PRODUCT);
    assert_eq!(Duration::MAX.checked_mul(0), Some(Duration::ZERO));
    assert_eq!(Duration::MAX.checked_mul(2), None);
    assert_eq!(Duration::new(u64::MAX / 3, 999_999_999).checked_mul(3), None);
    assert_eq!(QUOTIENT, Some(Duration::new(1, 333_333_335)));
    assert_eq!(Duration::new(4, 7) / 3, QUOTIENT.unwrap());
    let mut quotient = Duration::new(4, 7);
    quotient /= 3;
    assert_eq!(quotient, QUOTIENT.unwrap());
    assert_eq!(Duration::MAX.checked_div(0), None);
    assert_eq!((Duration::MAX / u32::MAX).as_nanos(), Duration::MAX.as_nanos() / u32::MAX as u128);
    assert_eq!(RATIO, 0.5);
    let scaled = Duration::new(2, 700_000_000);
    assert_eq!(scaled.mul_f32(3.14), Duration::new(8, 478_000_283));
    assert_eq!(scaled.mul_f64(3.14), Duration::new(8, 478_000_000));
    assert_eq!(scaled.div_f32(3.14), Duration::new(0, 859_872_583));
    assert_eq!(scaled.div_f64(3.14), Duration::new(0, 859_872_611));
    assert_eq!(scaled.mul_f32(0.0), Duration::ZERO);
    assert_eq!(scaled.div_f64(f64::INFINITY), Duration::ZERO);
    assert!(Duration::ZERO.div_duration_f64(Duration::ZERO).is_nan());
    assert!(Duration::from_nanos(1).div_duration_f64(Duration::ZERO).is_infinite());
    assert_eq!(Duration::MAX.saturating_mul(0), Duration::ZERO);
    assert_eq!(Duration::MAX.saturating_mul(2), Duration::MAX);
    assert_eq!(Duration::new(u64::MAX / 3, 999_999_999).saturating_mul(3), Duration::MAX);
    assert_eq!(Duration::ZERO.checked_sub(Std::from_nanos(1)), None);
    assert_eq!(
        Duration::new(4, 5) - Std::new(2, 7),
        Duration::new(1, 999_999_998)
    );
    let mut state = 1469598103934665603u64;
    let mut cases = 0;
    for secs in [0, 1, u64::MAX] {
        for nanos in [
            0,
            1,
            999,
            1000,
            1001,
            1499,
            1500,
            1999,
            999_999,
            1_000_000,
            1_000_001,
            999_499_999,
            999_500_000,
            999_999_999,
        ] {
            let d = Duration::new(secs, nanos);
            state = hash(state, &format!("{:?}", d));
            cases += 1;
            for precision in [0, 1, 2, 3, 6, 9, 10, 12, 64, 128] {
                for width in [0, 3, 20, 48] {
                    state = hash(state, &format!("{d:.precision$?}"));
                    state = hash(state, &format!("{d:多>+width$.precision$?}"));
                    state = hash(state, &format!("{d:🦀^width$.precision$?}"));
                    state = hash(state, &format!("{d:0width$.precision$?}"));
                    cases += 4;
                }
            }
        }
    }
    println!("core duration {} {} {:?}", cases, state, Duration::MAX);
}
