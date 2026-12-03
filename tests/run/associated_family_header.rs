use std::marker::PhantomData;

trait Allocator<D> {
    type Storage<T>;
}

struct DefaultAllocator;
struct Dim<const SIZE: usize>;

impl<const SIZE: usize> Allocator<Dim<SIZE>> for DefaultAllocator {
    type Storage<T> = [T; SIZE];
}

struct Matrix<T, D, Storage>(Storage, PhantomData<(T, D)>);
type Vector<T, D> = Matrix<T, D, <DefaultAllocator as Allocator<D>>::Storage<T>>;

struct Point<T, D>
where
    DefaultAllocator: Allocator<D>,
{
    coords: Vector<T, D>,
}

impl<T, D> From<Vector<T, D>> for Point<T, D>
where
    DefaultAllocator: Allocator<D>,
{
    fn from(coords: Vector<T, D>) -> Self {
        Self { coords }
    }
}

fn borrowed<const SIZE: usize>(coords: Vector<&u32, Dim<SIZE>>) -> Point<&u32, Dim<SIZE>> {
    coords.into()
}

trait Source {
    type Element;
}

struct TwoLanes;

impl Source for TwoLanes {
    type Element = u32;
}

trait Score<Input> {
    fn score(input: Input) -> u32;
}

impl<T: Source, D> Score<([Vector<T::Element, D>; 2], &u32)> for Vector<T, D>
where
    DefaultAllocator: Allocator<D>,
{
    fn score((_, tag): ([Vector<T::Element, D>; 2], &u32)) -> u32 {
        *tag
    }
}

fn score<T: Source, const SIZE: usize>(
    items: [Vector<T::Element, Dim<SIZE>>; 2],
    tag: &u32,
) -> u32 {
    Vector::<T, Dim<SIZE>>::score((items, tag))
}

fn main() {
    let a = 11;
    let b = 31;
    let point = borrowed(Matrix([&a, &b], PhantomData));
    println!("{}", point.coords.0[0] + point.coords.0[1]);

    let first = Matrix([1u32, 2], PhantomData);
    let second = Matrix([3u32, 4], PhantomData);
    println!("{}", score::<TwoLanes, 2>([first, second], &7));
}
