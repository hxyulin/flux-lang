use std::future::Future;
use std::ops::Deref;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

trait Event {
    type Trigger<'a>: 'a
    where
        Self: 'a;
}

struct Counter;

impl Event for Counter {
    type Trigger<'a> = Option<&'a u32>;
}

fn make<'a, E>(_: &'a E) -> E::Trigger<'a>
where
    E: Event<Trigger<'a>: Default>,
{
    <E::Trigger<'a> as Default>::default()
}

trait View<'a> {
    fn read(&self) -> u32;
}

trait Database {
    type Connection;
    type Row<'a>: View<'a>;
}

impl<'a> View<'a> for &'a u32 {
    fn read(&self) -> u32 { **self }
}

impl Database for Counter {
    type Connection = u32;
    type Row<'a> = &'a u32;
}

fn read<DB: Database>(value: DB::Row<'_>) -> u32 {
    DB::Row::read(&value) + <DB as Database>::Row::read(&value)
}

trait Decode<'a, DB: Database>: Sized {
    fn decode(value: <DB as Database>::Row<'a>) -> Self;
}

impl<'a> Decode<'a, Counter> for &'a u32 {
    fn decode(value: &'a u32) -> Self { value }
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

trait Acquire<'a> {
    type Database: Database;
    type Connection: Deref<Target = <Self::Database as Database>::Connection>;

    fn acquire(self) -> BoxFuture<'a, Self::Connection>;
}

impl<'a> Acquire<'a> for &'a u32 {
    type Database = Counter;
    type Connection = &'a u32;

    fn acquire(self) -> BoxFuture<'a, Self::Connection> {
        Box::pin(async move { self })
    }
}

async fn acquire<'a, F: Acquire<'a, Database = Counter>>(source: F) -> u32 {
    *source.acquire().await
}

fn main() {
    assert_eq!(make(&Counter), None);
    println!("{}", read::<Counter>(&47));
    let value = 19;
    let decoded = <&u32 as Decode<Counter>>::decode(&value);
    println!("{decoded}");
    let mut future = std::pin::pin!(acquire(&23));
    let mut context = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut context) {
        Poll::Ready(value) => println!("{value}"),
        Poll::Pending => panic!("acquisition future did not complete"),
    }
}
