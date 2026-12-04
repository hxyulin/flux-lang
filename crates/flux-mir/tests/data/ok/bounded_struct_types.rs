// A struct's bounds hold with lifetimes wherever its type is written: in a
// trait's constants, and in a trait object's arguments and associated types.

trait Show {
    fn show(&self) -> u32;
}
impl<'a> Show for &'a str {
    fn show(&self) -> u32 {
        self.len() as u32
    }
}
impl Show for &'static u8 {
    fn show(&self) -> u32 {
        1
    }
}
struct Label<T: Show>(T);
trait Named {
    const NAME: Label<&'static str>;
}
trait Named4: Show + Sized {
    const NAME: Option<Label<Self>> = None;
}
trait Named7<T>
where
    T: Show,
{
    const NAME: Option<Label<T>>;
}
trait Named8 {
    type T: Show;
    const NAME: Option<Label<Self::T>>;
}
struct S;
impl Named for S {
    const NAME: Label<&'static str> = Label("s");
}
mod objects {
    trait Tr {}
    impl Tr for &'static u8 {}
    impl<'a> Tr for &'a str {}
    struct W<T: Tr>(T);
    trait G<T> {}
    fn a2<'a>(_x: &'a u8) {
        let _w: Option<Box<dyn Iterator<Item = W<&'static u8>>>> = None;
    }
    fn a3<'a>(_x: &'a u8) {
        let _w: Option<Box<dyn Iterator<Item = W<&'a str>>>> = None;
    }
    fn a5<'a>(_x: &'a u8) {
        let _w: Option<Box<dyn G<W<&'a str>>>> = None;
    }
    fn a6<'a>(_x: &'a u8) {
        let _w: Option<Box<dyn Fn(W<&'a str>)>> = None;
    }
    fn a9<'a>(_x: &'a u8) {
        let _w: Option<Box<dyn Fn() -> W<&'a str>>> = None;
    }
    fn b2<'a>(_x: &'a u8) {
        let _w: Option<Box<dyn Fn(W<&str>)>> = None;
    }
    struct F2<'a>(Box<dyn Iterator<Item = W<&'a str>> + 'a>);
    struct F3<'a>(Box<dyn Fn(W<&'a str>) -> W<&'a str> + 'a>);
    struct F5(Box<dyn Iterator<Item = W<&'static u8>>>);
    struct F6(&'static dyn Fn(&u8) -> W<&'static u8>);
    fn c2<'a>(
        x: Box<dyn Iterator<Item = W<&'a str>> + 'a>,
    ) -> Box<dyn Iterator<Item = W<&'a str>> + 'a> {
        x
    }
}
fn main() {}
