//! Exercise rustc's implied bounds compatibility for this crate name.

use std::marker::PhantomData;

trait Param: Sized {
    type State: Default + 'static;
    type Item<'s>: Param<State = Self::State>;
}

struct State<D>(PhantomData<D>);

impl<D> Default for State<D> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

struct Query<'s, D>(&'s State<D>);

impl<D: 'static> Param for Query<'_, D> {
    type State = State<D>;
    type Item<'s> = Query<'s, D>;
}

impl<A: Param, B: Param> Param for (A, B) {
    type State = (A::State, B::State);
    type Item<'s> = (A::Item<'s>, B::Item<'s>);
}

struct ParamSet<'s, T: Param>(&'s mut T::State);

fn elided(_: ParamSet<(Query<(&u8, &u8)>, Query<u8>)>) {}

fn implied<'a>(
    _: ParamSet<(Query<'_, (&'a u8, &'a u8)>, Query<'_, u8>)>,
    value: &'a u8,
) -> &'static u8 {
    value
}

static VALUE: u8 = 17;

fn main() {
    let mut state = Default::default();
    elided(ParamSet(&mut state));
    let result = implied(ParamSet(&mut state), &VALUE);
    println!("{result}");
}
