//! A reference deep in other structs still implies what it needs.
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
pub fn escape<'b>(_y: &'b u8) {
    let _v: Option<A0<'static, &'b u8>> = None;
}

fn main() {}
