//! The text that macro output is read as, and the text and position that
//! `stringify!` and `line!` report.

macro_rules! and {
    ($a:ident $($x:tt)*) => { $a &$($x)* };
}
macro_rules! div {
    ($($x:tt)*) => { 8 /$($x)* };
}
macro_rules! less {
    ($($x:tt)*) => { 1 <$($x)* };
}
macro_rules! text {
    ($e:expr) => {
        stringify!($e)
    };
}
macro_rules! here {
    () => {
        (line!(), column!())
    };
}
macro_rules! nested {
    ($e:expr) => {
        (here!(), $e)
    };
}

fn main() {
    let (a, b, v) = (6, 3, 2);
    println!("{} {} {}", and!(a &b), div!(*&v), less!(<u8>::MAX));
    println!(
        "{}",
        stringify!(
            f(
                1, 2
            )
            .iter()
            .count()
        )
    );
    println!("{}", stringify!(x . y , z ; #[a] fn  f ( ) { }));
    println!("{}", text!(f(x,y)));
    println!("{:?} {:?}", here!(),
        here!());
    println!("{:?}", nested!((line!(), here!())));
}
