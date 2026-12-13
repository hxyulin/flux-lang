pub fn from_code(code: u32) -> u32 {
    static CONVERT: fn(u32) -> Option<char> = char::from_u32;
    let unwrap: fn(Option<char>) -> char = Option::unwrap;
    unwrap(CONVERT(code)) as u32
}

#[allow(dead_code)]
fn main() {
    println!("{} {}", from_code(90), from_code(0x20ac));
}
