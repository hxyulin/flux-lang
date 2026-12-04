// A method without a body may name unsized types; only a body needs them sized.

pub trait Tr {
    type T: ?Sized;

    fn text(&self, x: str);
    fn slice(&self) -> [u8];
    fn object(&self, x: dyn std::fmt::Debug);
    fn associated(&self) -> Self::T;
}

fn main() {}
