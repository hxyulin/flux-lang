//! The classes and ASCII case of every byte and every character.
const BYTES: [(&str, fn(&u8) -> bool); 11] = [
    ("ascii", u8::is_ascii),
    ("alphabetic", u8::is_ascii_alphabetic),
    ("uppercase", u8::is_ascii_uppercase),
    ("lowercase", u8::is_ascii_lowercase),
    ("alphanumeric", u8::is_ascii_alphanumeric),
    ("digit", u8::is_ascii_digit),
    ("hexdigit", u8::is_ascii_hexdigit),
    ("punctuation", u8::is_ascii_punctuation),
    ("graphic", u8::is_ascii_graphic),
    ("whitespace", u8::is_ascii_whitespace),
    ("control", u8::is_ascii_control),
];

fn classes(c: char) -> u32 {
    [
        c.is_ascii(),
        c.is_ascii_alphabetic(),
        c.is_ascii_uppercase(),
        c.is_ascii_lowercase(),
        c.is_ascii_alphanumeric(),
        c.is_ascii_digit(),
        c.is_ascii_hexdigit(),
        c.is_ascii_punctuation(),
        c.is_ascii_graphic(),
        c.is_ascii_whitespace(),
        c.is_ascii_control(),
        c.is_control(),
        c.is_lowercase(),
        c.is_uppercase(),
        c.is_alphabetic(),
        c.is_alphanumeric(),
        c.is_numeric(),
        c.is_whitespace(),
        c.is_digit(10),
        c.is_digit(36),
    ]
    .into_iter()
    .fold(0, |bits, class| bits << 1 | class as u32)
}

// In constants too.
const LETTERS: usize = {
    let (mut count, mut byte) = (0, 0u8);
    while byte < u8::MAX {
        count += byte.is_ascii_alphabetic() as usize;
        count += (byte.to_ascii_uppercase() != byte.to_ascii_lowercase()) as usize;
        byte += 1;
    }
    count
};

fn main() {
    for (name, class) in BYTES {
        let mut bits = [0u32; 8];
        for byte in 0..=u8::MAX {
            bits[byte as usize / 32] |= (class(&byte) as u32) << (byte % 32);
            assert_eq!(byte.is_ascii() && class(&byte), class(&byte), "{name} {byte}");
        }
        println!("{name}: {bits:08x?}");
    }
    let upper: Vec<u8> = (0..=u8::MAX).map(|byte| byte.to_ascii_uppercase()).collect();
    let lower: Vec<u8> = (0..=u8::MAX).map(|byte| byte.to_ascii_lowercase()).collect();
    println!("{upper:?}\n{lower:?}\n{LETTERS}");

    for c in '\0'..='\u{17f}' {
        print!("{:x} {:x} {:x} ", classes(c), c.to_ascii_uppercase() as u32, c.to_ascii_lowercase() as u32);
    }
    println!();
    // A digest for each 4,096 characters.
    let mut digest = 0u64;
    for c in '\0'..=char::MAX {
        for value in [classes(c), c.to_ascii_uppercase() as u32, c.to_ascii_lowercase() as u32] {
            digest = (digest ^ u64::from(value)).wrapping_mul(0x100_0000_01b3);
        }
        if c as u32 % 4096 == 4095 {
            print!("{digest:x} ");
        }
    }
    println!();
    println!("{}", "straSSe".eq_ignore_ascii_case("STRAssE"));
    println!("{}", "[a]".eq_ignore_ascii_case("{A}"));
}
