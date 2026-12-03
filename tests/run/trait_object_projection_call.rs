use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

trait Extract<S>: Sized {
    type Error;

    fn extract<'a>(state: &'a S) -> Pin<Box<dyn Future<Output = Result<Self, Self::Error>> + Send + 'a>>
    where
        Self: 'a,
        S: 'a;
}

struct Extension<T>(T);

impl<T: Send + 'static, S: Sync> Extract<S> for Extension<T> {
    type Error = u32;

    fn extract<'a>(state: &'a S) -> Pin<Box<dyn Future<Output = Result<Self, Self::Error>> + Send + 'a>>
    where
        Self: 'a,
        S: 'a,
    {
        Box::pin(async move {
            let _ = state;
            Err(42)
        })
    }
}

struct Info<T>(T);

impl<T: Send + 'static, S: Sync> Extract<S> for Info<T> {
    type Error = <Extension<Self> as Extract<S>>::Error;

    fn extract<'a>(state: &'a S) -> Pin<Box<dyn Future<Output = Result<Self, Self::Error>> + Send + 'a>>
    where
        Self: 'a,
        S: 'a,
    {
        Box::pin(async move { Extension::<Self>::extract(state).await.map(|Extension(value)| value) })
    }
}

fn main() {
    let mut cx = Context::from_waker(Waker::noop());
    let mut response = Info::<u32>::extract(&true);
    let Poll::Ready(Err(error)) = response.as_mut().poll(&mut cx) else {
        panic!("expected an extraction error");
    };
    println!("{error}");
}
