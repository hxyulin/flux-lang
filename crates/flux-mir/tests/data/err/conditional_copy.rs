// `W<B>` is not `Copy`: the bound fixes `Out` to another type.

trait Src {
    type Out;
}

#[derive(Clone)]
struct B;

impl Src for B {
    type Out = u16;
}

impl Copy for B {}

struct W<T>(T);

impl<T: Clone> Clone for W<T> {
    fn clone(&self) -> Self {
        W(self.0.clone())
    }
}

impl<T: Src<Out = u8> + Copy> Copy for W<T> {}

fn copy(w: W<B>) -> (W<B>, W<B>) {
    (w, w)
}

fn main() {}
