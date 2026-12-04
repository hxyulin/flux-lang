// A reference coerced to a `*mut` pointer keeps its pointee's lifetimes exactly,
// and a `*mut` pointer coerced to a `*const` one relates them. Casts between
// pointers written with `as` may change them.

type S = &'static u8;
fn a2<'a>(p: &'a mut S) -> *const &'a u8 {
    p
}
fn a3<'a>(p: &'a S) -> *const &'a u8 {
    p
}
fn a6<'a>(p: &'a mut S) -> *mut &'a u8 {
    p as *mut S as *mut &'a u8
}
fn a7<'a>(p: *mut S) -> *const &'a u8 {
    p
}
fn a9<'a>(p: *mut &'a u8) -> *const S {
    p as *const S
}
fn b1<'a>(p: *const &'a u8) -> *const S {
    p as *const S
}
fn b3<'a>(p: *const &'a u8) -> *mut S {
    p as *mut S
}
fn b4<'a>(p: *const &'a u8) -> *const S {
    p.cast()
}
fn b5<'a>(p: *const &'a u8) -> *const S {
    p as *const u8 as *const S
}
fn b8<'a>(p: &'a mut [S; 3]) -> *const [&'a u8] {
    p
}
fn c4<'a>(p: &'a mut S) -> *const &'a u8 {
    p as *mut S
}
fn c8<'a>(p: *mut [S; 2]) -> *mut &'a u8 {
    p as *mut &'a u8
}
fn c9<'a>(p: &'a mut [S; 2]) -> *mut &'a u8 {
    p as *mut &'a u8
}
fn d3<'a>(p: std::ptr::NonNull<S>) -> std::ptr::NonNull<&'a u8> {
    p
}
fn d4<'a>(p: &'a mut S) -> std::ptr::NonNull<&'a u8> {
    p.into()
}
fn d5<'a>(p: &'a mut S) -> std::ptr::NonNull<&'a u8> {
    std::ptr::NonNull::from(p)
}
fn d7<'a>(p: &'a u8) -> *const S {
    let q: *const &u8 = &p;
    q as *const S
}
fn d9<'a>(p: *mut &'a u8) -> *mut std::cell::Cell<S> {
    p as *mut std::cell::Cell<S>
}
fn main() {}
