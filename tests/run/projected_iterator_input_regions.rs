use std::marker::PhantomData;

trait Record<'data> {}
impl<'data> Record<'data> for &'data str {}

trait Rows<'data> {
    type Error;
}

struct Sequence<I, E>(I, PhantomData<E>);

impl<'data, I, R, E> Rows<'data> for Sequence<I, E>
where
    I: Iterator<Item = R>,
    R: Record<'data>,
{
    type Error = E;
}

impl<'data, A: Rows<'data> + ?Sized> Rows<'data> for &mut A {
    type Error = A::Error;
}

trait Visitor<'data> {
    type Value;

    fn visit<A: Rows<'data>>(self, access: A) -> Result<Self::Value, A::Error>;
}

struct Borrowed<'data>(&'data str);

impl<'data> Visitor<'data> for Borrowed<'data> {
    type Value = &'data str;

    fn visit<A: Rows<'data>>(self, access: A) -> Result<Self::Value, A::Error> {
        drop(access);
        Ok(self.0)
    }
}

fn read<'data, V: Visitor<'data>>(records: Vec<&'data str>, visitor: V) -> Result<V::Value, ()> {
    let mut sequence: Sequence<_, ()> = Sequence(records.into_iter(), PhantomData);
    let value = visitor.visit(&mut sequence)?;
    drop(sequence);
    Ok(value)
}

fn main() {
    let data = String::from("borrowed");
    let value = read(vec![&data], Borrowed(&data)).unwrap();
    println!("{value}");
}
