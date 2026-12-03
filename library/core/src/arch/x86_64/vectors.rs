//! Floating-point SIMD storage and lane formatting.
use crate::fmt::{self, Debug, Formatter};

macro_rules! vector {
    ($name:ident, $lane:ty, $lanes:literal, $align:literal $(, $view:ident)?) => {
        #[repr(C, align($align))]
        #[derive(Clone, Copy)]
        pub struct $name(pub(crate) [$lane; $lanes]);

        impl Debug for $name {
            fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
                let mut tuple = formatter.debug_tuple(crate::stringify!($name));
                for &lane in &self.0 {
                    tuple.field(&$($view)?(lane));
                }
                tuple.finish()
            }
        }
    };
}

vector!(__m128, f32, 4, 16);
vector!(__m128d, f64, 2, 16);
vector!(__m128bh, u16, 8, 16);
vector!(__m128h, u16, 8, 16, Half);
vector!(__m256, f32, 8, 32);
vector!(__m256d, f64, 4, 32);
vector!(__m256bh, u16, 16, 32);
vector!(__m256h, u16, 16, 32, Half);
vector!(__m512, f32, 16, 64);
vector!(__m512d, f64, 8, 64);
vector!(__m512bh, u16, 32, 64);
vector!(__m512h, u16, 32, 64, Half);

struct Half(u16);

const BINARY_SCALE: u128 = 1 << 24;

/// Magnitude in units of the smallest binary16 subnormal.
fn half_units(bits: u16) -> u128 {
    let fraction = (bits & 0x03ff) as u128;
    let exponent = bits >> 10;
    if exponent == 0 { fraction } else { (1024 + fraction) << (exponent - 1) }
}

/// Coarsest decimal step with a coefficient that rounds to this lane.
fn half_decimal(bits: u16) -> (u32, i32) {
    let value = half_units(bits);
    // Twice the midpoints with the neighboring binary16 values. At the
    // largest finite value the next endpoint is the overflow threshold.
    let lower = value + half_units(bits - 1);
    let upper = value + half_units(bits + 1);
    let even = bits & 1 == 0;
    for exponent in (-12i32..=4).rev() {
        let decimal = 10u128.pow((-exponent).max(0) as u32);
        let binary = BINARY_SCALE * 10u128.pow(exponent.max(0) as u32);
        let scaled = value * decimal;
        let floor = scaled / binary;
        // Shortest formatting chooses the greater magnitude on a decimal
        // tie. The return trip to binary16 rounds halfway to even.
        let nearest = (2 * (scaled % binary) >= binary) as u128;
        for candidate in [floor + nearest, floor + 1 - nearest] {
            let twice = 2 * candidate * binary;
            let low = lower * decimal;
            let high = upper * decimal;
            if (low < twice && twice < high) || (even && (twice == low || twice == high)) {
                return (candidate as u32, exponent);
            }
        }
    }
    crate::unreachable!("every finite binary16 value has a decimal within these steps")
}

impl Debug for Half {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let bits = self.0 & 0x7fff;
        let sign = ((self.0 & 0x8000) as u32) << 16;
        if bits == 0 || bits >= 0x7c00 || formatter.precision().is_some() {
            let magnitude = if bits >= 0x7c00 {
                f32::from_bits(0x7f80_0000 | (((bits & 0x03ff) as u32) << 13))
            } else {
                half_units(bits) as f32 / BINARY_SCALE as f32
            };
            // Binary16 magnitudes are exact in binary32. With explicit
            // precision, both formats round the same numeric value.
            return Debug::fmt(&f32::from_bits(magnitude.to_bits() | sign), formatter);
        }
        if sign != 0 {
            formatter.write_str("-")?;
        } else if formatter.sign_plus() {
            formatter.write_str("+")?;
        }
        let (coefficient, exponent) = half_decimal(bits);
        if half_units(bits) * 10_000 < BINARY_SCALE {
            let fractional_digits = coefficient.ilog10();
            let exponent = exponent + fractional_digits as i32;
            if fractional_digits == 0 {
                return crate::write!(formatter, "{coefficient}e{exponent}");
            }
            let scale = 10u32.pow(fractional_digits);
            let (whole, fraction) = (coefficient / scale, coefficient % scale);
            let width = fractional_digits as usize;
            return crate::write!(formatter, "{whole}.{fraction:0width$}e{exponent}");
        }
        if exponent >= 0 {
            let whole = coefficient * 10u32.pow(exponent as u32);
            return crate::write!(formatter, "{whole}.0");
        }
        let width = (-exponent) as usize;
        let scale = 10u32.pow(width as u32);
        let (whole, fraction) = (coefficient / scale, coefficient % scale);
        crate::write!(formatter, "{whole}.{fraction:0width$}")
    }
}
