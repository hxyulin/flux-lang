use std::marker::PhantomData;
use std::mem::size_of;

struct Metadata<T>(PhantomData<T>);
impl<T> Metadata<T> {
    const WIDTH: usize = size_of::<T>();
}

struct Table {
    callback: fn() -> usize,
    width: usize,
}

trait Schedule: 'static {}
impl Schedule for () {}

fn callback<T: 'static>() -> usize {
    size_of::<T>()
}

fn table<T: 'static, S: Schedule>() -> &'static Table {
    &Table {
        callback: callback::<(T, S)>,
        width: Metadata::<T>::WIDTH,
    }
}

fn main() {
    for table in [table::<u16, ()>(), table::<[u64; 7], ()>()] {
        println!("{} {}", (table.callback)(), table.width);
    }
}
