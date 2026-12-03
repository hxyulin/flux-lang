use std::fmt;

trait Future {
    type Item;
}

trait IntoFuture {
    type Item;
    type Future;
}

impl<F: Future> IntoFuture for F {
    type Item = F::Item;
    type Future = F;
}

#[derive(Debug)]
struct Chain<A, B>(A, B);

struct Flatten<A: Future>(Chain<A, <A::Item as IntoFuture>::Future>)
where
    A::Item: IntoFuture;

impl<A> fmt::Debug for Flatten<A>
where
    A: Future + fmt::Debug,
    A::Item: IntoFuture,
    <<A as IntoFuture>::Item as IntoFuture>::Future: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Debug)]
struct Outer(u32);

#[derive(Debug)]
struct Inner(u32);

impl Future for Outer {
    type Item = Inner;
}

impl Future for Inner {
    type Item = ();
}

fn main() {
    println!("{:?}", Flatten(Chain(Outer(13), Inner(5))));
}
