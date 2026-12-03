trait Length:
    TryFrom<usize, Error: core::fmt::Debug>
    + TryInto<usize, Error: core::fmt::Debug>
{
    fn from_usize(value: usize) -> Self {
        value.try_into().unwrap()
    }
}

trait SmallLength: Length {}

impl Length for u16 {}
impl SmallLength for u16 {}

trait CheckedLength
where
    Self: TryFrom<usize, Error: core::fmt::Debug>,
{
}

impl CheckedLength for u16 {}

trait Read {
    type Value;
    fn read(self) -> Self::Value;
}

trait Unwrap {
    type Item;
    fn unwrap(self) -> Self::Item;
}

trait ReadByte: Unwrap<Item: Read<Value = u8>> {}

struct Byte(u8);
struct Wrapped(Byte);

impl Read for Byte {
    type Value = u8;

    fn read(self) -> u8 {
        self.0
    }
}

impl Unwrap for Wrapped {
    type Item = Byte;

    fn unwrap(self) -> Byte {
        self.0
    }
}

impl ReadByte for Wrapped {}

fn round_trip<T: SmallLength>(value: usize) -> usize {
    T::from_usize(value).try_into().unwrap()
}

fn checked<T: CheckedLength>(value: usize) -> T {
    T::try_from(value).unwrap()
}

fn read_byte<T: ReadByte>(value: T) -> u8 {
    value.unwrap().read()
}

fn main() {
    println!(
        "{} {} {}",
        round_trip::<u16>(19),
        checked::<u16>(37),
        read_byte(Wrapped(Byte(41))),
    );
}
