use core::marker::PhantomData;

trait TupleCollect: Sized {
    type Item;
    fn collect_next<I: Iterator<Item = Self::Item>>(iter: &mut I) -> Option<Self>;
}

impl<T> TupleCollect for (T, T) {
    type Item = T;

    fn collect_next<I: Iterator<Item = T>>(iter: &mut I) -> Option<Self> {
        Some((iter.next()?, iter.next()?))
    }
}

impl<T> TupleCollect for (T, T, T) {
    type Item = T;

    fn collect_next<I: Iterator<Item = T>>(iter: &mut I) -> Option<Self> {
        Some((iter.next()?, iter.next()?, iter.next()?))
    }
}

trait Homogeneous: TupleCollect {}
impl<T: TupleCollect> Homogeneous for T {}

struct Tuples<I, T>(I, PhantomData<T>);

impl<I: Iterator, T: Homogeneous<Item = I::Item>> Iterator for Tuples<I, T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        T::collect_next(&mut self.0)
    }
}

trait IteratorExt: Iterator {
    fn tuples<T: Homogeneous<Item = Self::Item>>(self) -> Tuples<Self, T>
    where
        Self: Sized,
    {
        Tuples(self, PhantomData)
    }
}
impl<I: Iterator> IteratorExt for I {}

#[derive(Debug)]
struct Element(u32, u32);

impl From<(u32, u32)> for Element {
    fn from(value: (u32, u32)) -> Self {
        Element(value.0, value.1)
    }
}

fn main() {
    let values = [17u32, 29, 47, 53];
    let elements: Vec<_> = values
        .iter()
        .tuples()
        .map(|(a, b)| Element::from((*a, *b)))
        .collect();
    println!("{elements:?}");

    let mut lengths = Vec::new();
    for (row, (left, right)) in "aé\n中d\nxyz\nß".lines().tuples().enumerate() {
        lengths.push((row, left.chars().zip(right.chars()).count()));
    }
    println!("{lengths:?}");
}
