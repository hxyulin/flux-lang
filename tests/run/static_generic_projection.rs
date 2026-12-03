use std::marker::PhantomData;

trait Component: Capability<Access = Writable> + 'static {}
impl Component for u32 {}

struct Writable;

trait Capability {
    type Access;
}

impl Capability for u32 {
    type Access = Writable;
}

trait Data {}
impl<T: Capability<Access = Writable> + 'static> Data for &'static T {}

trait Parameter {
    type State: 'static;
}

struct Query<'world, 'state, Q: Data>(&'world (), &'state (), PhantomData<Q>);
struct QueryState<Q: Data>(u32, PhantomData<Q>);

impl<Q: Data + 'static> Parameter for Query<'_, '_, Q> {
    type State = QueryState<Q>;
}

impl<P: Parameter> Parameter for (P,) {
    type State = (P::State,);
}

type Fields<'world, 'state, R> = (Query<'world, 'state, &'static R>,);

struct Saved<R: Component> {
    items: <Fields<'static, 'static, R> as Parameter>::State,
}

fn main() {
    let saved = Saved::<u32> {
        items: (QueryState(42, PhantomData),),
    };
    let (state,) = saved.items;
    println!("{}", state.0);
}
