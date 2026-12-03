struct Explicit<I>(I);

impl<I: Iterator> Iterator for Explicit<I> {
    type Item = I::Item;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next()
    }
}

impl<I: Iterator, Input: IntoIterator<IntoIter = I>> From<Input> for Explicit<I> {
    fn from(input: Input) -> Self {
        Self(input.into_iter())
    }
}

struct Projected<I>(I);

impl<I: Iterator> Iterator for Projected<I> {
    type Item = I::Item;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next()
    }
}

impl<Input: IntoIterator> From<Input> for Projected<Input::IntoIter> {
    fn from(input: Input) -> Self {
        Self(input.into_iter())
    }
}

fn main() {
    let mut explicit = Explicit::from([20, 22]);
    let mut projected = Projected::from([2, 40]);
    assert_eq!(explicit.next(), Some(20));
    assert_eq!(projected.next(), Some(2));
    println!("{}", explicit.next().unwrap() + projected.next().unwrap());
}
