pub struct IteratorStream<Input>(Input);

impl<Input: Iterator> IteratorStream<Input> {
    pub fn new<T>(iter: T) -> Self
    where
        T: IntoIterator<IntoIter = Input, Item = Input::Item>,
    {
        IteratorStream(iter.into_iter())
    }
}

fn main() {
    println!("{}", IteratorStream::new([41u32, 42]).0.last().unwrap());
}
