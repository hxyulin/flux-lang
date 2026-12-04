// Floats of every magnitude printed shortest and parsed back, and decimals
// near where rounding changes. Fast paths answer most of these and exact
// arithmetic the rest; the results must not tell which.

struct Digest(u64);

impl Digest {
    fn add(&mut self, text: &str) {
        for byte in text.bytes() {
            self.0 = (self.0 ^ byte as u64).wrapping_mul(0x100_0000_01b3);
        }
    }
}

fn double(x: f64, digest: &mut Digest) {
    let text = format!("{x:?}");
    let exponential = format!("{x:e}");
    if !x.is_nan() {
        assert_eq!(text.parse::<f64>().unwrap().to_bits(), x.to_bits(), "{text}");
        assert_eq!(exponential.parse::<f64>().unwrap().to_bits(), x.to_bits(), "{text}");
    }
    digest.add(&text);
    digest.add(&exponential);
}

fn single(x: f32, digest: &mut Digest) {
    let text = format!("{x:?}");
    if !x.is_nan() {
        assert_eq!(text.parse::<f32>().unwrap().to_bits(), x.to_bits(), "{text}");
    }
    digest.add(&text);
}

fn parse(text: &str, digest: &mut Digest) {
    let parsed = (text.parse::<f64>().map(f64::to_bits), text.parse::<f32>().map(f32::to_bits));
    digest.add(&format!("{parsed:?}"));
}

fn main() {
    let mut state = 88172645463325252u64;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    let mut digest = Digest(0);
    for exponent in 0..2047u64 {
        for fraction in [0, 1, 2, 1 << 51, (1 << 52) - 1, random() >> 12] {
            double(f64::from_bits(exponent << 52 | fraction), &mut digest);
        }
    }
    for exponent in 0..255u32 {
        for fraction in [0, 1, 2, 1 << 22, (1 << 23) - 1, random() as u32 >> 9] {
            single(f32::from_bits(exponent << 23 | fraction), &mut digest);
        }
    }
    println!("{:x}", digest.0);

    for _ in 0..4000 {
        double(f64::from_bits(random()), &mut digest);
        single(f32::from_bits(random() as u32), &mut digest);
        double(random() as f64, &mut digest);
        double((random() % 1_000_000) as f64 / 1000.0, &mut digest);
    }
    println!("{:x}", digest.0);

    // Decimals of every length and power of ten.
    for i in 0..8000 {
        let digits = random() >> (random() % 64);
        let power = (random() % 700) as i64 - 350;
        parse(&format!("{digits}e{power}"), &mut digest);
        parse(&format!("{digits}.{}e{}", random(), power / 7), &mut digest);
        parse(&format!("0.{:0>width$}", digits, width = i % 40 + 1), &mut digest);
    }
    println!("{:x}", digest.0);

    // Halfway between two floats, exactly or nearly: ties go to even.
    for _ in 0..1500 {
        let bits = random() >> 12 | (random() % 60 + 1023) << 52;
        let half = f64::from_bits(bits) as u128 * 2 + 1;
        let exact = format!("{}.5", half / 2);
        parse(&exact, &mut digest);
        parse(&format!("{exact}{}1", "0".repeat((bits % 900) as usize)), &mut digest);
        let odd = (1u128 << 53 | (random() >> 11) as u128) * 2 + 1;
        parse(&odd.to_string(), &mut digest);
        parse(&format!("{}", odd * 1000 - 1), &mut digest);
        let single = ((1u64 << 24 | random() >> 40) * 2 + 1) << (random() % 30);
        parse(&single.to_string(), &mut digest);
        parse(&format!("{single}.000000000000000000000000000001"), &mut digest);
    }
    println!("{:x}", digest.0);

    for text in [
        "1.7976931348623157e308", "1.7976931348623158e308", "1.7976931348623159e308", "1e309",
        "4.9406564584124654e-324", "2.4703282292062327e-324", "2.4703282292062328e-324",
        "2.2250738585072011e-308", "2.2250738585072014e-308", "3.4028235e38", "3.4028236e38",
        "7.0064923216240854e-46", "7.006492321624086e-46", "1.1754943508222875e-38",
        "9007199254740993", "9007199254740992.999999999999999999", "0.000000000000000000000e99999",
        "-0", "-0.0e-5", "1e-99999999999999999999", "1e99999999999999999999", "+.5", "5.", ".", "e5",
        "1e", "1e+", "1_0", " 1", "123456789012345678901234567890", "00000000000000000000001.5",
    ] {
        let f64_bits = text.parse::<f64>().map(f64::to_bits);
        println!("{text} {f64_bits:x?} {:?}", text.parse::<f32>());
    }
    println!("{:?} {} {:?} {}", 5e-324, 1e23, 9.5367431640625e-7, f32::MIN_POSITIVE);
}
