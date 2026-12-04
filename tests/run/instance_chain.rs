//! The recursion limit counts how often a chain of instances comes back to
//! one function, not how long the chain is.

struct Next<T>(T);

trait Length {
    fn length() -> u32;
}

impl Length for () {
    fn length() -> u32 {
        0
    }
}

impl<T: Length> Length for Next<T> {
    fn length() -> u32 {
        1 + one::<T>()
    }
}

fn one<T: Length>() -> u32 {
    two::<T>()
}

fn two<T: Length>() -> u32 {
    T::length()
}

type Eight<T> = Next<Next<Next<Next<Next<Next<Next<Next<T>>>>>>>>;

fn main() {
    println!("{}", <Eight<Eight<Eight<Eight<Eight<Eight<Eight<()>>>>>>>>::length());
}
