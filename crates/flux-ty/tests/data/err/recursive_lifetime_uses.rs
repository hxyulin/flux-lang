//! A lifetime that only recursive fields name is never used.
pub struct S<'a> {
    pub next: Option<Box<S<'a>>>,
}
pub struct A<'a> {
    pub b: Option<Box<B<'a>>>,
}
pub struct B<'a> {
    pub a: Option<Box<A<'a>>>,
}
pub enum E<'a> {
    A(Box<E<'a>>),
    B,
}
pub struct Used<'a> {
    pub next: Option<Box<Used<'a>>>,
    pub value: &'a u8,
}
