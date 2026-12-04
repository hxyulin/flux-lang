// Borrowed constant expressions that cannot panic live in static storage,
// and `const` blocks work where lifetimes or coroutines surround them.
use std::future::Future;
use std::task::{Context, Poll, Waker};

const WIDTH: usize = 4;

fn sizes() -> &'static [usize] {
    &[
        WIDTH,
        WIDTH * 2,
        1 << 3,
        WIDTH - 1,
        usize::MAX,
        size_of::<u32>(),
    ]
}

fn flags() -> &'static [bool] {
    &[WIDTH > 3, !true, WIDTH == 5, WIDTH != 4]
}

fn casts() -> (&'static u8, &'static i64, &'static f32) {
    (&(WIDTH as u8), &-(WIDTH as i64), &(1.5 + 2.0))
}

fn empty<'a>(_: &'a str) -> Vec<&'a str> {
    const { Vec::<&'a str>::new() }
}

async fn add(x: u32) -> u32 {
    x + const { 3 + 4 }
}

fn main() {
    println!("{:?} {:?} {:?}", sizes(), flags(), casts());
    println!("{}", empty("a").len());
    let mut context = Context::from_waker(Waker::noop());
    let mut future = Box::pin(add(1));
    if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
        println!("{value}");
    }
    // A drop that does nothing before a function item is made and called.
    let name = String::from("a");
    let owned = name;
    std::mem::drop(owned);
    let show = show::<&str>;
    show("item");
    let values = vec![1, 2, 3];
    println!("{}", values.len().min(2));
}

fn show<T: std::fmt::Display>(value: T) {
    println!("{value}");
}
