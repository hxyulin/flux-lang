trait ByteSource<'a> {
    const KIND: &'static str;

    fn bytes(self) -> &'a [u8];
}

impl<'a, const N: usize> ByteSource<'a> for &'a [u8; N] {
    const KIND: &'static str = "array";

    fn bytes(self) -> &'a [u8] {
        self
    }
}

struct Values<'a, const N: usize>(&'a [[u8; N]]);

fn first_byte<const N: usize>(value: &[u8; N]) -> u8 {
    value[0]
}

impl<'a, const N: usize> Values<'a, N> {
    fn first_bytes(&self) -> impl Iterator<Item = u8> + '_ {
        self.0.iter().map(first_byte)
    }
}

fn describe<'a, T: ByteSource<'a>>(source: T) {
    println!("{}: {:?}", T::KIND, source.bytes());
}

fn main() {
    let rows = [[1u8, 2], [3, 4]];
    describe(&rows[0]);
    let values = Values(&rows);
    println!("{:?}", values.first_bytes().collect::<Vec<_>>());
}
