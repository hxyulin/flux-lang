//! Bounds implied through ever larger arguments have no end.
pub trait Tr {
    type Item;
}
pub struct W<T>(pub T);
impl<T> Tr for W<T> {
    type Item = T;
}
pub struct S<'a, T: Tr> {
    pub x: &'a T::Item,
    pub y: Option<Box<S<'a, W<T>>>>,
}
