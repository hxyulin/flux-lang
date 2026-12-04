use std::ops::Deref;

trait Access<T> {
    fn load(&self) -> T;
}

trait ObjectAccess<T> {
    fn load(&self) -> T;
}

impl<T, D, Target: Access<T> + ?Sized> Access<T> for D
where
    D: Deref<Target = Target>,
{
    fn load(&self) -> T {
        Access::load(self.deref())
    }
}

impl<T, A: Access<T>> ObjectAccess<T> for A {
    fn load(&self) -> T {
        Access::load(self)
    }
}

struct Source(u32);

impl ObjectAccess<u32> for Source {
    fn load(&self) -> u32 {
        self.0
    }
}

fn read<T, D: Deref>(source: D) -> T
where
    D::Target: ObjectAccess<T>,
{
    source.load()
}

struct Pair<T, U>(T, U);

static FIXED: Pair<i32, u8> = Pair(7, 9);

impl<T> Deref for Pair<T, T> {
    type Target = Pair<i32, u8>;

    fn deref(&self) -> &Pair<i32, u8> {
        &FIXED
    }
}

fn same<T: Default>() -> Pair<T, T> {
    Pair(T::default(), T::default())
}

fn show(pair: &Pair<i32, u8>) {
    println!("{} {}", pair.0, pair.1);
}

fn main() {
    println!("{}", read(Box::new(Source(47))));
    // `Pair<_, _>` of one unknown type is no `Pair<i32, u8>`, but
    // dereferences to one.
    let pair = same();
    show(&pair);
    let Pair(a, b): Pair<u64, u64> = pair;
    println!("{a} {b}");
}
