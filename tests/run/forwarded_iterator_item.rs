use std::marker::PhantomData;

trait Query {
    type Item<'a, 'b>;
}

struct Pair;
impl Query for Pair {
    type Item<'a, 'b> = (&'a u8, &'b u8);
}

struct Rows<'a, 'b, Q: Query> {
    row: Option<Q::Item<'a, 'b>>,
    query: PhantomData<Q>,
}

impl<'a, 'b, Q: Query> Iterator for Rows<'a, 'b, Q> {
    type Item = Q::Item<'a, 'b>;

    fn next(&mut self) -> Option<Self::Item> {
        self.row.take()
    }
}

fn main() {
    let a = 3;
    let b = 5;
    let mut rows = Rows::<Pair> {
        row: Some((&a, &b)),
        query: PhantomData,
    };
    let (a, b) = rows.next().unwrap();
    println!("{a} {b} {}", rows.next().is_none());
}
