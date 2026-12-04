// A block's `m!()` or `m![]` tail expands to one expression. `m! {}` and the
// last call of an expansion expand to statements.
fn foo(x: u8) -> u32 {
    x as u32 + 1
}

macro_rules! widen {
    ($x:expr) => {
        unsafe { std::mem::transmute::<u32, i32>(foo($x)) } as u64
    };
}

macro_rules! pick {
    ($c:expr) => {
        if $c { 1 } else { 2 } + 10
    };
}

macro_rules! counted {
    ($e:expr) => {
        {
            struct Counter(i32);
            fn next(c: Counter) -> i32 {
                c.0 + 1
            }
            next(Counter($e))
        } * [0u8; { 1 + 1 }].len() as i32
    };
}

macro_rules! statements {
    () => {
        let x = 5;
        println!("statements {x}");
        x
    };
}

macro_rules! forward {
    () => {
        statements!()
    };
}

/// A false `cfg` on the expansion removes the tail, through nested calls too.
macro_rules! disabled {
    ($($tt:tt)*) => {
        #[cfg(any())]
        {
            $($tt)*
        }
    };
}

macro_rules! log {
    ($($tt:tt)*) => {
        disabled!(missing!($($tt)*))
    };
}

fn logged(x: i32) {
    if x > 1 {
        log!("hidden {x}")
    }
}

fn kept(c: bool) -> i32 {
    if c { 3 } else { 4 }
    log!("hidden")
}

fn widened(x: u8) -> u64 {
    widen!(x)
}

fn picked(c: bool) -> i32 {
    pick![c]
}

fn braced() -> i32 {
    statements! {}
}

fn forwarded() -> i32 {
    forward! {}
}

fn main() {
    println!("{} {} {}", widened(4), picked(true), picked(false));
    let y: i32 = { pick!(true) };
    let closure = || { counted!(6) };
    println!("{y} {}", closure());
    println!("{} {}", braced(), forwarded());
    logged(2);
    println!("{}", kept(false));
}
