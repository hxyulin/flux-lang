use std::ops::Deref;

struct State<S>(S);

impl<S: PartialEq> PartialEq<S> for State<S> {
    fn eq(&self, value: &S) -> bool {
        self.0 == *value
    }
}

impl<S> Deref for State<S> {
    type Target = S;

    fn deref(&self) -> &S {
        &self.0
    }
}

fn compare<S: PartialEq>(left: &State<S>, right: &State<S>) -> bool {
    PartialEq::eq(left, right)
}

fn main() {
    println!(
        "{} {}",
        compare(&State(7), &State(7)),
        compare(&State(7), &State(8))
    );
}
