// A callback's lifetimes are found past parameters that are trait objects or
// function pointers, whose own slots count too.

type It<'c> = Box<dyn Iterator<Item = &'c u8> + 'c>;
fn ap1<F>(f: F) -> usize
where
    F: for<'c, 'd> Fn(It<'c>, &'d str) -> &'d str,
{
    f(Box::new([1u8].iter()), "abc").len()
}
fn ap2<T, F>(t: T, f: F) -> usize
where
    F: for<'d> Fn(T, &'d str) -> &'d str,
{
    f(t, "abc").len()
}
fn ap3<F>(f: F) -> usize
where
    F: for<'d> Fn(fn(&u8) -> &u8, &'d str) -> &'d str,
{
    f(|x| x, "abc").len()
}
fn ap4<'a, F>(g: fn(&'a u8) -> u8, f: F) -> usize
where
    F: for<'d> Fn(fn(&'a u8) -> u8, &'d str) -> &'d str,
{
    f(g, "abc").len()
}
fn ap5<F>(f: F) -> usize
where
    F: for<'c, 'd> Fn(&'c dyn Fn(&'c u8) -> &'c u8, &'d str) -> &'d str,
{
    f(&|x| x, "abc").len()
}
fn ap6<F>(f: F) -> usize
where
    F: for<'c, 'd> Fn(&'d str, It<'c>) -> &'d str,
{
    f("abc", Box::new([1u8].iter())).len()
}
fn ap7<'x, T, F>(t: T, s: &'x str, f: F) -> &'x str
where
    F: for<'c, 'd> Fn(It<'c>, T, &'d str) -> &'d str,
{
    f(Box::new([1u8].iter()), t, s)
}
fn b1() -> usize {
    ap1(|_it, s| s)
}
fn b2(x: &str) -> usize {
    ap2(x, |_it, s| s)
}
fn b3() -> usize {
    ap3(|_it, s| s)
}
fn b4() -> usize {
    ap4(|x| *x, |_it, s| s)
}
fn b5() -> usize {
    ap5(|_it, s| s)
}
fn b6() -> usize {
    ap6(|s, _it| s)
}
fn b7<'a>(x: &'a str, y: &'a str) -> &'a str {
    ap7(x, y, |_, _t, s| s)
}
fn b8<'a>(x: &'a str, y: &'a str) -> &'a str {
    ap7(x, y, |_, t, _s| t)
}
fn b9(x: &'static str, y: &str) -> usize {
    ap7(x, y, |_, t, _s| t).len()
}
fn b0(x: &str, y: &str) -> usize {
    ap2(x, |t, _s| t) + y.len()
}
fn c1<'a>(f: Box<dyn Fn(&str) -> &str>, y: &'a str) -> &'a str {
    let p = (f, |s: &'a str| s);
    (p.1)(y)
}
fn run<'a, P: Pair<'a>>(p: P, y: &'a str) -> &'a str {
    p.go(y)
}
trait Pair<'a> {
    fn go(&self, y: &'a str) -> &'a str;
}
impl<'a, A, F: Fn(&'a str) -> &'a str> Pair<'a> for (A, F) {
    fn go(&self, y: &'a str) -> &'a str {
        (self.1)(y)
    }
}
fn c2<'a>(f: Box<dyn Fn(&u8) + 'a>, z: &'a str, y: &'a str) -> &'a str {
    run((f, move |s| if y.len() > 1 { z } else { s }), y)
}
fn c3<'a>(f: Box<dyn Iterator<Item = &'a u8> + 'a>, z: &'a str, y: &'a str) -> &'a str {
    run((f, move |s| if y.len() > 1 { z } else { s }), y)
}
fn c4<'a>(f: fn(&'a u8) -> u8, z: &'a str, y: &'a str) -> &'a str {
    run((f, move |s| if y.len() > 1 { z } else { s }), y)
}
fn c5<'a, 'b>(f: Box<dyn Iterator<Item = &'b u8> + 'b>, z: &'a str, y: &'a str) -> &'a str {
    run((f, move |s| if y.len() > 1 { z } else { s }), y)
}
fn c6<'a, 'b>(f: Box<dyn Iterator<Item = &'a u8> + 'a>, z: &'b str, y: &'a str) -> &'a str {
    run((f, move |s| if y.len() > 1 { z } else { s }), y)
}
fn main() {
    println!("{}", b1() + b3() + b4() + b5() + b6() + b9("ab", "c"));
}
