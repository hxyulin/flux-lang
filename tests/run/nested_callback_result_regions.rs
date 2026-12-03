use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

struct Continuation<F, C, Next>(F, C, Option<Next>);

impl<F, C, Next> Future for Continuation<F, C, Next>
where
    Next: Future,
{
    type Output = Next::Output;

    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
        // This test checks constructing and dropping the continuation.
        Poll::Pending
    }
}

trait FutureExt: Future + Sized {
    fn then<C, Next, T>(self, callback: C) -> Continuation<Self, C, Next>
    where
        Self: Send,
        C: FnOnce(Self::Output) -> Next + Send,
        Next: Future<Output = T> + Send,
    {
        Continuation(self, callback, None)
    }

    fn boxed<'a>(self) -> BoxFuture<'a, Self::Output>
    where
        Self: Send + 'a,
    {
        Box::pin(self)
    }
}

impl<F: Future> FutureExt for F {}

trait Database: 'static {
    type Row: Send + 'static;
}

trait Executor<'connection>: Sized {
    type Db: Database;

    fn fetch<'task, 'query: 'task, E>(
        self,
        query: E,
    ) -> BoxFuture<'task, Option<<Self::Db as Database>::Row>>
    where
        'connection: 'task,
        E: AsRef<u32> + 'query,
    {
        let future = self.fetch_optional(query);
        let continuation = future.then(|row| async move { row });
        continuation.boxed()
    }

    fn fetch_optional<'task, 'query: 'task, E>(
        self,
        query: E,
    ) -> BoxFuture<'task, Option<<Self::Db as Database>::Row>>
    where
        'connection: 'task,
        E: AsRef<u32> + 'query;
}

struct Memory;

impl Database for Memory {
    type Row = u32;
}

impl<'connection> Executor<'connection> for &'connection Memory {
    type Db = Memory;

    fn fetch_optional<'task, 'query: 'task, E>(self, query: E) -> BoxFuture<'task, Option<u32>>
    where
        'connection: 'task,
        E: AsRef<u32> + 'query,
    {
        let value = *query.as_ref();
        Box::pin(async move { Some(value) })
    }
}

struct Query(u32);

impl AsRef<u32> for Query {
    fn as_ref(&self) -> &u32 {
        &self.0
    }
}

fn main() {
    let database = Memory;
    let query = Query(42);
    drop((&database).fetch(&query));
    println!("query value {}", query.as_ref());
}
