struct Entry<'a>(&'a u32);

trait Query {
    type State;

    fn entries(state: &Self::State) -> impl Iterator<Item = Entry<'_>>;
}

struct Empty;

impl Query for Empty {
    type State = ();

    fn entries(_: &Self::State) -> impl Iterator<Item = Entry<'_>> {
        core::iter::empty()
    }
}

impl<T> Query for &T {
    type State = u32;

    fn entries(state: &Self::State) -> impl Iterator<Item = Entry<'_>> {
        core::iter::once(Entry(state))
    }
}

fn entries(state: &((), u32)) -> impl Iterator<Item = Entry<'_>> {
    core::iter::empty()
        .chain(Empty::entries(&state.0))
        .chain(<&'static u8>::entries(&state.1))
}

fn main() {
    let state = ((), 17);
    let mut iter = entries(&state);
    let value = iter.next().unwrap();
    assert!(iter.next().is_none());
    println!("{}", value.0);
}
