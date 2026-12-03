trait Read<X, Y> {
    type Value;

    fn read(&self) -> Self::Value;
}

trait Extra<X, Y>: Read<Y, X, Value = X> {}

trait Owner {
    type Part: Read<u32, u16, Value = u16>;
}

struct Container;
struct Part;

impl Owner for Container {
    type Part = Part;
}

impl Read<u32, u16> for Part {
    type Value = u16;

    fn read(&self) -> u16 {
        263
    }
}

impl Read<u32, u8> for Part {
    type Value = u8;

    fn read(&self) -> u8 {
        17
    }
}

impl Extra<u8, u32> for Part {}

fn read_both<T: Owner>(part: T::Part) -> (u8, u8, u16)
where
    T::Part: Extra<u8, u32>,
{
    (
        part.read(),
        T::Part::read(&part),
        <T::Part as Read<u32, u16>>::read(&part),
    )
}

fn main() {
    let (method, associated_path, qualified) = read_both::<Container>(Part);
    println!("{method} {associated_path} {qualified}");
}
