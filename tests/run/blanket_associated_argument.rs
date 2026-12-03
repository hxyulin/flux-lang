struct Request<T>(T);
struct Response<T>(T);

trait Service<X> {
    type Output;
    type Error;
    fn call(self, request: X) -> Self::Output;
}

trait Adapter<X> {
    type Item;
    fn adapt(self, input: X) -> Self::Item;
}

impl<S, A, B> Adapter<A> for S
where
    S: Service<Request<A>, Output = Response<B>>,
    S::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    type Item = B;
    fn adapt(self, input: A) -> B {
        self.call(Request(input)).0
    }
}

fn use_adapter<S: Adapter<A>, A>(service: S, input: A) -> S::Item {
    service.adapt(input)
}

fn through_service<S, A, B>(service: S, input: A) -> B
where
    S: Service<Request<A>, Output = Response<B>>,
    S::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    use_adapter(service, input)
}

struct Increment;
impl Service<Request<u32>> for Increment {
    type Output = Response<u32>;
    type Error = std::convert::Infallible;
    fn call(self, request: Request<u32>) -> Self::Output {
        Response(request.0 + 1)
    }
}

fn main() {
    println!("{}", through_service(Increment, 41));
}
