use std::marker::PhantomData;

trait Element {
    type Item;
}

impl<T, const N: usize> Element for [T; N] {
    type Item = T;
}

struct Buffer<A: Element>(Option<A::Item>);

trait Label: Send + Sync {
    fn value(&self) -> u32;
}

impl Label for u32 {
    fn value(&self) -> u32 {
        *self
    }
}

trait Component: Send + Sync + 'static {}
trait Resource: Component {}

struct Labels<M: Send + Sync + 'static>(
    Buffer<[&'static dyn Label; 6]>,
    PhantomData<M>,
);

impl<M: Send + Sync + 'static> Component for Labels<M> where Self: 'static {}
impl<M: Send + Sync + 'static> Resource for Labels<M> where Self: 'static {}

fn register<T: Resource>(value: T) -> T {
    value
}

static LABEL: u32 = 17;

fn main() {
    let labels = register(Labels(Buffer(Some(&LABEL as &dyn Label)), PhantomData::<()>));
    println!("{}", labels.0.0.unwrap().value());
}
