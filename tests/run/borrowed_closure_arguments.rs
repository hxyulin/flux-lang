// A closure behind `&` takes its signature from a reference parameter only.

fn apply<F: FnOnce(i32) -> i32>(f: F) -> i32 {
    f(1)
}
fn many<F: FnMut(&str) -> usize>(mut f: F) -> usize {
    f("ab") + f("c")
}
fn byref<F: Fn(&str) -> usize>(f: &F) -> usize {
    f("abc")
}
fn bymut<F: FnMut(&str)>(f: &mut F) {
    f("abc");
    f("d");
}
fn dynf(f: &dyn Fn(&str) -> usize) -> usize {
    f("xy")
}
fn dynm(f: &mut dyn FnMut(&str)) {
    f("xy")
}
fn opt(f: Option<&dyn Fn(i32) -> i32>) -> i32 {
    f.unwrap()(2)
}
fn main() {
    println!("{}", apply(&|x| x + 1));
    println!("{}", apply(&mut |x| x * 2));
    println!("{}", apply(&|x: i32| x.pow(2)));
    let mut t = 0;
    println!(
        "{}",
        many(&mut |s: &str| {
            t += 1;
            s.len()
        })
    );
    println!("{}", byref(&|s| s.len()));
    let mut n = 0;
    bymut(&mut |s| n += s.len());
    println!("{n}");
    println!("{}", dynf(&|s| s.len()));
    let mut k = String::new();
    dynm(&mut |s| k.push_str(s));
    println!("{k}{t}");
    println!("{}", opt(Some(&|x| x - 1)));
    let v: Vec<i32> = [3, 1, 2]
        .iter()
        .copied()
        .filter(&|x: &i32| *x > 1)
        .collect();
    println!("{v:?}");
    let mut w = vec![3, 1, 2];
    w.sort_by(&|a: &i32, b: &i32| b.cmp(a));
    println!("{w:?}");
    let s = "a,b".split(&|c: char| c == ',').count();
    println!("{s}");
}
