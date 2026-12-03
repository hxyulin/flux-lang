use std::ops::{Deref, DerefMut};

struct Number(u32);

impl Deref for Number {
    type Target = u32;

    fn deref(&self) -> &u32 {
        &self.0
    }
}

impl DerefMut for Number {
    fn deref_mut(&mut self) -> &mut u32 {
        &mut self.0
    }
}

struct Guard<T: ?Sized>(Box<dyn Deref<Target = T>>);

impl<T: ?Sized> Deref for Guard<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

fn main() {
    let guard = Guard::<u32>(Box::new(Number(31)));
    println!("{}", *guard);

    let mut boxed: Box<dyn DerefMut<Target = u32>> = Box::new(Number(37));
    let value: &mut u32 = &mut boxed;
    *value += 5;
    let value: &u32 = &boxed;
    println!("{value}");
}
