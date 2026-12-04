// Rounding, square root and absolute value over ordinary, boundary and
// arbitrary bit patterns, at run time and in constants.
macro_rules! check {
    ($name:ident, $float:ident, $int:ident, $random:expr, $edges:expr) => {
        fn $name() -> u64 {
            let mut state = 0x9e37_79b9_7f4a_7c15u64;
            let mut hash = 0u64;
            let mut add = |x: $float| {
                for y in [x.sqrt(), x.abs(), x.floor(), x.ceil(), x.trunc(), x.round(), x.round_ties_even(), x.fract()] {
                    // The payload and sign of a computed NaN are unspecified.
                    let bits = if y.is_nan() { 1 } else { y.to_bits() as u64 };
                    hash = (hash ^ bits).wrapping_mul(0x100_0000_01b3).rotate_left(17);
                }
            };
            for x in $edges {
                for x in [x, x.next_up(), x.next_down()] {
                    add(x);
                    add(-x);
                }
            }
            for i in 0..20_000 {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                add($float::from_bits((state >> $random) as $int));
                add(i as $float * 0.25 - 2500.0);
            }
            hash
        }
    };
}
check!(single, f32, u32, 32, [0.0f32, 0.5, 1.0, 1.5, 2.5, 8388607.5, 8388608.0, 16777216.0, f32::MAX, f32::MIN_POSITIVE, f32::INFINITY, f32::NAN]);
check!(double, f64, u64, 0, [0.0f64, 0.5, 1.0, 1.5, 2.5, 4503599627370495.5, 4503599627370496.0, 9007199254740992.0, f64::MAX, f64::MIN_POSITIVE, f64::INFINITY, f64::NAN]);

const ROUNDED: [f64; 8] = [
    (-0.5f64).ceil(), (-0.5f64).round(), 2.5f64.round_ties_even(), 2.5f64.round(),
    (-7.25f64).floor(), (-7.25f64).trunc(), (-7.25f64).abs(), 0.49999999999999994f64.round(),
];
const SINGLE: [f32; 3] = [(-1.5f32).floor(), 3.5f32.round_ties_even(), (-0.0f32).abs()];

fn main() {
    println!("{} {}", single(), double());
    println!("{ROUNDED:?} {SINGLE:?}");
    println!("{:?} {:?}", (-0.0f64).sqrt(), (-1.0f64).sqrt().is_nan());
}
