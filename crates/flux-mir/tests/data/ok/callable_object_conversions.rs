// Conversions between callable objects, whose binders may specialize.

use std::rc::Rc;
type S = &'static u8;
fn a1<'a>(f: Box<dyn Fn() -> &'a u8 + 'a>) -> Box<dyn Fn() -> &'a u8 + 'a> {
    f
}
fn a2<'a>(f: &'a (dyn Fn() -> &'a u8 + 'static)) -> &'a (dyn Fn() -> &'a u8 + 'a) {
    f
}
fn a3<'a>(f: Rc<dyn Fn(&'a u8) -> &'a u8 + 'a>) -> Rc<dyn Fn(&'a u8) -> &'a u8 + 'a> {
    f
}
fn a4<'a>(f: Box<dyn Fn() -> &'a u8 + 'a>) -> Box<dyn FnOnce() -> &'a u8 + 'a> {
    f
}
fn a5<'a>(f: Box<dyn Fn() -> &'a u8 + 'a>) -> Box<dyn Fn() -> &'a u8 + 'a> {
    Box::new(f)
}
fn a6<'a>(f: &'a (dyn Fn() -> &'a u8 + 'a)) -> Box<dyn Fn() -> &'a u8 + 'a> {
    Box::new(f)
}
fn a7<'a>(f: Box<dyn Fn(&u8) + 'a>) -> Box<dyn Fn(&'a u8) + 'a> {
    f
}
fn b1<'a>(f: Box<dyn Fn(&u8) + 'a>) -> Box<dyn Fn(&u8) + 'a> {
    Box::new(f)
}
fn b2<'a>(f: Box<dyn Fn(&u8) -> &u8 + 'a>) -> Box<dyn Fn(&u8) -> &u8 + 'a> {
    f
}
fn b3<'a>(f: Box<dyn Fn(&u8) -> &u8 + 'a>) -> Box<dyn FnMut(&u8) -> &u8 + 'a> {
    f
}
fn b5<'a, F: Fn() -> &'a u8 + 'a>(f: F) -> Box<dyn Fn() -> &'a u8 + 'a> {
    Box::new(f)
}
fn b6<'a, F: Fn() -> &'a u8 + 'a>(f: &'a F) -> Box<dyn Fn() -> &'a u8 + 'a> {
    Box::new(f)
}
fn b7<'a>(f: &'a u8) -> Box<dyn Fn() -> &'a u8 + 'a> {
    Box::new(move || f)
}
fn b8<'a>(f: &'a mut (dyn FnMut() -> &'a u8 + 'a)) -> Box<dyn FnMut() -> &'a u8 + 'a> {
    Box::new(f)
}
fn b9<'a>(f: Box<dyn Fn() -> &'a u8 + Send + 'a>) -> Box<dyn Fn() -> &'a u8 + 'a> {
    f
}
fn c1<'a>(
    f: &'a mut (dyn FnMut(&mut Vec<&'a u8>) + 'a),
) -> &'a mut (dyn FnMut(&mut Vec<&'a u8>) + 'a) {
    f
}
fn c2<'a>(
    f: std::panic::AssertUnwindSafe<Box<dyn Fn() -> &'a u8 + 'a>>,
) -> Box<dyn FnOnce() -> &'a u8 + 'a> {
    Box::new(f)
}
fn c4<'a>(
    f: Box<dyn Fn() -> Box<dyn Fn() -> &'a u8 + 'a> + 'a>,
) -> Box<dyn Fn() -> Box<dyn Fn() -> &'a u8 + 'a> + 'a> {
    f
}
fn c6<'a>(f: Box<dyn Fn(&u8, &u8) -> u8 + 'a>) -> Box<dyn Fn(&u8, &u8) -> u8 + 'a> {
    f
}
fn c7<'a>(f: Box<dyn Fn(&u8, &u8) -> u8 + 'a>) -> Box<dyn FnOnce(&u8, &u8) -> u8 + 'a> {
    f
}
fn c8<'a>(
    f: Box<dyn Fn(&str) -> Option<String> + Send + Sync>,
) -> Box<dyn Fn(&str) -> Option<String>> {
    f
}
fn main() {}
