use std::future::{Future, pending, ready};
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

async fn never() -> ! {
    pending::<()>().await;
    unreachable!()
}

fn diverging() -> Pin<Box<dyn Future<Output = Result<(), u32>>>> {
    Box::pin(async move { never().await })
}

fn produced<F, T>(make: F) -> Pin<Box<dyn Future<Output = u32> + Send>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Future<Output = u32> + Send,
{
    Box::pin(async move { make().await })
}

struct Ticket<'a>(&'a u32, std::marker::PhantomData<*const ()>);

// SAFETY: the ticket stores a shared integer and the marker owns no pointer.
unsafe impl Send for Ticket<'_> {}

async fn use_ticket(value: &u32) -> u32 {
    let ticket = Ticket(value, std::marker::PhantomData);
    ready(()).await;
    *ticket.0
}

trait Read {
    fn read(&mut self) -> impl Future<Output = u32> + Send;
}

struct Reader(u32);

impl Read for Reader {
    async fn read(&mut self) -> u32 {
        use_ticket(&self.0).await
    }
}

trait Controller<'a>: Sized {
    type Counter;

    fn counter(&self) -> Self::Counter;
    async fn advance(&mut self) -> u32;
}

struct BorrowedController<'a>(&'a mut u32);

impl<'a> Controller<'a> for BorrowedController<'a> {
    type Counter = u32;

    fn counter(&self) -> Self::Counter {
        *self.0
    }

    async fn advance(&mut self) -> u32 {
        *self.0 += ready(1).await;
        *self.0
    }
}

trait Source: Send + Sync + 'static {
    fn value(&self) -> u32;
}

impl Source for u32 {
    fn value(&self) -> u32 {
        *self
    }
}

trait WrapSource {
    type Output;

    fn wrap<S: Source>(self, source: S) -> impl Future<Output = Self::Output> + Send;
}

impl WrapSource for () {
    type Output = Box<dyn Source>;

    async fn wrap<S: Source>(self, source: S) -> Self::Output {
        Box::new(source)
    }
}

trait Service {
    type Reply;
}

impl Service for () {
    type Reply = u32;
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn reply<S: Service>(
    value: S::Reply,
) -> Pin<Box<dyn Future<Output = Result<S::Reply, BoxError>> + Send>>
where
    S::Reply: Send + 'static,
{
    Box::pin(async move { Ok(value) })
}

fn main() {
    let mut cx = Context::from_waker(Waker::noop());
    assert_eq!(diverging().as_mut().poll(&mut cx), Poll::Pending);
    println!("{:?}", produced(|| ready(42)).as_mut().poll(&mut cx));
    let mut reader = Reader(47);
    println!("{:?}", Box::pin(reader.read()).as_mut().poll(&mut cx));
    let mut counter = 12;
    let mut controller = BorrowedController(&mut counter);
    println!("{}", controller.counter());
    let mut future = Box::pin(controller.advance());
    let result = future.as_mut().poll(&mut cx);
    println!("{result:?}");
    println!("{:?}", reply::<()>(71).as_mut().poll(&mut cx));
    if let Poll::Ready(source) = Box::pin(().wrap(59u32)).as_mut().poll(&mut cx) {
        println!("{}", source.value());
    }
}
