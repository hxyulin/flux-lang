use std::future::Future;
use std::pin::Pin;

trait Extract<State> {
    type Error;
}

type BoxFuture<T> = Pin<Box<dyn Future<Output = T>>>;

struct Extraction<E, S>
where
    E: Extract<S>,
{
    result: BoxFuture<Result<u32, E::Error>>,
}

struct Extractor;
impl Extract<()> for Extractor {
    type Error = u32;
}

fn main() {
    let extraction: Extraction<Extractor, ()> = Extraction {
        result: Box::pin(async { Ok(42) }),
    };
    drop(extraction.result);
    println!("extracted");
}
