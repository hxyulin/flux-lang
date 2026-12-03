#[derive(PartialEq)]
struct Wire(&'static [u8]);

const ACCEPT: Wire = Wire(b"OK");
const WAIT: Wire = Wire(&[87, 65, 73, 84]);
const OK_BYTES: &[u8] = b"OK";
const EMPTY: Wire = Wire(b"");

const fn code(value: Wire) -> u8 {
    match value {
        ACCEPT => 1,
        WAIT => 2,
        EMPTY => 3,
        _ => 9,
    }
}

const fn bytes(value: &[u8]) -> bool {
    match value {
        OK_BYTES => true,
        _ => false,
    }
}

const CODES: [u8; 4] = [
    code(Wire(&[79, 75])),
    code(Wire(b"WAIT")),
    code(Wire(b"")),
    code(Wire(b"OX")),
];
const CHECK: bool = bytes(b"OK") && !bytes(b"OX") && !bytes(b"O");

fn main() {
    let copy: &'static [u8] = Box::leak(Box::new([79, 75]));
    assert_eq!(code(Wire(copy)), 1);
    assert!(bytes(copy));
    assert_eq!(code(Wire(b"WAIT!")), 9);
    assert!(CHECK);
    println!("{CODES:?}");
}
