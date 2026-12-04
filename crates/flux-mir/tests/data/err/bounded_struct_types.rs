// A struct's bounds hold with lifetimes wherever its type is written: in a
// trait object's arguments and associated types too.

trait Tr {}
impl Tr for &'static u8 {}
impl<'a> Tr for &'a str {}
struct W<T: Tr>(T);
trait G<T> {}
fn a1<'a>(_x: &'a u8) {
    let _w: Option<Box<dyn Iterator<Item = W<&'a u8>>>> = None;
}
fn a4<'a>(_x: &'a u8) {
    let _w: Option<Box<dyn G<W<&'a u8>>>> = None;
}
fn a7<'a>(_x: &'a u8) {
    let _w: Option<Box<dyn Fn(W<&'a u8>)>> = None;
}
fn a8<'a>(_x: &'a u8) {
    let _w: Option<Box<dyn Fn() -> W<&'a u8>>> = None;
}
struct F1<'a>(Box<dyn Iterator<Item = W<&'a u8>> + 'a>);
struct F4<'a>(Box<dyn Fn(W<&'a u8>) -> W<&'a str> + 'a>);
fn main() {}
