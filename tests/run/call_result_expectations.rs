// What a call's result is wanted as is only a hint for its arguments: one
// that makes a parameter ill-formed is dropped, and the result coerces.

use std::ops::Deref;

struct Pair<T> {
    value: T,
}

fn first<T>(values: &[T]) -> &T {
    &values[0]
}

fn head<T>(values: &Vec<T>) -> &T {
    &values[0]
}

fn value<T>(pair: &Pair<T>) -> &T {
    &pair.value
}

trait Marker {}

struct Marked<T: Marker>(T);

struct Outer(Inner);
struct Inner(u8);

impl Marker for Outer {}

impl Deref for Outer {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

fn marked<T: Marker>(marked: &Marked<T>) -> &T {
    &marked.0
}

struct Names(Vec<String>);

impl Names {
    fn pick<'a, T>(&self, values: &'a [T]) -> &'a T {
        &values[self.0.len() - 1]
    }
}

fn show(text: &str) {
    println!("{text}");
}

fn bytes(bytes: &[u8]) {
    println!("{bytes:?}");
}

/// A bound of `Flatten` is about an associated type of its parameter.
struct Values<T> {
    values: std::iter::Map<std::iter::Flatten<std::vec::IntoIter<Vec<u8>>>, fn(u8) -> T>,
}

fn no_values<T>() -> Values<T> {
    Values { values: Vec::new().into_iter().flatten().map(|_| unreachable!()) }
}

fn main() {
    println!("{}", no_values::<u32>().values.count());
    let names = vec![String::from("abc")];
    show(first(&names));
    show(head(&names));
    show(value(&Pair { value: String::from("def") }));
    bytes(value(&Pair { value: [1, 2] }));
    let inner: &Inner = marked(&Marked(Outer(Inner(3))));
    println!("{}", inner.0);
    let names = Names(names);
    show(names.pick(&names.0));
    let boxed: Option<Box<dyn Fn(i32) -> i32>> = Some(Box::new(|x| x + 1));
    println!("{}", boxed.map_or(0, |f| f(1)));
    let shared: std::rc::Rc<[u8]> = std::rc::Rc::new([1, 2]);
    println!("{shared:?}");
}
