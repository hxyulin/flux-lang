trait Mark: Copy + 'static {}

impl Mark for u32 {}

trait Read<T: Mark> {
    fn read(&self) -> T;
}

trait Allocate<'a>: Sized + Clone {
    type Slot<T: Mark>: Read<T> + 'a;

    fn allocate<T: Mark>(&self, value: T) -> Self::Slot<T>;
}

#[derive(Clone)]
struct Allocator<'a>(&'a u32);

struct Slot<'a, T>(&'a u32, T);

impl<T: Mark> Read<T> for Slot<'_, T> {
    fn read(&self) -> T {
        assert_ne!(*self.0, 0);
        self.1
    }
}

impl<'a> Allocate<'a> for Allocator<'a> {
    type Slot<T: Mark> = Slot<'a, T>;

    fn allocate<T: Mark>(&self, value: T) -> Self::Slot<T> {
        Slot(self.0, value)
    }
}

fn read_allocated<'a, A: Allocate<'a>>(allocator: &A) -> u32 {
    allocator.allocate(17u32).read()
}

fn main() {
    let enabled = 1;
    println!("{}", read_allocated(&Allocator(&enabled)));
}
