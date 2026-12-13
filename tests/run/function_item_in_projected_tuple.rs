trait Factory {
    type Callback: Fn(u32) -> u32;

    fn callback(self) -> Self::Callback;
}

struct Wrapped<F>(F);

impl<F: Fn(u32) -> u32> Factory for Wrapped<F> {
    type Callback = F;

    fn callback(self) -> F {
        self.0
    }
}

fn invoke<T, F>(factory: T) -> u32
where
    T: Factory<Callback = F>,
    F: Fn(u32) -> u32,
{
    let callbacks: Option<(T::Callback,)> = Some((factory.callback(),));
    match callbacks {
        Some((callback,)) => callback(6),
        None => 0,
    }
}

fn multiply(value: u32) -> u32 {
    value * 7
}

fn main() {
    println!("{}", invoke(Wrapped(multiply)));
}
