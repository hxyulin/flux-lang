//! Lifetimes that signatures leave out or imply.
pub mod return_elision {
    type Static = &'static u8;
    type Two<'a> = (&'a u8, &'static u8);
    pub fn named_static(_x: Static, y: &u8) -> &u8 {
        y
    }
    pub fn pair(x: Two<'_>) -> &u8 {
        x.0
    }
    pub struct S(u8);
    type SelfRef<'a> = &'a S;
    impl S {
        pub fn f(self: SelfRef<'_>, y: &u8) -> &u8 {
            y
        }
    }
}

pub mod objects {
    pub trait Tr<'x>: 'x {
        fn get(&self) -> &'x u8;
    }
    pub trait Sub<'y>: Tr<'y> {}
    pub struct Holder<'a, 'x>(pub &'a dyn Tr<'x>);
    pub fn longer<'a, 'x>(r: &'a (dyn Tr<'x> + 'a)) -> &'a (dyn Tr<'x> + 'x) {
        r
    }
    pub fn boxed<'a, 'x>(h: Box<dyn Sub<'x> + 'a>) -> Box<dyn Sub<'x> + 'x> {
        h
    }
    pub fn implied<'a, 'x>(h: &'a (dyn Tr<'x> + 'a), keep: &mut &'x u8, v: &'a u8) {
        let _ = h;
        *keep = v;
    }
}

pub mod associated_types {
    pub trait Tr {
        type Out;
    }
    pub struct W<'a, T>(pub &'a [T]);
    impl<'a, T> Tr for W<'a, T> {
        type Out = &'a T;
    }
    impl<'a, 'b: 'a> Tr for (&'a u8, &'b u8) {
        type Out = &'a &'b u8;
    }
    impl<'a, 'b> Tr for &'a &'b u8 {
        type Out = &'a &'b u8;
    }
    impl<'a, I: Iterator + 'a> Tr for &'a mut I {
        type Out = &'a I::Item;
    }
}

pub mod lifetime_traits {
    pub trait Src {
        type Item;
    }
    pub type ItemOf<T> = <T as Src>::Item;
    pub trait Tr<'a> {
        fn argument<T: Src>(&self, x: ItemOf<T>, y: &'a u8);
        fn output<T: Src>(&self, x: T, y: &'a u8) -> ItemOf<T>;
    }
}

pub mod nested_structs {
    pub struct Swap<'a, 'b> {
        pub y: Option<Box<Swap<'b, 'a>>>,
        pub x: &'a &'b u8,
    }
    pub fn swap<'a, 'b>(s: Swap<'a, 'b>, x: &'a u8) -> &'b u8 {
        let _ = s;
        x
    }
    pub struct A0<'a, T> {
        pub x: A1<'a, T>,
    }
    pub struct A1<'a, T> {
        pub x: A2<'a, T>,
    }
    pub struct A2<'a, T> {
        pub x: A3<'a, T>,
    }
    pub struct A3<'a, T> {
        pub x: A4<'a, T>,
    }
    pub struct A4<'a, T> {
        pub x: A5<'a, T>,
    }
    pub struct A5<'a, T> {
        pub x: A6<'a, T>,
    }
    pub struct A6<'a, T> {
        pub x: A7<'a, T>,
    }
    pub struct A7<'a, T> {
        pub x: A8<'a, T>,
    }
    pub struct A8<'a, T> {
        pub x: A9<'a, T>,
    }
    pub struct A9<'a, T> {
        pub x: A10<'a, T>,
    }
    pub struct A10<'a, T> {
        pub x: A11<'a, T>,
    }
    pub struct A11<'a, T> {
        pub x: A12<'a, T>,
    }
    pub struct A12<'a, T> {
        pub x: A13<'a, T>,
    }
    pub struct A13<'a, T> {
        pub x: A14<'a, T>,
    }
    pub struct A14<'a, T> {
        pub x: A15<'a, T>,
    }
    pub struct A15<'a, T> {
        pub x: A16<'a, T>,
    }
    pub struct A16<'a, T> {
        pub x: A17<'a, T>,
    }
    pub struct A17<'a, T> {
        pub x: A18<'a, T>,
    }
    pub struct A18<'a, T> {
        pub x: A19<'a, T>,
    }
    pub struct A19<'a, T> {
        pub x: A20<'a, T>,
    }
    pub struct A20<'a, T> {
        pub r: &'a T,
    }
    pub fn implied<'a, 'b>(_x: A0<'a, &'b u8>, y: &'b u8) -> &'a u8 {
        y
    }
}

fn main() {}
