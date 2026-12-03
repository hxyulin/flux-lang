struct Item<'a>(&'a str);

fn read(value: &mut Item<'_>) -> usize {
    value.0.len()
}

type Callback = Box<dyn for<'a> FnOnce(&mut Item<'a>) -> usize>;

fn make() -> Callback {
    Box::new(&read)
}

fn main() {
    let text = String::from("local");
    println!("{}", make()(&mut Item(&text)));
    let mut callback: Box<dyn for<'a> FnMut(&mut Item<'a>) -> _> =
        Box::new(|item| item.0.len() + 1);
    println!("{}", callback(&mut Item(&text)));
}
