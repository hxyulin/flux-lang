//! An `impl`'s lifetime parameter that only an associated type names.
pub trait Types {
    type Out<T>;
}
pub trait Lifetimes {
    type Out<'x>;
}
impl<'a> Types for u8 {
    type Out<T> = (&'a u8, T);
}
impl<'a> Lifetimes for u8 {
    type Out<'x> = (&'a u8, &'x u8);
}
