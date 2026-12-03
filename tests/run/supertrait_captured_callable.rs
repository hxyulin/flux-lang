struct Buffer<'a>(&'a usize);

struct Stream<'a, 's, F>
where
    F: Clone + Fn(Buffer<'a>) -> Option<&'s [u8]>,
{
    handle: Option<Buffer<'a>>,
    get: F,
    lifetime: core::marker::PhantomData<&'s [u8]>,
}

impl<'a, 's, F> ExactSizeIterator for Stream<'a, 's, F> where
    F: Clone + Fn(Buffer<'a>) -> Option<&'s [u8]>
{
}

impl<'a, 's, F> Iterator for Stream<'a, 's, F>
where
    F: Clone + Fn(Buffer<'a>) -> Option<&'s [u8]>,
{
    type Item = Option<&'s [u8]>;

    fn next(&mut self) -> Option<Self::Item> {
        let handle = self.handle.take()?;
        Some((self.get)(handle))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = usize::from(self.handle.is_some());
        (len, Some(len))
    }
}

fn main() {
    let data = [9_u8, 11, 13];
    let index = 1;
    let mut values = Stream {
        handle: Some(Buffer(&index)),
        get: |Buffer(index)| data.get(*index..),
        lifetime: core::marker::PhantomData,
    };
    assert_eq!(values.len(), 1);
    let value = values.next().unwrap().unwrap();
    assert_eq!(value, &[11, 13]);
    assert_eq!(values.len(), 0);
    println!("{value:?}");
}
