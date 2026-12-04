// A destructor may use what its value's references point to, so a borrow
// through one ends before the value is dropped (E0713) or overwritten
// (E0506). Drop glue alone does not go through references.

struct G {
    s: String,
}
impl Drop for G {
    fn drop(&mut self) {}
}
struct M<'a> {
    s: &'a mut Vec<String>,
    t: u32,
}
impl Drop for M<'_> {
    fn drop(&mut self) {
        self.s.clear()
    }
}
struct N<'a> {
    m: M<'a>,
    b: Box<M<'a>>,
}
struct E<'a>(&'a mut String);
fn mk<'a>(v: &'a mut Vec<String>) -> M<'a> {
    M { s: v, t: 0 }
}
fn a1(g: G) -> &'static String {
    &g.s
}
fn a2() {
    let x;
    {
        let g = G { s: String::new() };
        x = &g.s;
    }
    x.len();
}
fn a3(v: &mut Vec<String>) {
    let x;
    {
        let g = M { s: v, t: 0 };
        x = &g.s[0];
    }
    x.len();
}
fn a4<'a>(v: &'a mut Vec<String>, w: &'a mut Vec<String>) {
    let mut g = M { s: v, t: 0 };
    let x = &g.s[0];
    g = M { s: w, t: 0 };
    x.len();
}
fn a5<'a>(v: &'a mut Vec<String>) -> &'a String {
    &mk(v).s[0]
}
fn a6<'a>(v: &'a mut Vec<String>) {
    let x = &mk(v).s[0];
    x.len();
}
fn a7<'a>(n: N<'a>) -> &'a String {
    &n.m.s[0]
}
fn a8<'a>(n: N<'a>) -> &'a mut String {
    &mut n.b.s[0]
}
fn a9<'a, 'b>(r: &'b mut M<'a>, w: M<'a>) {
    let x = &r.s[0];
    *r = w;
    x.len();
}
fn ok1<'a>(e: E<'a>) -> &'a String {
    e.0
}
fn ok2<'a, 'b>(r: &'b mut N<'a>, w: M<'a>) -> &'b mut String {
    r.m = w;
    &mut r.m.s[0]
}
fn b1<'a>(g: M<'a>) -> &'a u32 {
    &g.t
}
fn b2<'a>(g: M<'a>) -> usize {
    let k = &g.s[0];
    let n = k.len();
    n
}
fn b3<'a>(v: &'a mut Vec<String>, c: bool) -> &'a String {
    let g = mk(v);
    if c {
        let g2 = g;
        return &g2.s[0];
    }
    panic!()
}
fn b4<'a>(o: Option<M<'a>>) -> Option<&'a String> {
    match &o {
        Some(m) => Some(&m.s[0]),
        None => None,
    }
}
fn b5<'a>(o: Option<M<'a>>) -> Option<&'a String> {
    match o {
        Some(ref m) => Some(&m.s[0]),
        None => None,
    }
}
fn b6<'a>(o: [M<'a>; 2], i: usize) -> &'a String {
    &o[i].s[0]
}
fn b7<'a>(o: (M<'a>, u32)) -> &'a String {
    let x = &mut *o.0.s;
    &x[0]
}
fn b8<'a>(o: M<'a>) -> impl FnOnce() -> &'a String {
    move || &o.s[0]
}
fn b9<'a>(v: &'a mut Vec<String>) {
    let mut g = mk(v);
    let x = &mut g.s[0];
    drop(g);
    x.len();
}
fn main() {}
