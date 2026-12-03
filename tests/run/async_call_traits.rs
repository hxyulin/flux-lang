use std::future::{Future, ready};
use std::task::{Context, Poll, Waker};

fn run<F: Future>(future: F) -> F::Output {
    let mut pinned = std::pin::pin!(future);
    let mut ctx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = pinned.as_mut().poll(&mut ctx) {
            return value;
        }
    }
}

async fn once(f: impl AsyncFnOnce(i32) -> i32) -> i32 {
    f(3).await
}

async fn shared(f: impl AsyncFn(i32) -> i32) -> i32 {
    f(5).await + f(6).await
}

async fn mutable(mut f: impl AsyncFnMut(i32) -> i32) -> i32 {
    f(7).await + f(8).await
}

async fn increase(value: i32) -> i32 {
    value + 2
}

async fn borrowed(f: impl for<'a> AsyncFn(&'a str) -> usize) -> usize {
    let value = String::from("abcd");
    f(&value).await
}

async fn length(value: &str) -> usize {
    value.len()
}

fn twice<F: Fn() -> R, R: Future<Output = i32>>(factory: F) -> i32 {
    run(factory()) + run(factory())
}

fn main() {
    let mut offset = 10;
    let read = run(shared(increase));
    let write = run(mutable(|value| {
        offset += value;
        ready(offset)
    }));
    let one = run(once(|value| ready(value * 5)));
    let pointer: fn(i32) -> _ = increase;
    println!("{} {} {} {} {}", read, write, offset, one, run(once(pointer)));
    let closure = async |(left, right): (i32, i32)| -> i32 {
        let doubled = ready(left * 2).await;
        doubled + right
    };
    println!("{} {}", run(closure((7, 3))), run(once(async |value| value + 4)));
    let text = String::from("hello");
    let two = run(shared(async |value| value + text.len() as i32));
    let owned = String::from("owned");
    let consume = run(once(async move |value| {
        let len = owned.len() as i32;
        drop(owned);
        value + len
    }));
    println!("{} {} {} {}", two, text, consume, run(borrowed(length)));
    let mut local = 9;
    let reference = &local;
    let shared_reference = run(shared(async move |value| value + *reference));
    let sync_reference = twice(async move || {
        ready(()).await;
        *reference
    });
    local += 1;
    println!("{shared_reference} {sync_reference} {local}");

    let mut borrowed = String::from("borrowed");
    let borrow_once = run(once(async |value| {
        ready(()).await;
        borrowed.push('!');
        value + borrowed.len() as i32
    }));
    let owned = String::from("owned");
    let own_once = run(once(async move |value| {
        ready(()).await;
        value + owned.len() as i32
    }));
    println!("{borrow_once} {borrowed} {own_once}");
}
