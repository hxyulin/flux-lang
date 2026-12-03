trait Read<T> {
    fn read(self, rhs: T) -> u32;
}

trait Combine<T>: Read<T> {}

struct Borrowed<'a>(&'a u32);

impl<'a> Read<Borrowed<'a>> for Borrowed<'a> {
    fn read(self, rhs: Self) -> u32 {
        *self.0 + *rhs.0
    }
}

impl<'a> Combine<Self> for Borrowed<'a> {}

impl<'a> Read<Option<Borrowed<'a>>> for Borrowed<'a> {
    fn read(self, rhs: Option<Self>) -> u32 {
        *self.0 + rhs.map_or(0, |rhs| *rhs.0)
    }
}

impl<'a> Combine<Option<Self>> for Borrowed<'a> {}

fn combine<T: Combine<U>, U>(lhs: T, rhs: U) -> u32 {
    lhs.read(rhs)
}

fn main() {
    let first = 18;
    let second = 24;
    println!("{}", combine(Borrowed(&first), Borrowed(&second)));
    println!("{}", combine(Borrowed(&first), Some(Borrowed(&second))));
}
