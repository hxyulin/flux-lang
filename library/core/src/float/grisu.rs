// Adapted from Rust core num/flt2dec/strategy/grisu (Rust Project Contributors), MIT OR Apache-2.0.
//! The shortest digits of most floats, by Grisu3: "Printing Floating-Point
//! Numbers Quickly and Accurately with Integers", Florian Loitsch, 2010.
//!
//! It computes with 64 bits. When their error leaves the digits in doubt,
//! about once in 200 floats, it gives up.

use crate::option::Option::{self, None, Some};

/// `f * 2^e`.
#[derive(Clone, Copy)]
struct Fp {
    f: u64,
    e: i32,
}

impl Fp {
    /// With its highest bit set.
    fn normalize(self) -> Fp {
        let zeros = self.f.leading_zeros();
        Fp { f: self.f << zeros, e: self.e - zeros as i32 }
    }

    /// The rounded product.
    fn mul(self, other: Fp) -> Fp {
        let product = self.f as u128 * other.f as u128;
        let f = (product >> 64) as u64 + (product as u64 >> 63);
        Fp { f, e: self.e + other.e + 64 }
    }
}

/// The product of a normalized number and the power of ten picked for it
/// has an exponent from `ALPHA` to `GAMMA`.
const ALPHA: i32 = -60;
const GAMMA: i32 = -32;

/// The coefficient and the power of ten of the shortest decimal that is
/// nearest to `mantissa * 2^exponent`, whose neighbours are a step of 1
/// above and, if `closer_lower`, a half below.
pub(super) fn shortest(mantissa: u64, exponent: i32, closer_lower: bool) -> Option<(u64, i32)> {
    // The bounds of what rounds to the number.
    let exponent = exponent - 2;
    let plus = Fp { f: 4 * mantissa + 2, e: exponent }.normalize();
    let shift = exponent - plus.e;
    let minus = Fp { f: (4 * mantissa - if closer_lower { 1 } else { 2 }) << shift, e: plus.e };
    let v = Fp { f: (4 * mantissa) << shift, e: plus.e };

    let (first, last) = (CACHED_POW10[0].1, CACHED_POW10[80].1);
    let index = (GAMMA - plus.e - 64 - first) * 80 / (last - first);
    let (f, e, power) = CACHED_POW10[index as usize];
    let cached = Fp { f, e };
    debug_assert!(ALPHA - plus.e - 64 <= e && e <= GAMMA - plus.e - 64);

    // Each product is off by less than 1, so the true bounds are within
    // these. Any digits between them will do until they are checked.
    let plus = plus.mul(cached);
    let v = v.mul(cached).f;
    let plus1 = plus.f + 1;
    let delta1 = plus1 - (minus.mul(cached).f - 1);
    let e = -plus.e as u32;
    let fraction = (1u64 << e) - 1;

    // The integral part's digits.
    let mut remainder = plus1 >> e;
    let mut kappa = remainder.ilog10();
    let mut ten_kappa = 10u64.pow(kappa);
    let mut digits = 0;
    loop {
        digits = digits * 10 + remainder / ten_kappa;
        remainder %= ten_kappa;
        let left = (remainder << e) + (plus1 & fraction);
        if left < delta1 {
            let digits = round_and_weed(digits, left, delta1, plus1 - v, ten_kappa << e, 1)?;
            return Some((digits, kappa as i32 - power));
        }
        if kappa == 0 {
            break;
        }
        kappa -= 1;
        ten_kappa /= 10;
    }

    // The fractional part's, with the error growing.
    let mut remainder = plus1 & fraction;
    let mut threshold = delta1 & fraction;
    let mut ulp = 1;
    let mut exponent10 = -power;
    loop {
        remainder *= 10;
        threshold *= 10;
        ulp *= 10;
        exponent10 -= 1;
        digits = digits * 10 + (remainder >> e);
        remainder &= fraction;
        if remainder < threshold {
            let error = (plus1 - v) * ulp;
            let digits = round_and_weed(digits, remainder, threshold, error, 1 << e, ulp)?;
            return Some((digits, exponent10));
        }
    }
}

/// Lowers the last digit to get the decimal nearest to `v`, `plus1v` below
/// the upper bound. `None` if that may not be it, or be out of bounds.
fn round_and_weed(
    mut digits: u64,
    remainder: u64,
    threshold: u64,
    plus1v: u64,
    ten_kappa: u64,
    ulp: u64,
) -> Option<u64> {
    // `v` is between these.
    let down = plus1v + ulp;
    let up = plus1v - ulp;
    let mut w = remainder;
    while w < up
        && threshold - w >= ten_kappa
        && (w + ten_kappa < up || up - w >= w + ten_kappa - up)
    {
        digits -= 1;
        w += ten_kappa;
    }
    if w < down
        && threshold - w >= ten_kappa
        && (w + ten_kappa < down || down - w >= w + ten_kappa - down)
    {
        return None;
    }
    if 2 * ulp <= w && w <= threshold - 4 * ulp { Some(digits) } else { None }
}

