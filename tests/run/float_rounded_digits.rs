//! `{:.N}` rounds the exact binary value, and ties go to the even digit.
use std::hint::black_box;

fn main() {
    let values = [
        0.0, -0.0, 0.5, 1.5, 2.5, -2.5, 0.125, 0.375, 0.1, 0.25, 0.35, 1.005, 2.675, 9.995, 99.9999,
        0.05, 0.005, 1e-5, 1e-300, 5e-324, 123456789.987654321, 1e15, 1e16, 1.8446744073709552e19,
        3.402e38, 1e100, f64::MAX, f64::MIN_POSITIVE, f64::INFINITY, f64::NEG_INFINITY, f64::NAN,
        4503599627370496.5, 9007199254740993.0, 0.9999999999999999,
    ];
    for value in values {
        let v = black_box(value);
        println!("{v:.0} {v:.1} {v:.2} {v:.3} {v:.6}");
        println!("{v:.17} {v:+.2} {v:12.3}| {v:<12.1}| {v:012.2}");
    }
    for value in [0.1f32, 0.5, 1.5, 16777216.0, 3.4028235e38, 1e-45, 0.15, 2.5, -7.25] {
        let v = black_box(value);
        println!("{v:.0} {v:.1} {v:.3} {v:.9}");
    }
    let mut x = 0.001f64;
    let mut length = 0;
    for i in 0..4000 {
        let digits = i % 12;
        length += format!("{x:.digits$}").len();
        x *= 1.0123;
    }
    println!("{length}");
}
