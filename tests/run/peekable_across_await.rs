use std::future::{Future, ready};
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

async fn sum(values: &[u32]) -> u32 {
    let mut values = values.iter().peekable();
    assert!(values.peek().is_some());
    ready(()).await;
    values.copied().sum()
}

fn require_send<F: Future + Send>(future: F) -> F {
    future
}

fn sum_in_background(values: &[u32]) -> Pin<Box<dyn Future<Output = u32> + Send + '_>> {
    Box::pin(require_send(async move { sum(values).await }))
}

fn main() {
    let values = [13, 29];
    let mut future = sum_in_background(&values);
    let mut context = Context::from_waker(Waker::noop());
    let Poll::Ready(total) = future.as_mut().poll(&mut context) else {
        panic!("the sum suspended");
    };
    println!("{total}");
}
