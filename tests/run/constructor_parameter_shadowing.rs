enum State<State> {
    Value(State),
    Empty,
}

impl<State> Default for self::State<State> {
    fn default() -> Self {
        self::State::Empty
    }
}

fn main() {
    let wrapped = Some(42u32).map(State::Value).unwrap();
    let State::Value(value) = wrapped else { unreachable!() };
    assert!(matches!(State::<u32>::default(), State::Empty));
    println!("{value}");
}
