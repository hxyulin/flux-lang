use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

type BoxFuture<'a> = Pin<Box<dyn Future<Output = u32> + Send + 'a>>;

fn read(value: &u32) -> BoxFuture<'_> {
    Box::pin(async move { *value })
}

const READ: for<'a> fn(&'a u32) -> BoxFuture<'a> = read;

fn read_through_pointer(value: &u32) -> BoxFuture<'_> {
    Box::pin(async { READ(value).await })
}

fn main() {
    let value = 42;
    let mut future = read_through_pointer(&value);
    let mut context = Context::from_waker(Waker::noop());
    assert_eq!(future.as_mut().poll(&mut context), Poll::Ready(42));
    println!("read {value}");
}
