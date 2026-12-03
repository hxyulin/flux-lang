use std::borrow::Borrow;

trait Array {
    type Item;

    fn items(&self) -> &[Self::Item];
}

impl<T, const N: usize> Array for [T; N] {
    type Item = T;

    fn items(&self) -> &[T] {
        self
    }
}

struct Inline<A>(A);

impl<A: Array> Borrow<[A::Item]> for Inline<A> {
    fn borrow(&self) -> &[A::Item] {
        self.0.items()
    }
}

fn first<'a>(inline: &Inline<[&'a str; 2]>) -> &'a str {
    <Inline<[&'a str; 2]> as Borrow<[&'a str]>>::borrow(inline)[0]
}

struct ArrayAndItem<A, T>(A, T);

trait Checked {
    type Item;

    fn item(self) -> Self::Item;
}

impl<A: Array> Checked for ArrayAndItem<A, A::Item> {
    type Item = A::Item;

    fn item(self) -> Self::Item {
        self.1
    }
}

fn checked<T: Checked>(value: T) -> T::Item {
    value.item()
}

fn paired(value: &str) -> &str {
    checked(ArrayAndItem([value; 2], value))
}

type ArrayItem<T> = <[T; 2] as Array>::Item;

trait Take<T> {
    fn take(value: T) -> T;
}

impl<T> Take<ArrayItem<T>> for Inline<T> {
    fn take(value: ArrayItem<T>) -> ArrayItem<T> {
        value
    }
}

fn main() {
    let value = String::from("nested projection");
    println!("{}", first(&Inline([value.as_str(); 2])));
    assert_eq!(paired(&value), value.as_str());
    assert_eq!(Inline::<u32>::take(42), 42);
}
