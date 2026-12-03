struct View<'a, T>(&'a [T]);
trait AsView<'a, T: 'a, D = ()>: Into<View<'a, T>>
where
    D: Copy,
{
}

impl<'a, T: 'a, D: Copy, S: Into<View<'a, T>>> AsView<'a, T, D> for S {}

impl<'a, T> From<&'a [T]> for View<'a, T> {
    fn from(slice: &'a [T]) -> Self {
        View(slice)
    }
}

fn first<'a, S: AsView<'a, u32>>(source: S) -> &'a u32 {
    &source.into().0[0]
}

fn main() {
    let values = [47, 7];
    println!("{}", first(&values[..]));
}
