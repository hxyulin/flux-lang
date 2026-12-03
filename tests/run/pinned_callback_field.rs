use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

struct Callback<F>(F);
impl<F> Unpin for Callback<F> {}

impl<T, F: FnMut(&mut Context<'_>) -> Poll<T>> Future for Callback<F> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<T> {
        (self.0)(context)
    }
}

fn main() {
    let mut count = 0;
    let mut future = Callback(|_: &mut Context<'_>| {
        count += 1;
        Poll::Ready(count)
    });
    let mut context = Context::from_waker(Waker::noop());
    println!("{:?}", Pin::new(&mut future).poll(&mut context));
    println!("{:?}", Pin::new(&mut future).poll(&mut context));
}
