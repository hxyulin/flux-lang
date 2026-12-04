// Converting a value to a callable trait object keeps the lifetimes of its
// parameters and result, which are invariant.

use std::rc::Rc;
type S = &'static u8;
fn a1<'a>(f: Box<dyn Fn() -> &'a u8 + 'a>) -> Box<dyn Fn() -> S + 'a> {
    f
}
fn a2<'a>(f: &'a (dyn Fn() -> &'a u8 + 'a)) -> &'a (dyn Fn() -> S + 'a) {
    f
}
fn a3<'a>(f: Rc<dyn Fn() -> &'a u8 + 'a>) -> Rc<dyn Fn() -> S + 'a> {
    f
}
fn a4<'a>(f: Box<dyn Fn() -> &'a u8 + 'a>) -> Box<dyn FnOnce() -> S + 'a> {
    f
}
fn a5<'a>(f: Box<dyn Fn() -> &'a u8 + 'a>) -> Box<dyn Fn() -> S + 'a> {
    Box::new(f)
}
fn a6<'a>(f: &'a (dyn Fn() -> &'a u8 + 'a)) -> Box<dyn Fn() -> S + 'a> {
    Box::new(f)
}
fn a7<'a>(f: Box<dyn Fn(S) + 'a>) -> Box<dyn Fn(&'a u8) + 'a> {
    f
}
fn a9<'a>(f: Box<dyn Fn(S) + 'a>) -> Box<dyn Fn(&u8) + 'a> {
    f
}
fn b2<'a>(f: Box<dyn Fn(&u8) -> S + 'a>) -> Box<dyn Fn(&u8) -> &u8 + 'a> {
    f
}
fn b3<'a>(f: Box<dyn Fn(&u8) -> &u8 + 'a>) -> Box<dyn Fn(&u8) -> S + 'a> {
    f
}
fn b4<'a>(f: fn() -> &'a u8) -> Box<dyn Fn() -> S + 'a> {
    Box::new(f)
}
fn b5<'a, F: Fn() -> &'a u8 + 'a>(f: F) -> Box<dyn Fn() -> S + 'a> {
    Box::new(f)
}
fn b6<'a, F: Fn() -> &'a u8 + 'a>(f: &'a F) -> Box<dyn Fn() -> S + 'a> {
    Box::new(f)
}
fn b7<'a>(f: &'a u8) -> Box<dyn Fn() -> S + 'a> {
    Box::new(move || f)
}
fn b8<'a>(f: &'a mut (dyn FnMut() -> &'a u8 + 'a)) -> Box<dyn FnMut() -> S + 'a> {
    Box::new(f)
}
fn b9<'a>(f: Box<dyn Fn() -> &'a u8 + Send + 'a>) -> Box<dyn Fn() -> S + 'a> {
    f
}
fn c1<'a>(f: &'a mut (dyn FnMut(&mut Vec<&'a u8>) + 'a)) -> &'a mut (dyn FnMut(&mut Vec<S>) + 'a) {
    f
}
fn c2<'a>(
    f: std::panic::AssertUnwindSafe<Box<dyn Fn() -> &'a u8 + 'a>>,
) -> Box<dyn FnOnce() -> S + 'a> {
    Box::new(f)
}
fn c3<'a>(f: Option<Box<dyn Fn() -> &'a u8 + 'a>>) -> Option<Box<dyn Fn() -> S + 'a>> {
    f
}
fn c4<'a>(
    f: Box<dyn Fn() -> Box<dyn Fn() -> &'a u8 + 'a> + 'a>,
) -> Box<dyn Fn() -> Box<dyn Fn() -> S + 'a> + 'a> {
    f
}
fn main() {}
fn d1<'a>(f: Box<dyn Fn() -> S + 'a>) -> Box<dyn Fn() -> &'a u8 + 'a> {
    f
}
fn d2<'a>(f: Box<dyn Fn(&'a u8) + 'a>) -> Box<dyn Fn(S) + 'a> {
    f
}
fn d3<'a>(f: &'a Box<dyn Fn(&'a u8) + 'a>) -> &'a Box<dyn Fn(S) + 'a> {
    f
}
fn d4<'a>(f: Box<dyn Fn(&u8) -> Vec<S> + 'a>) -> Box<dyn Fn(&u8) -> Vec<&'a u8> + 'a> {
    f
}
