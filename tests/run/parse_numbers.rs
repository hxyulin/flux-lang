//! Parsing integers and floats: the limits of each type, the kinds of error,
//! and texts on both sides of the fast paths.
use std::fmt::Debug;
use std::str::FromStr;

fn show<T: FromStr<Err: Debug> + Debug>(texts: &[&str]) {
    for text in texts {
        println!("{text:?}: {:?}", text.parse::<T>());
    }
}

macro_rules! integers {
    ($($t:ty),*) => { $(
        println!("{}", stringify!($t));
        let (min, max) = (<$t>::MIN as i128, <$t>::MAX as u128);
        for value in [0, 1, 9, 10, 99, 100, 127, 128, 255, 256] {
            println!("{:?}", value.to_string().parse::<$t>());
        }
        for step in 0..12u128 {
            println!("{:?}", (max - step).to_string().parse::<$t>());
            println!("{:?}", max.checked_add(step).map(|v| v.to_string().parse::<$t>()));
            println!("{:?}", (min + step as i128).to_string().parse::<$t>());
            println!("{:?}", min.checked_sub(step as i128).map(|v| v.to_string().parse::<$t>()));
        }
        println!("{:?}", format!("{}0", max).parse::<$t>());
        println!("{:?}", format!("{}x", max).parse::<$t>());
        println!("{:?}", format!("x{}", max).parse::<$t>());
        println!("{:?}", format!("+000000000000000000000000000000000000000000000{}", max).parse::<$t>());
        println!("{:?}", format!("-000000000000000000000000000000000000000000000{}", 1).parse::<$t>());
        show::<$t>(&["", "+", "-", "+-1", "--1", "++1", "-0", "+0", "1_0", " 1", "1 ", "1-", "1+", "\u{661}",
            "12345/", "12345:", "0x10", "1e3", "/", ":", "00000000000000000000", "0000000000000000000a"]);
        for radix in [2, 3, 8, 10, 11, 16, 17, 35, 36] {
            for text in ["", "-", "+", "0", "1", "2", "7", "8", "9", "a", "A", "f", "F", "g", "G", "z", "Z", "@", "`", "{", "[",
                "10", "-10", "+10", "ff", "fF", "7f", "80", "-80", "-81", "100", "zz", "zzzzzz", "1111111", "11111111",
                "ffff", "7fff", "-8000", "ffffffff", "7fffffff", "-80000000", "-80000001", "ffffffffffffffff",
                "7fffffffffffffff", "-8000000000000000", "-8000000000000001", "10000000000000000", "fffffffffffffffg"] {
                println!("{radix} {text} {:?}", <$t>::from_str_radix(text, radix));
            }
            for value in [<$t>::MAX, <$t>::MAX / 3, <$t>::MIN, <$t>::MIN / 5] {
                let mut digits = Vec::new();
                let mut rest = value;
                while rest != 0 || digits.is_empty() {
                    let digit = (rest % radix as $t) as i128;
                    digits.push(std::char::from_digit(digit.unsigned_abs() as u32, radix).unwrap());
                    rest /= radix as $t;
                }
                if (value as i128) < 0 && <$t>::MIN != 0 { digits.push('-'); }
                let text: String = digits.iter().rev().collect();
                assert_eq!(<$t>::from_str_radix(&text, radix), Ok(value));
                assert_eq!(<$t>::from_str_radix(&text.to_uppercase(), radix), Ok(value));
                println!("{:?}", <$t>::from_str_radix(&(text + "0"), radix));
            }
        }
    )* };
}

fn main() {
    integers!(u8, i8, u16, i16, u32, i32, u64, i64, usize, isize);
    show::<u128>(&["340282366920938463463374607431768211455", "340282366920938463463374607431768211456", "1", "-1", "-0"]);
    show::<i128>(&["170141183460469231731687303715884105727", "170141183460469231731687303715884105728",
        "-170141183460469231731687303715884105728", "-170141183460469231731687303715884105729"]);

    let floats = ["", "+", "-", ".", "+.", "-.", "e", "e5", ".e5", "1e", "1e+", "1e-", "1.e5", ".5", "5.", "+.5e1", "-0", "-0.0",
        "0", "00", "007.500", "1", "1.5", "-1.5", "+1.5", "3.14159", "2.5e10", "2.5E-10", "1e22", "1e23", "-1e22", "1e-22", "1e-23",
        "9007199254740991", "9007199254740992", "9007199254740993", "9007199254740991e22", "9007199254740993e22",
        "9007199254740991e-22", "9007199254740991.0", "900719925474099.3", "4503599627370497.5", "123456789012345678901234567890",
        "0.000000000000000000000000000000000000000000000000000001", "1e308", "1.7976931348623157e308", "1.7976931348623159e308",
        "1e309", "-1e309", "5e-324", "2.4703282292062327e-324", "2.4703282292062328e-324", "2.2250738585072014e-308",
        "2.2250738585072011e-308", "16777215", "16777216", "16777217", "16777217e10", "16777215e10", "16777215e11", "16777215e-10",
        "16777215e-11", "3.4028235e38", "3.4028236e38", "1e-45", "7e-46", "0.1", "0.2", "0.3", "0.30000000000000004", "8.5e-3",
        "1e400", "1e-400", "1e99999999999999999999", "1e-99999999999999999999", "0e99999999999999999999", "0.0e999",
        "inf", "INF", "Inf", "+inf", "-inf", "infinity", "-Infinity", "infinit", "infinityx", "nan", "NaN", "-nan", "+NAN", "nanx",
        "i", "n", "1x", "x1", "1 ", " 1", "1_0", "1.2.3", "1e5.5", "1e5e5", "--1", "+-1", "0x10", "\u{661}", "1\u{661}", "A", "@", "`"];
    for text in floats {
        let (wide, narrow) = (text.parse::<f64>(), text.parse::<f32>());
        println!("{text:?}: {:x?} {wide:?} {:x?} {narrow:?}", wide.clone().map(f64::to_bits), narrow.clone().map(f32::to_bits));
    }
    // Each prints as the shortest text that gives it back.
    let mut state = 1u64;
    for _ in 0..4000 {
        state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        let short = (state >> 12) as f64 / [1.0, 10.0, 1e3, 1e9, 1e17][(state >> 5) as usize % 5];
        for value in [f64::from_bits(state), short] {
            if value.is_finite() {
                assert_eq!(value.to_string().parse::<f64>().unwrap().to_bits(), value.to_bits());
                assert_eq!(format!("{value:e}").parse::<f64>().unwrap().to_bits(), value.to_bits());
            }
        }
        let value = f32::from_bits((state >> 32) as u32);
        if value.is_finite() {
            assert_eq!(value.to_string().parse::<f32>().unwrap().to_bits(), value.to_bits());
            assert_eq!(format!("{value:e}").parse::<f32>().unwrap().to_bits(), value.to_bits());
        }
    }
}
