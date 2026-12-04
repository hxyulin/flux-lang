// Inherent methods of types that may be the same, where only an associated
// type or a trait object's argument differs.

struct S<T>(T);

impl<T: Iterator> S<(T, T::Item)> {
    fn projected(&self) -> u8 {
        1
    }
}

impl S<(std::vec::IntoIter<u8>, u8)> {
    fn projected(&self) -> u8 {
        2
    }
}

trait Tr<A> {
    fn get(&self) -> A;
}

impl<T> S<Box<dyn Tr<T>>> {
    fn object(&self) -> u8 {
        1
    }
}

impl S<Box<dyn Tr<u32>>> {
    fn object(&self) -> u8 {
        2
    }
}

fn main() {}
