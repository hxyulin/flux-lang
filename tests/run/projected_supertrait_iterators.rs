use std::marker::PhantomData;

trait ItemValue {
    fn value(self) -> u32;
}

impl ItemValue for u32 {
    fn value(self) -> u32 {
        self
    }
}

trait ValueIterator: Iterator<Item: ItemValue> {}
impl ValueIterator for std::array::IntoIter<u32, 2> {}

trait Data {
    type ReadOnly: ReadOnlyData;
    type Item<'a, 'b>;
    fn item<'a, 'b>(value: u32) -> Self::Item<'a, 'b>;
}

trait ReadOnlyData: Data {}

impl Data for u32 {
    type ReadOnly = Self;
    type Item<'a, 'b> = u32;

    fn item<'a, 'b>(value: u32) -> Self::Item<'a, 'b> {
        value * 2
    }
}

impl ReadOnlyData for u32 {}

struct Query<'a, 'b, D: Data, I>(I, PhantomData<(&'a (), &'b (), D)>);

impl<'a, 'b, D: ReadOnlyData, I: Iterator<Item: ItemValue>> Iterator for Query<'a, 'b, D, I> {
    type Item = Result<D::Item<'a, 'b>, ()>;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|item| Ok(D::item(item.value())))
    }
}

struct Unwrapped<I>(I);

impl<T, E: std::fmt::Debug, I: Iterator<Item = Result<T, E>>> Iterator for Unwrapped<I> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.0.next().map(Result::unwrap)
    }
}

impl<I: ValueIterator> ValueIterator for Unwrapped<Query<'_, '_, u32, I>> {}

fn consume<I: ValueIterator<Item = u32>>(items: I) -> u32 {
    items.sum()
}

fn main() {
    let query = Query::<u32, _>([3, 5].into_iter(), PhantomData);
    println!("{}", consume(Unwrapped(query)));
}
