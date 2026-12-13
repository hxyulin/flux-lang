fn digits(a: u8, b: u8, c: u8) -> u32 {
    a as u32 * 1_000_000 + b as u32 * 1_000 + c as u32
}

fn signed(value: i8) -> i8 {
    value
}

fn main() {
    let result = digits(155 + 100, 210 - 201, 11 * 23);
    let negative = signed(12 - 87);
    println!("{result} {negative}");
}
