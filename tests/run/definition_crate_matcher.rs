macro_rules! which {
    (crate::Token) => {
        11
    };
    ($crate::Token) => {
        36
    };
    ($other:path) => {
        97
    };
}

macro_rules! from_definition {
    () => {
        which!($crate::Token)
    };
}

fn main() {
    println!(
        "{} {} {}",
        which!(crate::Token),
        from_definition!(),
        which!(local::Token),
    );
}
