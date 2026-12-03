use core::future::{Future, poll_fn};
use core::task::{Context, Poll, Waker};

async fn forward(input: Poll<Result<u32, u8>>) -> Result<u32, u8> {
    poll_fn(|_| {
        let value = input?;
        let Poll::Ready(value) = value else {
            return Poll::Pending;
        };
        Poll::Ready(Ok(value + 1))
    })
    .await
}

fn main() {
    let mut context = Context::from_waker(Waker::noop());
    for input in [Poll::Ready(Ok(16)), Poll::Ready(Err(4)), Poll::Pending] {
        let mut future = Box::pin(forward(input));
        println!("{:?}", future.as_mut().poll(&mut context));
    }
}
