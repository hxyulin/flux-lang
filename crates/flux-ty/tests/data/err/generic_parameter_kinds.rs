// An `impl`'s generic parameters must be of the kinds the trait's are.

trait Tr {
    fn constant<const N: usize>(&self) -> usize;
    fn ty<T>(&self) -> usize;
    fn wide<const N: u64>(&self);
}

struct S;

impl Tr for S {
    fn constant<T>(&self) -> usize {
        0
    }

    fn ty<const N: usize>(&self) -> usize {
        N
    }

    fn wide<const N: u8>(&self) {}
}

fn main() {}
