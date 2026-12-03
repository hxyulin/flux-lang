trait Query {
    type State;
}

struct Name;

impl Query for &'static Name {
    type State = u32;
}

impl<T: Query> Query for Option<T> {
    type State = T::State;
}

struct Field {
    state: <Option<&'static Name> as Query>::State,
}

fn main() {
    println!("{}", Field { state: 42 }.state);
}
