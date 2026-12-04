// A copy of a tuple, array or closure copies each struct in it, whose `Copy`
// `impl` may need more of its lifetimes.

#[derive(Clone)]
struct X<'a>(&'a u8);
impl Copy for X<'static> {}
fn a1<'a>(x: (X<'a>,)) -> ((X<'a>,), (X<'a>,)) {
    (x, x)
}
fn a2<'a>(x: X<'a>) -> (X<'a>, X<'a>) {
    (x, x)
}
fn a3<'a>(x: [(X<'a>, u8); 2]) -> [[(X<'a>, u8); 2]; 2] {
    [x, x]
}
fn a5<'a>(x: (u8, (u8, X<'a>))) {
    let y = x.1;
    let z = x.1;
}
fn a6<'a>(x: X<'a>) {
    let c = move || {
        let _y = &x;
    };
    let d = c;
    let e = c;
}
fn a9<'a>(x: Option<(X<'a>,)>) -> (Option<(X<'a>,)>, Option<(X<'a>,)>) {
    (x, x)
}
fn b1<'a>(x: (X<'a>,)) -> X<'a> {
    x.0
}
fn b2<'a>(x: (X<'a>,)) -> [(X<'a>,); 3] {
    [x; 3]
}
fn b4<'a>(x: &(X<'a>,)) -> (X<'a>,) {
    *x
}
fn main() {}
