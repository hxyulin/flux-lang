// An `impl` block's lifetimes may be bound only by what its bounds say an
// associated type is, however the type parameter names it.

trait Get {
    type Out;
    fn get(&self) -> Self::Out;
}
struct Wrap<F>(F);
impl<'a, F: Fn() -> &'a String> Get for Wrap<F> {
    type Out = &'a String;
    fn get(&self) -> &'a String {
        (self.0)()
    }
}
fn a1<'x>(f: &(dyn Fn() -> &'x String + 'x)) -> &'static String {
    Wrap(f).get()
}
fn a2<'x>(f: Box<dyn Fn() -> &'x String + 'x>) -> &'static String {
    Wrap(f).get()
}
fn a3<'x>(f: fn() -> &'x String) -> &'static String {
    Wrap(f).get()
}
fn a4<'x>(f: &'x String) -> &'static String {
    Wrap(move || f).get()
}
fn a5<'x>(f: &&(dyn Fn() -> &'x String + 'x)) -> &'static String {
    Wrap(f).get()
}
fn a6<'x, F: Fn() -> &'x String>(f: F) -> &'static String {
    Wrap(f).get()
}
fn a7<'x, F: Fn() -> &'x String>(f: &F) -> &'static String {
    Wrap(f).get()
}
fn a8<'x>(f: std::rc::Rc<dyn Fn() -> &'x String + 'x>) -> &'static String {
    Wrap(&*f).get()
}
trait Id {
    type T;
}
impl<A> Id for A {
    type T = A;
}
struct Pair<F, B>(F, B);
impl<'a, B: Id, F: Fn() -> (&'a String, B::T)> Get for Pair<F, B> {
    type Out = &'a String;
    fn get(&self) -> &'a String {
        (self.0)().0
    }
}
fn p4<'x>(f: &'x String) -> &'static String {
    Pair(move || (f, f), f).get()
}
fn p5<'x>(f: &'x String) -> &'static String {
    Pair(move || (f, 1), 1).get()
}
struct Base<'a>(&'a String);
struct Nest<F>(F);
impl<'a> Get for Base<'a> {
    type Out = &'a String;
    fn get(&self) -> &'a String {
        self.0
    }
}
impl<'a, F: Get<Out = &'a String>> Get for Nest<F> {
    type Out = &'a String;
    fn get(&self) -> &'a String {
        self.0.get()
    }
}
fn deep<'x>(s: &'x String) -> &'static String {
    let f = Base(s);
    Nest(Nest(Nest(Nest(Nest(Nest(Nest(Nest(Nest(Nest(Nest(
        Nest(Nest(Nest(Nest(Nest(Nest(Nest(Nest(Nest(f))))))))),
    )))))))))))
    .get()
}
fn main() {}
