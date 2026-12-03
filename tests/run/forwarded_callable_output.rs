use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

fn boxed_reader<F>(callback: F) -> Box<dyn Fn(&u32) -> &u32>
where
    F: for<'a> Fn(&'a u32) -> &'a u32 + 'static,
{
    Box::new(callback)
}

fn read(value: &u32) -> &u32 {
    value
}

type BoxFuture<'a> = Pin<Box<dyn Future<Output = u32> + Send + 'a>>;

fn shared_step<F>(callback: F) -> Arc<dyn Fn(&mut u32) -> BoxFuture<'_> + Send + Sync>
where
    F: for<'a> Fn(&'a mut u32) -> BoxFuture<'a> + Send + Sync + 'static,
{
    Arc::new(callback)
}

fn step(value: &mut u32) -> BoxFuture<'_> {
    Box::pin(async move {
        *value += 1;
        *value
    })
}

fn main() {
    let mut value = 41;
    assert_eq!(*boxed_reader(read)(&value), 41);
    let callback = shared_step(step);
    let mut future = callback(&mut value);
    let mut cx = Context::from_waker(Waker::noop());
    assert_eq!(future.as_mut().poll(&mut cx), Poll::Ready(42));
    drop(future);
    println!("{value}");
}
