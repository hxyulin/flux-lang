// A raw borrow of a whole `static mut` needs no `unsafe`; one of a field
// does. A static's value has no function to return from.

struct Point {
    x: u32,
    y: (u32, u32),
}

static mut POINT: Point = Point { x: 1, y: (2, 3) };

fn pointers() {
    &raw const POINT;
    &raw const POINT.x;
    &raw mut POINT.y.1;
    unsafe { &raw const POINT.x };
}

static QUESTION: Option<u32> = Some(Some(1u32)?);

fn wildcards() {
    let f = |x: i64| x + 1;
    let g: &dyn Fn(_) -> _ = &f;
    let _: u8 = g;
}
