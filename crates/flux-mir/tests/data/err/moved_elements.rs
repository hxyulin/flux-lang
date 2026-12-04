// Any element of an array may be the one an index selects, so none may be
// moved out.

fn s(x: &str) -> String {
    x.to_string()
}
fn a1(i: usize) {
    let mut arr = [s("a"), s("b")];
    let [a, _] = arr;
    arr[i] = s("c");
    drop(a);
}
fn a2(i: usize) {
    let arr = [s("a"), s("b")];
    let [a, ..] = arr;
    let r = &arr[i];
    r.len();
    drop(a);
}
fn a3(i: usize) {
    let arr = [(s("a"), 1), (s("b"), 2)];
    let [(a, _), _] = arr;
    let r = arr[i].1;
    let q = &arr[i].0;
    drop(a);
}
fn a4(i: usize) {
    let arr = [[s("a"), s("b")], [s("a"), s("b")]];
    let [_, [a, _]] = arr;
    let q = &arr[0][i];
    let q = &arr[i][0];
    drop(a);
}
fn a5(i: usize) {
    let arr = ([s("a"), s("b")], 1);
    let ([a, _], _) = arr;
    let q = arr.1;
    let q = &arr.0[i];
    drop(a);
}
fn a6(i: usize) {
    let mut arr = [s("a"), s("b")];
    let [a, _] = arr;
    arr = [s("a"), s("b")];
    let q = &arr[i];
    drop(a);
}
fn a7(i: usize) {
    let arr = [&mut s("a"), &mut s("b")];
    let [a, _] = arr;
    arr[i].push('a');
    drop(a);
}
fn a8(i: usize) {
    let arr = [s("a"), s("b")];
    let [.., ref a] = arr;
    let q = &arr[i];
    a.len();
}
fn a9(i: usize) {
    let arr = [s("a"), s("b")];
    let [ref x, _] = arr;
    let l = arr.len();
    for k in 0..2 {
        if k == 1 {
            let [_, b] = arr;
            b.len();
            break;
        }
        arr[k].len();
    }
}
fn b1(i: usize) {
    let arr = [s("a"), s("b")];
    let [a, _] = arr;
    arr.len();
    drop(a);
}
fn b2(i: usize) {
    let mut arr = [s("a"), s("b")];
    let [a, _] = arr;
    arr[i].push('a');
    drop(a);
}
fn b3(i: usize) {
    let mut arr = [(s("a"), 1), (s("b"), 2)];
    let [(a, _), _] = arr;
    arr[i].1 = 3;
    drop(a);
}
fn main() {}
