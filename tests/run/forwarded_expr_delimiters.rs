macro_rules! table {
    ($n:expr,) => {};
    ($n:expr, $name:ident) => { const $name: usize = $n; };
    ($n:expr, $name:ident, $($tail:ident,)*) => {
        table!($n, $name);
        table!($n - 1, $($tail,)*);
    };
    (!div $n:expr,) => {};
    (!div $n:expr, $name:ident, $($tail:ident,)*) => {
        table!($n, $name);
        table!(!div $n / 2, $($tail,)*);
    };
}

macro_rules! select {
    ($expr:expr) => { "expression" };
    (item.method $arg:expr) => { "separate" };
}

macro_rules! forward {
    ($arg:expr) => { select!(item.method $arg) };
}

table!(!div 8, A, B, C,);

fn main() {
    println!("{A} {B} {C} {}", forward!(2 + 3));
}
