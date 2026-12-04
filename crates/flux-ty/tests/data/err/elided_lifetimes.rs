//! Lifetimes that may not be left out, and what a return type may borrow.
pub struct Foo<'a>(pub &'a u8);
pub trait Plain {}
pub trait Of<T> {}

impl Foo {
    pub fn get(&self) -> u8 {
        *self.0
    }
}
impl Plain for Foo {}
impl Of<Foo> for u8 {}

// One lifetime for two parameters of a function pointer names one candidate
// for each: rustc does not choose between them.
pub fn pointer<'a>(g: fn(&'a u8, &'a u8) -> &u8, x: &'a u8) -> u8 {
    *g(x, x)
}

pub struct S(u8);
impl S {
    // Only a reference to `Self` lends its lifetime, and here there are two.
    pub fn twice(self: &&Self) -> &u8 {
        &self.0
    }
}

pub fn two<'a>(x: &'a u8, y: &u8) -> &u8 {
    x
}
pub fn one(x: Foo<'_>, y: &&u8) -> &u8 {
    x.0
}

// The error is all there is to say about a trait with lifetime parameters.
pub trait Named<'t> {
    fn get(&self) -> &'t u8;
    fn either(x: &u8, y: &u8) -> &u8;
}
