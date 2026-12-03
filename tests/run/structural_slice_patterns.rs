#[derive(PartialEq)]
struct Part(u16, bool);

const CLIENT: &[usize] = &[1, 3, 6, 1, 5, 5, 7, 3, 2];
const SERVER: &[usize] = &[1, 3, 6, 1, 5, 5, 7, 3, 1];
const PARTS: &[Part] = &[Part(513, true), Part(1027, false)];

const fn usage(values: &[usize]) -> u8 {
    match values {
        CLIENT => 2,
        SERVER => 1,
        _ => 0,
    }
}

const fn parts(values: &[Part]) -> bool {
    match values {
        PARTS => true,
        _ => false,
    }
}

const NUMBERS: [u8; 2] = [
    usage(&[1, 3, 6, 1, 5, 5, 7, 3, 2]),
    usage(&[1, 3, 6, 1, 5, 5, 7, 3, 1]),
];
const EXACT: bool = parts(&[Part(513, true), Part(1027, false)]);

fn main() {
    let parts_copy = [Part(513, true), Part(1027, false)];
    let other = [Part(513, true), Part(1027, true)];
    assert!(parts(&parts_copy));
    assert!(!parts(&other));
    assert!(!parts(&parts_copy[..1]));
    assert!(EXACT);
    println!("{NUMBERS:?}");
}
