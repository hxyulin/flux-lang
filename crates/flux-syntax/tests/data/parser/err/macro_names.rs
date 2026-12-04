foo! bar {}

fn f() {
    foo! bar {}
    r#macro_rules! bar {}
    let x = macro_rules! bar {};
}
