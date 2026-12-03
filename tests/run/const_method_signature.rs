const SIZE: usize = 16;

struct Slot<'a, T, const N: usize>(&'a mut T);

trait Read {
    fn read<'a>(&'a mut self, value: &'a mut usize) -> Slot<'a, usize, SIZE>;
}

struct Reader;

impl Read for Reader {
    fn read<'a>(&'a mut self, value: &'a mut usize) -> Slot<'a, usize, { crate::SIZE }> {
        Slot(value)
    }
}

trait Decode<'a> {
    const WIDTH: usize;

    fn width(&'a self) -> usize;
}

impl<'a> Decode<'a> for Reader {
    const WIDTH: usize = 3;

    fn width(&'a self) -> usize {
        let tag = [0u8; Self::WIDTH];
        tag.len()
    }
}

fn main() {
    let mut reader = Reader;
    let mut value = 7;
    let slot = reader.read(&mut value);
    *slot.0 += 2;
    println!("{value} {}", reader.width());
}
