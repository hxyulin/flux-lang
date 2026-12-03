use std::convert::Infallible;

trait FutureLike {
    type Output;

    fn value(self) -> Self::Output;
}

trait Wait: FutureLike {}
impl<T: FutureLike> Wait for T {}

struct Ready<T>(T);

impl<T> FutureLike for Ready<T> {
    type Output = T;

    fn value(self) -> T {
        self.0
    }
}

fn direct() -> impl Wait<Output = Result<impl Iterator<Item = u8>, ()>> {
    Ready(Ok([42u8].into_iter()))
}

fn forward() -> impl Wait<Output = Result<impl Iterator<Item = u8>, ()>> {
    direct()
}

#[allow(dead_code, unreachable_code)]
fn unreachable(value: Infallible) -> impl Wait<Output = Result<Option<u32>, ()>> {
    Ready(match value {})
}

fn main() {
    println!("{}", forward().value().unwrap().next().unwrap());
}
