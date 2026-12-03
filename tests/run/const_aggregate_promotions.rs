use std::borrow::Cow;

struct Attribute {
    id: u64,
}

impl Attribute {
    const fn new(id: u64) -> Self {
        Self { id }
    }
}

const COLOR: Attribute = Attribute::new(5);
const WEIGHT: Attribute = Attribute::new(6);

#[derive(Clone, Copy)]
enum Encoding {
    Normalized,
}

fn attributes() -> Cow<'static, [(u64, Encoding)]> {
    (&[
        (COLOR.id, Encoding::Normalized),
        (WEIGHT.id, Encoding::Normalized),
    ])
        .into()
}

const fn bytes(n: u8) -> [u8; 1] {
    [b'A' + n % 26]
}

struct Text<const N: u8>;

impl<const N: u8> Text<N> {
    const STRING: &'static str = {
        // SAFETY: bytes returns exactly one ASCII byte.
        unsafe { core::mem::transmute(&bytes(N) as &[u8]) }
    };
}

fn count<const N: usize>() -> &'static [usize; 1] {
    &[N]
}

fn label<const N: u8>(value: Option<&[u8; 1]>) -> &[u8; 1] {
    value.unwrap_or(&const { bytes(N) })
}

fn main() {
    let attributes = attributes();
    println!(
        "{} {} {} {} {}",
        attributes[0].0,
        attributes[1].0,
        Text::<2>::STRING,
        count::<11>()[0],
        label::<4>(None)[0]
    );
}
