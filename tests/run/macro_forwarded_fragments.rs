//! What another macro can match of a fragment it is given: rustc keeps all
//! but `ident`, `lifetime` and `tt` fragments whole and remembers their kind.

macro_rules! kind {
    ($t:ty) => {
        "ty"
    };
    (3) => {
        "three"
    };
    ($i:ident) => {
        "ident"
    };
    ($l:literal) => {
        "literal"
    };
    ($e:expr) => {
        "expr"
    };
    ($($t:tt)*) => {
        "tokens"
    };
}

macro_rules! count {
    ($a:tt) => {
        1
    };
    ($a:tt $b:tt) => {
        2
    };
    ($($a:tt)*) => {
        99
    };
}

macro_rules! forward {
    (expr $x:expr) => {
        (kind!($x), count!($x))
    };
    (ty $x:ty) => {
        (kind!($x), count!($x))
    };
    (literal $x:literal) => {
        (kind!($x), count!($x))
    };
    (pat $x:pat) => {
        ("pat", count!($x))
    };
    (path $x:path) => {
        (kind!($x), count!($x))
    };
    (vis $x:vis) => {
        ("vis", count!($x))
    };
    (meta $x:meta) => {
        ("meta", count!($x))
    };
    (item $x:item) => {
        ("item", count!($x))
    };
    (stmt $x:stmt) => {
        ("stmt", count!($x))
    };
    (block $x:block) => {
        (kind!($x), count!($x))
    };
    (tt $x:tt) => {
        (kind!($x), count!($x))
    };
}

macro_rules! underscore {
    ($e:expr) => {
        1
    };
    (_) => {
        2
    };
}

macro_rules! prefixed {
    ($e:expr,) => {
        "expression"
    };
    (!div $e:expr,) => {
        "separate"
    };
}

macro_rules! halve {
    ($e:expr, again) => {
        halve!($e / 2,)
    };
    ($e:expr,) => {
        prefixed!(!div $e / 2,)
    };
}

fn main() {
    println!("{} {}", halve!(8,), halve!(8, again));
    println!("{:?} {:?}", forward!(expr a + b), forward!(expr a));
    println!("{:?} {:?}", forward!(expr 3), forward!(tt 3));
    println!("{:?} {:?}", forward!(ty Vec<u8>), forward!(literal -1));
    println!("{:?} {:?}", forward!(pat Some(_)), forward!(path a::b));
    println!("{:?} {:?}", forward!(vis pub(crate)), forward!(meta cfg(test)));
    println!("{:?} {:?}", forward!(item fn f() {}), forward!(stmt let x = 1));
    println!("{:?} {:?}", forward!(block { 1 }), forward!(tt a));
    println!("{}", underscore!(_));
}
