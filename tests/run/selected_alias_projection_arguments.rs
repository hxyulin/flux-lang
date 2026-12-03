use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

trait Database: 'static {
    type Column: Sync + 'static;
    type Statement: 'static;
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

fn require_send<T: Send>(value: T) -> T {
    value
}

fn continue_with<F: Future, C: FnOnce(F::Output) -> F::Output>(future: F, callback: C) -> (F, C) {
    (future, callback)
}

trait Apply<T> {
    type Output;

    fn apply(self, value: T) -> Self::Output;
}

impl<T, F, O> Apply<T> for F
where
    F: FnOnce(T) -> O,
{
    type Output = O;

    fn apply(self, value: T) -> O {
        self(value)
    }
}

fn continue_opaque<F, C, O>(future: F, callback: C) -> impl Future<Output = O> + Send
where
    F: Future + Send,
    C: Apply<F::Output, Output = O> + Send,
{
    async move { callback.apply(future.await) }
}

trait Executor<'connection> {
    type Db: Database;

    fn prepare_empty<'task>(self) -> BoxFuture<'task, Option<<Self::Db as Database>::Statement>>
    where
        Self: Sized,
        'connection: 'task,
    {
        let future = self.prepare(&[]);
        let (future, callback) = require_send(continue_with(future, |result| result));
        Box::pin(require_send(continue_opaque(future, callback)))
    }

    fn prepare<'task>(
        self,
        columns: &'task [<Self::Db as Database>::Column],
    ) -> BoxFuture<'task, Option<<Self::Db as Database>::Statement>>
    where
        'connection: 'task;
}

struct Pool<D: Database>(PhantomData<D>);

impl<'connection, D: Database> Executor<'connection> for &Pool<D> {
    type Db = D;

    fn prepare<'task>(
        self,
        columns: &'task [<Self::Db as Database>::Column],
    ) -> BoxFuture<'task, Option<<Self::Db as Database>::Statement>>
    where
        'connection: 'task,
    {
        Box::pin(async move {
            println!("{}", columns.len());
            None
        })
    }
}

struct Memory;

impl Database for Memory {
    type Column = u32;
    type Statement = u64;
}

fn main() {
    let columns = [1, 2, 3];
    let mut task = (&Pool::<Memory>(PhantomData)).prepare(&columns);
    let mut context = Context::from_waker(Waker::noop());
    assert_eq!(task.as_mut().poll(&mut context), Poll::Ready(None));
    let mut empty = (&Pool::<Memory>(PhantomData)).prepare_empty();
    assert_eq!(empty.as_mut().poll(&mut context), Poll::Ready(None));
}
