use std::cell::UnsafeCell;

const VALUE: u32 = {
    let mut cell = UnsafeCell::new(40);
    let value = cell.get_mut();
    *value += 2;
    cell.into_inner()
};

fn main() {
    println!("{VALUE}");
}
