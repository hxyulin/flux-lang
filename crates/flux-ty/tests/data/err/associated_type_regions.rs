//! What an associated type is must be well formed for every `impl`.
pub trait Tr {
    type Out;
}
pub struct W<'a, T>(pub &'a u8, pub T);

impl<'a, 'b> Tr for (&'a u8, &'b u8) {
    type Out = &'a &'b u8;
}
impl<'a, T> Tr for W<'a, T> {
    type Out = &'a T;
}
