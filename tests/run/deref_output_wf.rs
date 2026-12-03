use std::ops::Deref;

struct Wrapper<T>(T);

struct Cache<A, S>(A, S);

impl<A, S> Cache<A, S>
where
    A: Deref<Target = Wrapper<S>>,
{
    fn source(&self) -> &A::Target {
        &self.0
    }
}

fn get<'a, S, A: Deref<Target = Wrapper<S>>>(value: &'a A) -> &'a A::Target {
    value
}

fn main() {
    let value = String::from("47");
    let wrapper = Box::new(Wrapper(&value));
    println!("{}", get(&wrapper).0);
    println!("{}", Cache(wrapper, &value).source().0);
}