/// Rounded powers of ten: `(f, e, k)` is `f * 2^e`, about `10^k`.
static CACHED_POW10: [(u64, i32, i32); 81] = [
    (0xe61acf033d1a45df, -1087, -308),
    (0xab70fe17c79ac6ca, -1060, -300),
    (0xff77b1fcbebcdc4f, -1034, -292),
    (0xbe5691ef416bd60c, -1007, -284),
    (0x8dd01fad907ffc3c, -980, -276),
    (0xd3515c2831559a83, -954, -268),
    (0x9d71ac8fada6c9b5, -927, -260),
    (0xea9c227723ee8bcb, -901, -252),
    (0xaecc49914078536d, -874, -244),
    (0x823c12795db6ce57, -847, -236),
    (0xc21094364dfb5637, -821, -228),
    (0x9096ea6f3848984f, -794, -220),
    (0xd77485cb25823ac7, -768, -212),
    (0xa086cfcd97bf97f4, -741, -204),
    (0xef340a98172aace5, -715, -196),
    (0xb23867fb2a35b28e, -688, -188),
    (0x84c8d4dfd2c63f3b, -661, -180),
    (0xc5dd44271ad3cdba, -635, -172),
    (0x936b9fcebb25c996, -608, -164),
    (0xdbac6c247d62a584, -582, -156),
    (0xa3ab66580d5fdaf6, -555, -148),
    (0xf3e2f893dec3f126, -529, -140),
    (0xb5b5ada8aaff80b8, -502, -132),
    (0x87625f056c7c4a8b, -475, -124),
    (0xc9bcff6034c13053, -449, -116),
    (0x964e858c91ba2655, -422, -108),
    (0xdff9772470297ebd, -396, -100),
    (0xa6dfbd9fb8e5b88f, -369, -92),
    (0xf8a95fcf88747d94, -343, -84),
    (0xb94470938fa89bcf, -316, -76),
    (0x8a08f0f8bf0f156b, -289, -68),
    (0xcdb02555653131b6, -263, -60),
    (0x993fe2c6d07b7fac, -236, -52),
    (0xe45c10c42a2b3b06, -210, -44),
    (0xaa242499697392d3, -183, -36),
    (0xfd87b5f28300ca0e, -157, -28),
    (0xbce5086492111aeb, -130, -20),
    (0x8cbccc096f5088cc, -103, -12),
    (0xd1b71758e219652c, -77, -4),
    (0x9c40000000000000, -50, 4),
    (0xe8d4a51000000000, -24, 12),
    (0xad78ebc5ac620000, 3, 20),
    (0x813f3978f8940984, 30, 28),
    (0xc097ce7bc90715b3, 56, 36),
    (0x8f7e32ce7bea5c70, 83, 44),
    (0xd5d238a4abe98068, 109, 52),
    (0x9f4f2726179a2245, 136, 60),
    (0xed63a231d4c4fb27, 162, 68),
    (0xb0de65388cc8ada8, 189, 76),
    (0x83c7088e1aab65db, 216, 84),
    (0xc45d1df942711d9a, 242, 92),
    (0x924d692ca61be758, 269, 100),
    (0xda01ee641a708dea, 295, 108),
    (0xa26da3999aef774a, 322, 116),
    (0xf209787bb47d6b85, 348, 124),
    (0xb454e4a179dd1877, 375, 132),
    (0x865b86925b9bc5c2, 402, 140),
    (0xc83553c5c8965d3d, 428, 148),
    (0x952ab45cfa97a0b3, 455, 156),
    (0xde469fbd99a05fe3, 481, 164),
    (0xa59bc234db398c25, 508, 172),
    (0xf6c69a72a3989f5c, 534, 180),
    (0xb7dcbf5354e9bece, 561, 188),
    (0x88fcf317f22241e2, 588, 196),
    (0xcc20ce9bd35c78a5, 614, 204),
    (0x98165af37b2153df, 641, 212),
    (0xe2a0b5dc971f303a, 667, 220),
    (0xa8d9d1535ce3b396, 694, 228),
    (0xfb9b7cd9a4a7443c, 720, 236),
    (0xbb764c4ca7a44410, 747, 244),
    (0x8bab8eefb6409c1a, 774, 252),
    (0xd01fef10a657842c, 800, 260),
    (0x9b10a4e5e9913129, 827, 268),
    (0xe7109bfba19c0c9d, 853, 276),
    (0xac2820d9623bf429, 880, 284),
    (0x80444b5e7aa7cf85, 907, 292),
    (0xbf21e44003acdd2d, 933, 300),
    (0x8e679c2f5e44ff8f, 960, 308),
    (0xd433179d9c8cb841, 986, 316),
    (0x9e19db92b4e31ba9, 1013, 324),
    (0xeb96bf6ebadf77d9, 1039, 332),
];
