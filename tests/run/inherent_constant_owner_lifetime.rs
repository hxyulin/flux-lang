struct Widget<'a, 'b, T>(&'a T, &'b T);

impl<'a: 'b, 'b, T: 'static> Widget<'a, 'b, T> {
    const VALUE: fn() -> u32 = || 42;
}

fn value<'a: 'b, 'b, T: 'static>(_left: &'a T, _right: &'b T) -> &'static fn() -> u32 {
    &<Widget<'a, 'b, T>>::VALUE
}

fn main() {
    let left = String::from("left");
    let right = String::from("right");
    let result = value(&left, &right)();
    assert_eq!(result, 42);
    println!("{result}");
}
