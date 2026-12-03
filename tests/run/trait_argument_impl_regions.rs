use std::future::{Future, Ready, ready};
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

struct Request<'a>(&'a u32);

trait Service<R> {
    type Response;
    type Error;
    type Future: Future<Output = Result<Self::Response, Self::Error>>;

    fn call(&mut self, request: R) -> Self::Future;
}

struct Reader;

impl Service<Request<'_>> for Reader {
    type Response = u32;
    type Error = ();
    type Future = Ready<Result<Self::Response, Self::Error>>;

    fn call(&mut self, request: Request<'_>) -> Self::Future {
        ready(Ok(*request.0))
    }
}

fn main() {
    let value = 42;
    let mut future = Reader.call(Request(&value));
    let mut cx = Context::from_waker(Waker::noop());
    assert_eq!(Pin::new(&mut future).poll(&mut cx), Poll::Ready(Ok(42)));
    println!("accepted {value}");
}
