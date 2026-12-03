use std::marker::PhantomData;

trait Read {
    fn read(value: u32) -> u32;
}

trait System {
    type Item<'w, 's>: Read;
}

struct Item<'w, 's>(PhantomData<(&'w (), &'s ())>);

impl Read for Item<'_, '_> {
    fn read(value: u32) -> u32 {
        value + 1
    }
}

impl System for () {
    type Item<'w, 's> = Item<'w, 's>;
}

fn invoke<T: System>() -> u32 {
    T::Item::read(41)
}

fn main() {
    println!("{}", invoke::<()>());
}
