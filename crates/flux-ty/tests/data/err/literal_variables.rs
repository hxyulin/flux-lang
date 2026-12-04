// Numeric literals whose type is not decided yet are known to be numbers.

struct Deref(u8);

fn patterns() {
    if let (a, b) = 7 {}
    if let (a, ..) = 7 {}
    if let &x = 2.5 {}
    if let (a, b) = 2.5 {}
}

fn uses() {
    let x = 1.5;
    x.field;
    *x;
    x[0];
    x();
    let y = 1;
    &y == 1;
    &x == 1.5;
}

fn question() -> Option<u8> {
    let x = 1.5;
    x?;
    None
}
