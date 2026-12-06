// Case conversion converts leading ASCII eight bytes at a time, then
// character by character; every boundary between the two must agree.
fn main() {
    let samples = [
        "",
        "a",
        "abcdefg",
        "abcdefgh",
        "abcdefghi",
        "Hello, World! 0123456789 @[`{ az AZ",
        "The quick brown fox jumps over the lazy dog",
        "ascii prefix then ünïcödé and more ascii after",
        "12345678ΣΑΣ σ word ΣΑΣ.",
        "eight b.ΌΣΟΣ",
        "ß straße ǅ ﬁ İ",
        "\u{7f}\u{80}~ mixed \u{10ffff} end",
    ];
    let mut checksum = 0u64;
    for (index, sample) in samples.iter().enumerate() {
        let upper = sample.to_uppercase();
        let lower = sample.to_lowercase();
        println!("{index}: {upper:?} {lower:?}");
        for byte in upper.bytes().chain(lower.bytes()) {
            checksum = checksum.wrapping_mul(31).wrapping_add(u64::from(byte));
        }
    }
    let mut long = String::new();
    for i in 0..300u32 {
        long.push(char::from(b'A' + (i % 58) as u8));
    }
    long.push('é');
    long.push_str("tail TAIL");
    println!("{}", long.to_uppercase().len() + long.to_lowercase().len());
    println!("{}", long.to_lowercase() == long.chars().flat_map(char::to_lowercase).collect::<String>());
    println!("{}", long.to_uppercase() == long.chars().flat_map(char::to_uppercase).collect::<String>());
    std::process::exit((checksum % 200) as i32);
}
