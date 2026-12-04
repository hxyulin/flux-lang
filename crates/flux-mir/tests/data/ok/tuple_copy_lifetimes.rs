// A copy of a tuple, array or closure copies each struct in it, whose `Copy`
// `impl` may need more of its lifetimes.

#[derive(Clone)]
struct X<'a>(&'a u8);
impl Copy for X<'static> {}
fn a4(x: (X<'static>,)) -> ((X<'static>,), (X<'static>,)) {
    (x, x)
}
fn a7<'a>(x: &'a X<'a>) -> (&'a X<'a>, &'a X<'a>) {
    (x, x)
}
fn a8<'a>(x: (&'a u8, Option<&'a u8>)) -> [(&'a u8, Option<&'a u8>); 2] {
    [x, x]
}
fn b3<'a, T: Copy>(x: (T, &'a u8)) -> [(T, &'a u8); 3] {
    [x; 3]
}
fn main() {}
