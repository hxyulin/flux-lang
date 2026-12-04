// Types in the signatures of function pointers and callable objects: matched
// by `impl` headers, and inferred where written `_`.

struct Call<F>(F);

impl<T> Call<fn(T) -> T> {
    fn pointer(f: fn(T) -> T) -> Self {
        Call(f)
    }
    fn call(&self, x: T) -> T {
        (self.0)(x)
    }
}

impl<T> Call<Box<dyn Fn(T) -> T>> {
    fn boxed(f: Box<dyn Fn(T) -> T>) -> Self {
        Call(f)
    }
    fn run(&self, x: T) -> T {
        (self.0)(x)
    }
}

fn increment(x: u8) -> u8 {
    x + 1
}

fn by_ref(f: &dyn Fn(u8) -> u8) -> u8 {
    f(1)
}

fn by_value(f: Box<dyn Fn(u8) -> u8>) -> u8 {
    f(2)
}

fn nested(f: &dyn Fn(u8) -> u8, (g, x): (Box<dyn Fn(&u8) -> u8>, &u16)) -> u8 {
    f(1) + g(&2) + *x as u8
}

fn main() {
    println!("{}", Call::<fn(u8) -> u8>::pointer(increment).call(3));
    println!("{}", Call::<Box<dyn Fn(i32) -> i32>>::boxed(Box::new(|x| x * 2)).run(4));

    let f: fn(&dyn Fn(_) -> _) -> u8 = by_ref;
    println!("{}", f(&increment));
    let f: fn(Box<dyn Fn(_) -> _>) -> u8 = by_value;
    println!("{}", f(Box::new(increment)));
    let f: Box<dyn Fn(Box<dyn Fn(_) -> _>) -> u8> = Box::new(by_value);
    println!("{}", f(Box::new(increment)));
    let f: fn(&dyn Fn(_) -> _, (Box<dyn Fn(&u8) -> _>, &u16)) -> u8 = nested;
    println!("{}", f(&increment, (Box::new(|x| *x), &7)));
}
