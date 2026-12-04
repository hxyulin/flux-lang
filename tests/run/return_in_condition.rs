// The value of a `return` in a condition may start with a block or be a
// struct literal. A `break` there takes neither.
#[derive(Debug)]
struct S {}

#[allow(unreachable_code)]
fn block() -> i32 {
    if return { 1 } {}
    0
}

#[allow(unreachable_code)]
fn literal() -> S {
    match return S {} {}
}

// `<` before a substituted negative number is not the token `<-`.
macro_rules! less {
    ($a:expr, $b:literal) => {
        $a<$b
    };
    (tokens $a:tt $($b:tt)*) => {
        $a<$($b)*
    };
}

fn main() {
    loop {
        if break {}
    }
    println!("{} {:?}", block(), literal());
    println!("{} {}", less!(1, -1), less!(tokens 1 -1));
}
