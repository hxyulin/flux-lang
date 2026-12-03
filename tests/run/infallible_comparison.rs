use std::convert::Infallible;

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum State {
    Ready(u32),
    Impossible { never: Infallible },
}

fn main() {
    println!(
        "{} {} {}",
        State::Ready(42) == State::Ready(42),
        State::Ready(0) == State::Ready(1),
        State::Ready(0) < State::Ready(1)
    );
}
