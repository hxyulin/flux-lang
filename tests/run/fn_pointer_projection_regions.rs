// `T` appears only in the associated type and in an erased argument.
trait Tr<'a> {
    type Out;
}
struct W<T>(T);
impl<'a, T> Tr<'a> for W<T> {
    type Out = &'a u8;
}
fn apply<T>(f: for<'a> fn(&'a u8, Option<Option<T>>) -> <W<T> as Tr<'a>>::Out, x: &u8) -> u8 {
    *f(x, None)
}
fn id<T>(x: &u8, _: Option<Option<T>>) -> &u8 {
    x
}
fn main() {
    let v = 7u8;
    println!("{}", apply::<u32>(id::<u32>, &v));
}
