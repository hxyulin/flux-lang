use std::marker::PhantomData;

trait Dimension {}

struct Axis;
impl Dimension for Axis {}

struct ViewRepr<T>(T);

trait RawData {
    type Element;
}

impl<A> RawData for ViewRepr<&A> {
    type Element = A;
}

struct ArrayBase<S, D, A = <S as RawData>::Element>
where
    S: RawData<Element = A>,
{
    storage: S,
    _dimension: D,
    element: PhantomData<A>,
}

type ArrayView<'a, A, D> = ArrayBase<ViewRepr<&'a A>, D>;

trait AsArray<'a, A: 'a, D = Axis>: Into<ArrayView<'a, A, D>>
where
    D: Dimension,
{
}

impl<'a, A: 'a, D, T> AsArray<'a, A, D> for T
where
    T: Into<ArrayView<'a, A, D>>,
    D: Dimension,
{
}

impl<'a, A> ArrayView<'a, A, Axis> {
    fn from_value(value: &'a A) -> Self {
        Self {
            storage: ViewRepr(value),
            _dimension: Axis,
            element: PhantomData,
        }
    }
}

impl<'a, A> From<&'a A> for ArrayView<'a, A, Axis> {
    fn from(value: &'a A) -> Self {
        ArrayView::<'a, A, Axis>::from_value(value)
    }
}

impl<'a, A> IntoIterator for ArrayView<'a, A, Axis> {
    type Item = ArrayView<'a, A, Axis>;
    type IntoIter = std::option::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        Some(self).into_iter()
    }
}

fn view<'a, A: 'a>(input: impl AsArray<'a, A>) -> ArrayView<'a, A, Axis> {
    input.into()
}

fn main() {
    let value = 42;
    let view = view::<u32>(&value);
    println!("{}", *view.into_iter().next().unwrap().storage.0);
}
