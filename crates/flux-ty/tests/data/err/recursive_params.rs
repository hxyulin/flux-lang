// A parameter that fields only pass on to the type itself is not used.

struct List<T> {
    next: Option<Box<List<T>>>,
}

struct Callback<T> {
    f: fn() -> Callback<T>,
}

struct A<T> {
    b: Option<Box<B<T>>>,
}

struct B<T> {
    a: Option<Box<A<T>>>,
}

struct Used<T> {
    value: T,
    next: Option<Box<Used<T>>>,
}

fn main() {}
