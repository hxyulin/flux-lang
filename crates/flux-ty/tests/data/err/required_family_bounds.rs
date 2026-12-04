//! Bounds that a generic associated type must declare for its uses.
pub trait OfParameter<T> {
    type Out<'a>;
    fn get<'a>(&self, t: &'a T) -> Self::Out<'a>;
}
pub trait OfLifetime<'b> {
    type Out<'a>;
    fn get<'a>(x: &'a &'b u8) -> Self::Out<'a>;
}
pub trait OfSelf {
    type Item<'a>;
    fn next<'a>(&mut self) -> Self::Item<'a>
    where
        Self: 'a;
}
// A use that does not guarantee the bound means it is not required.
pub trait Free {
    type Out<'a>;
    fn get<'a>(&'a self) -> Self::Out<'a>;
    fn other<'a>(&self, x: &'a u8) -> Self::Out<'a>;
}
