trait Atomicity: 'static {}
impl Atomicity for u32 {}

struct Value<A: Atomicity>(A);

trait Sink<A: Atomicity> {
    fn put(&mut self, value: Value<A>);

    fn one<T: Into<Value<A>>>(mut self, value: T)
    where
        Self: Sized,
    {
        self.put(value.into());
    }
}

struct Print;

impl Sink<u32> for Print {
    fn put(&mut self, value: Value<u32>) {
        println!("{}", value.0);
    }
}

fn main() {
    Print.one(Value(17));
}
