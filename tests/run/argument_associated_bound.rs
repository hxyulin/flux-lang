use std::fmt::Debug;

trait Family {
    type Output<'a>;

    fn fetch<'a>(&self, token: &'a ()) -> Self::Output<'a>;
}

struct Handler;

impl Family for Handler {
    type Output<'a> = u8;

    fn fetch<'a>(&self, _: &'a ()) -> u8 {
        42
    }
}

fn verify_default<T: Default>(value: T) -> (T, T) {
    (value, T::default())
}

fn accept<'a>(token: &'a (), family: impl Family<Output<'a>: Default + Debug>) {
    let (value, default) = verify_default(family.fetch(token));
    println!("{value:?} {default:?}");
}

fn main() {
    accept(&(), Handler);
}
