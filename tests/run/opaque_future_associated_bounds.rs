use std::{
    fmt::Display,
    future::{Future, ready},
    pin::pin,
    task::{Context, Poll, Waker},
};

trait SendFuture: Future + Send {}
impl<F: Future + Send> SendFuture for F {}

trait Produces: SendFuture<Output = Result<Self::Value, ()>> {
    type Value;
}

impl<V, F: SendFuture<Output = Result<V, ()>>> Produces for F {
    type Value = V;
}

fn produce<'a>(text: &'a str) -> impl Produces<Value: Display + Send + 'a> {
    ready(Ok::<_, ()>(text))
}

trait Read: Sync {
    fn get<'a>(&'a self, text: &'a str) -> impl Produces<Value: Display + Send + 'a>;

    fn read<'a>(&'a self, first: &'a str, second: &'a str) -> impl Future<Output = String> + Send {
        async {
            let first = produce(first).await.unwrap();
            let second = self.get(second).await.unwrap();
            format!("{first} {second}")
        }
    }
}

struct Reader;

impl Read for Reader {
    async fn get<'a>(&'a self, text: &'a str) -> Result<impl Display + Send + 'a, ()> {
        Ok(text)
    }
}

fn main() {
    let reader = Reader;
    let mut future = pin!(reader.read("first", "second"));
    let mut cx = Context::from_waker(Waker::noop());
    let Poll::Ready(value) = future.as_mut().poll(&mut cx) else {
        panic!("future should finish in one poll");
    };
    println!("{value}");
}
