trait Parent {
    fn read(self, n: i32) -> i32;
}
trait Child: Parent {}
struct Callable<F>(F);
impl<F: Fn(i32) -> i32> Parent for Callable<F> {
    fn read(self, n: i32) -> i32 { (self.0)(n) }
}
impl<F: Fn(i32) -> i32> Child for Callable<F> {}
struct Borrowed<F>(F);
impl<F> Parent for Borrowed<F> {
    fn read(self, n: i32) -> i32 { n + 1 }
}
// This higher-ranked bound is unrelated to proving Parent.
impl<F: Fn(&i32) -> i32> Child for Borrowed<F> {}
fn read<T: Child>(x: T, n: i32) -> i32 { x.read(n) }
fn borrow(n: &i32) -> i32 { *n + 2 }

trait Ops<Rhs = Self, Output = Self>: std::ops::Add<Rhs, Output = Output> {}
trait Number: Sized + Ops {}
trait Integral: Number {}

struct Range<T>(Option<T>);

impl<T: std::ops::Add<T, Output = T>> Iterator for Range<T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.0.take()
    }
}

impl<T: Integral> DoubleEndedIterator for Range<T> {
    fn next_back(&mut self) -> Option<T> {
        self.0.take()
    }
}

impl Ops for u32 {}
impl Number for u32 {}
impl Integral for u32 {}

fn main() {
    let offset = 7;
    println!("{}", read(Callable(|n| n + offset), 35));
    println!("{}", read(Borrowed(borrow), 41));
    println!("{}", Range(Some(13u32)).next_back().unwrap());
}
