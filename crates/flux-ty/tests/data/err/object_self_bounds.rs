//! An object type must meet the bounds its trait has on `Self`.
pub trait Tr<'x>: 'x {}
pub struct Holder<'a, 'x>(pub &'a (dyn Tr<'x> + 'a));
