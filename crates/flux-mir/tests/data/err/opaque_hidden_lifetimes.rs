// What an `impl Trait` hides may keep only the lifetimes it captures, even
// where a `+ 'a` bound holds (E0700), and its associated types are what the
// bounds say with the lifetimes the function's own bounds give them.

use std::cell::Cell;
trait Swap {}
impl<'a, 'b> Swap for &'a Cell<&'b u32> {}
impl<'a> Swap for &'a u32 {}
impl<T: Swap> Swap for (T,) {}
impl<T: Swap> Swap for Vec<T> {}
impl<'a, 'b> Swap for (&'a u32, &'b u32) {}
fn a1<'a, 'b: 'a>(y: &'a Cell<&'b u32>) -> impl Swap + 'a + use<'a> {
    y
}
fn a2<'a, 'b: 'a>(y: &'a Cell<&'b u32>) -> impl Swap + use<'a> {
    y
}
fn a7<'a, 'b>(y: &'a u32, x: &'b u32) -> impl Swap + 'a + use<'a> {
    let _ = y;
    x
}
struct W<'a>(&'a str);
impl<'a> W<'a> {
    fn it(&self) -> impl Iterator<Item = char> + '_ {
        self.0.chars()
    }
    fn i2<'s>(&'s self) -> impl Iterator<Item = char> + 's {
        self.0.chars().filter(|c| self.0.contains(*c))
    }
    fn i3(&self) -> impl Iterator<Item = char> + 'a {
        self.0.chars()
    }
    fn i4(&self) -> impl Iterator<Item = char> + use<'a> {
        self.0.chars()
    }
    fn i5(&self) -> impl Iterator<Item = char> + 'a + use<'a> {
        self.0.chars()
    }
}
mod outputs {
    use std::iter::once;
    trait Tr {
        type A;
        type B;
    }
    trait Tr2<X> {
        type A;
    }
    fn a1<'a, 'b, T: Tr<A = &'b u32>>(x: &'a u32, _t: &T) -> impl Iterator<Item = T::A> {
        once(x)
    }
    fn a3<'a, 'b, T: Tr<A = &'b u32>>(x: &'a u32, _t: &T) -> impl Iterator<Item = (&'a u32, T::A)> {
        once((x, x))
    }
    fn a6<'a, 'b, T: Tr<A = &'b u32>>(
        x: &'a u32,
        y: &'b u32,
        _t: &T,
    ) -> impl Fn() -> (&'a u32, T::A) {
        let _ = y;
        move || (x, x)
    }
    fn a7<'a, 'b, T: Tr<A = &'b u32>>(x: &'a u32, _t: &T) -> impl Fn() -> T::A {
        move || x
    }
    fn b1<'a, 'b, T: Tr2<&'a u32, A = &'b u32>>(
        x: &'a u32,
        _t: &T,
    ) -> impl Iterator<Item = <T as Tr2<&'a u32>>::A> {
        once(x)
    }
    fn b5<'a, T: Iterator<Item = &'a u32>>(x: T, y: &u32) -> impl Iterator<Item = T::Item> {
        let _ = x;
        once(y)
    }
    fn b7<'a, T: IntoIterator<Item = &'a u32>>(
        x: T,
        y: &u32,
    ) -> impl Iterator<Item = Option<T::Item>> {
        x.into_iter().map(move |_| Some(y))
    }
    fn b8<'a, 'b, T: Tr<A = &'b u32, B = &'a u32>>(
        x: &'a u32,
        y: &'b u32,
        _t: &T,
    ) -> impl Iterator<Item = Result<T::A, T::B>> {
        let _ = y;
        once(Ok(x))
    }
    fn c3<'a, 'b, T: 'a>(
        x: &'a Vec<T>,
        y: &'b Vec<T>,
    ) -> impl Iterator<Item = <&'a Vec<T> as IntoIterator>::Item> {
        let _ = x;
        y.iter()
    }
}
fn main() {}
