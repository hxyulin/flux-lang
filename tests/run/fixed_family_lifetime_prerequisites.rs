trait Policy<T, E> {
    type Captures<'env: 'call, 'call>;
}

struct NoCaptures;

impl<T, E> Policy<T, E> for NoCaptures {
    type Captures<'env: 'call, 'call> = ();
}

struct Request<'env>(&'env u32);

impl<'env> Request<'env> {
    fn resolve<'call, T, E, P>(self, value: T) -> T
    where
        'env: 'call,
        P: Policy<T, E, Captures<'env, 'call> = ()>,
    {
        self.resolve_with::<T, E, P, _>(value, || ())
    }

    fn resolve_with<'call, T, E, P, F>(self, value: T, capture: F) -> T
    where
        'env: 'call,
        P: Policy<T, E>,
        F: FnOnce() -> P::Captures<'env, 'call>,
    {
        assert_eq!(*self.0, 40);
        capture();
        value
    }
}

trait Source {
    type Value<'a>: 'a;

    fn get(input: &u32) -> Self::Value<'_>;
}

struct Borrowed;

impl Source for Borrowed {
    type Value<'a> = &'a u32;

    fn get(input: &u32) -> Self::Value<'_> {
        input
    }
}

struct Wrapped<S>(S);

impl<S: Source> Source for Wrapped<S> {
    type Value<'a> = S::Value<'a> where S::Value<'a>: 'a;

    fn get(input: &u32) -> Self::Value<'_> {
        S::get(input)
    }
}

fn main() {
    let value = 40;
    let borrowed = Wrapped::<Borrowed>::get(&value);
    let result = Request(borrowed).resolve::<_, (), NoCaptures>(*borrowed + 2);
    println!("{result}");
}
