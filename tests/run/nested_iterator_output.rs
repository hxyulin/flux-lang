use std::iter::{Chain, Once, once};

type Path = Chain<Chain<Chain<Once<u32>, Once<u32>>, Once<u32>>, Once<u32>>;

trait Shape {
    type Path<'a>: Iterator<Item = u32> + 'a
    where
        Self: 'a;

    fn path(&self) -> Self::Path<'_>;
}

struct ShapePoints;

impl Shape for ShapePoints {
    type Path<'a> = Path;

    fn path(&self) -> Path {
        once(7).chain(once(11)).chain(once(13)).chain(once(11))
    }
}

fn main() {
    let sum: u32 = ShapePoints.path().sum();
    println!("{sum}");
}
