fn alternatives(Some(x) | None: Option<i32>, | y: i32) {}

fn bindings() {
    let Some(v) | None = o;
    let | v = o;
    let S { a, .., b } = s;
    match x {
        ...9 => {}
    }
}
