use std::marker::PhantomData;

trait Asset: Send + Sync + 'static {}
impl Asset for u8 {}

trait Render: Send + Sync + 'static {
    type Source: Asset + Clone;
}

struct Renderer;
impl Render for Renderer {
    type Source = u8;
}

trait Parameter {
    type State: Send + Sync + 'static;
}

struct ResourceRef<'a, T: Asset>(&'a mut T);

impl<T: Asset> Parameter for ResourceRef<'_, T> {
    type State = PhantomData<T>;
}

struct State<P: Parameter + 'static> {
    saved: P::State,
}

struct Cache<A: Render> {
    state: State<ResourceRef<'static, A::Source>>,
}

trait Component: Send + Sync + 'static {}
impl<A: Render> Component for Cache<A> where Cache<A>: Send + Sync + 'static {}

trait Resource: Component {}
impl<A: Render> Resource for Cache<A> where Cache<A>: Send + Sync + 'static {}

fn use_resource<R: Resource>(_: R) -> u8 {
    42
}

fn main() {
    let cache = Cache::<Renderer> {
        state: State { saved: PhantomData },
    };
    println!("{}", use_resource(cache));
}
