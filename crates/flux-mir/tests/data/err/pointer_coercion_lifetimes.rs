// A reference coerced to a `*mut` pointer keeps its pointee's lifetimes exactly,
// and a `*mut` pointer coerced to a `*const` one relates them. Casts between
// pointers written with `as` may change them.

type S = &'static u8;
fn a1<'a>(p: &'a mut S) -> *mut &'a u8 {
    p
}
fn a4<'a>(p: &'a mut &'a u8) -> *const S {
    p
}
fn a5<'a>(p: &'a mut S) -> *mut &'a u8 {
    p as *mut &'a u8
}
fn a8<'a>(p: *mut &'a u8) -> *const S {
    p
}
fn b2<'a>(p: *const &'a u8) -> *const S {
    p
}
fn b6<'a>(p: &'a mut Vec<S>) -> *mut Vec<&'a u8> {
    p
}
fn b7<'a>(p: &'a mut [S; 3]) -> *mut [&'a u8] {
    p
}
fn b9<'a>(p: &'a mut [S]) -> *mut [&'a u8] {
    p
}
fn c1<'a>(p: &'a [&'a u8; 3]) -> *const [S] {
    p
}
fn c2<'a>(mut p: S) -> *mut &'a u8 {
    &raw mut p
}
fn c3<'a>(mut p: S) -> *mut &'a u8 {
    &mut p as *mut _
}
fn c5<'a>(p: &'a mut &'a u8) -> *const S {
    p as *mut &'a u8
}
fn c6<'a>(p: *mut [&'a u8; 2]) -> *mut [S] {
    p
}
fn c7<'a>(p: *mut [S; 2]) -> *mut [&'a u8] {
    p
}
fn d1<'a>(p: &'a [&'a u8; 2]) -> *const S {
    p as *const S
}
fn d2<'a>(p: *mut *mut S) -> *mut *mut &'a u8 {
    p
}
fn d6<'a>(p: &'a mut S) -> std::sync::atomic::AtomicPtr<&'a u8> {
    std::sync::atomic::AtomicPtr::new(p)
}
fn d8<'a>(p: *mut &'a u8) -> *const S {
    let r: *const _ = p;
    r
}
fn main() {}
