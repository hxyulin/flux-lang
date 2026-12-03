trait Parameter {
    fn value() -> u32;
}

impl Parameter for u32 {
    fn value() -> u32 {
        21
    }
}

trait Input {
    fn value() -> u32;
}

impl Input for bool {
    fn value() -> u32 {
        1
    }
}

struct WithInput;

trait System<M> {
    fn call(&mut self) -> u32;
}

impl<P: Parameter, Q: Parameter, F> System<fn(P, Q)> for F
where
    for<'a> &'a mut F: FnMut(P, Q) -> u32,
{
    fn call(&mut self) -> u32 {
        P::value() + Q::value()
    }
}

impl<I: Input, P: Parameter, F> System<(WithInput, fn(I, P))> for F
where
    for<'a> &'a mut F: FnMut(I, P) -> u32,
{
    fn call(&mut self) -> u32 {
        I::value() + P::value()
    }
}

fn run<M>(mut system: impl System<M>) -> u32 {
    system.call()
}

fn main() {
    println!("{}", run(|input: bool, p: u32| if input { p } else { 0 }));
    println!("{}", run(|p: u32, q: u32| p + q));
}
