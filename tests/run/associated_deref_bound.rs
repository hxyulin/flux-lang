use std::marker::PhantomData;
use std::ops::Deref;

trait Access<T> {
    type Guard: Deref<Target = T>;
    fn load(&self) -> Self::Guard;
}

struct Mapper<A, T, F>(A, F, PhantomData<T>);
struct Mapped<G, F, T, R>(G, F, PhantomData<fn(&T) -> &R>);

impl<G: Deref<Target = T>, F: Fn(&T) -> &R, T, R> Deref for Mapped<G, F, T, R> {
    type Target = R;
    fn deref(&self) -> &R {
        (self.1)(&self.0)
    }
}

impl<A: Access<T>, F: Fn(&T) -> &R + Clone, T, R> Access<R> for Mapper<A, T, F> {
    type Guard = Mapped<A::Guard, F, T, R>;
    fn load(&self) -> Self::Guard {
        Mapped(self.0.load(), self.1.clone(), PhantomData)
    }
}

struct Constant;
impl Access<(u32, u32)> for Constant {
    type Guard = Box<(u32, u32)>;
    fn load(&self) -> Self::Guard {
        Box::new((7, 47))
    }
}
fn second(x: &(u32, u32)) -> &u32 {
    &x.1
}
fn main() {
    let mapper = Mapper(Constant, second, PhantomData);
    println!("{}", *mapper.load());
}
