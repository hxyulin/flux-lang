struct View<'a, T>(&'a T);

impl<'a, T> View<'a, T> {
    fn from_borrow(value: &'a T) -> Self {
        View(value)
    }
}

fn view<'a>(value: &'a u32) -> View<'a, u32> {
    View::<'a>::from_borrow(value)
}

fn main() {
    let value = 17;
    println!("{}", *view(&value).0);
}
