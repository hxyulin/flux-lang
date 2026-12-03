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

fn main() {
    println!("{}", read(Box::new(Source(47))));
}
