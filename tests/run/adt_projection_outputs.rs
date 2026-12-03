use std::marker::PhantomData;

trait Base {
    type Output;
}
trait Derived: Base<Output = u8> {}
impl Base for () {
    type Output = u8;
}
impl Derived for () {}

trait Read<'a> {}
impl<'a> Read<'a> for u8 {}
struct Payload<'a, T: Read<'a>>(T, PhantomData<&'a ()>);

trait Source {
    type Item;
}
struct Token<'a>(PhantomData<&'a ()>);
impl<'a> Source for Token<'a> {
    type Item = Payload<'a, u8>;
}

struct Wrapper<T, S>(PhantomData<(T, S)>);
trait Value {
    const VALUE: u8;
}
impl<'a, T: Derived, S: Source<Item = Payload<'a, u8>>> Value for Wrapper<T, S> {
    const VALUE: u8 = 7;
}

fn main() {
    println!("{}", Wrapper::<(), Token<'_>>::VALUE);
}
