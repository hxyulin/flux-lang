// What an `impl Trait` hides may keep only the lifetimes it captures, even
// where a `+ 'a` bound holds, and its associated types are what the
// bounds say with the lifetimes the function's own bounds give them.

use std::cell::Cell;
trait Swap {}
impl<'a, 'b> Swap for &'a Cell<&'b u32> {}
impl<'a> Swap for &'a u32 {}
impl<T: Swap> Swap for (T,) {}
impl<T: Swap> Swap for Vec<T> {}
impl<'a, 'b> Swap for (&'a u32, &'b u32) {}
fn a3<'a, 'b: 'a>(y: &'b u32, _x: &'a u32) -> impl Swap + 'a + use<'a> {
    y
}
fn a4<'a, 'b: 'a>(y: &'a Cell<&'b u32>) -> impl Swap + 'a {
    y
}
fn a5<'a, 'b: 'a>(y: &'a Cell<&'b u32>) -> impl Swap + 'a + use<'a, 'b> {
    y
}
fn a6<'a, 'b>(y: &'a u32, x: &'b u32) -> impl Swap + 'a + use<'a> {
    let _ = x;
    y
}
fn a8(x: &u32) -> impl Swap + '_ {
    x
}
fn a9(x: &u32, y: &u32) -> impl Swap + use<> {
    let _ = (x, y);
    &3u32
}
fn b1<'a>(x: &'a u32, y: &u32) -> impl Swap + 'a {
    let _ = y;
    (vec![x],)
}
fn b2<'a, 'b: 'a>(x: &'a u32, y: &'b u32) -> impl Swap + 'a + use<'a, 'b> {
    (x, y)
}
fn b3<'a, 'b: 'a>(x: &'a u32, y: &'b u32) -> impl Swap + 'a + use<'a> {
    (x, y)
}
fn b4<'a, 'b: 'a>(x: &'a u32, y: &'b Cell<&'a u32>) -> impl Swap + 'a + use<'a> {
    let _ = x;
    y
}
fn b5<'a, 'b, 'c: 'a + 'b>(x: &'a u32, y: &'b u32, z: &'c u32) -> impl Swap + 'a + use<'a, 'b> {
    let _ = (x, y);
    z
}
fn b6<'a, 'b>(x: &'a u32, y: &'b u32) -> impl Swap + 'a + 'b {
    let _ = y;
    &4u32
}
fn b7<'a>(x: &'a u32) -> impl Iterator<Item = u32> + 'a {
    (0..3).map(move |i| i + *x)
}
fn b8<'a>(x: &'a [u32], y: &'a u32) -> impl Iterator<Item = &'a u32> + 'a {
    x.iter().filter(move |i| **i > *y)
}
fn b9<'a, 'b: 'a>(x: &'a [&'b u32]) -> impl Iterator<Item = &'b u32> + 'a {
    x.iter().copied()
}
fn c1<'a, T: Iterator<Item = &'a u32> + 'a>(
    x: T,
    y: &'a u32,
) -> impl Iterator<Item = &'a u32> + 'a {
    x.chain(std::iter::once(y))
}
fn c2<'a, T: 'static>(x: &'a T) -> impl Fn() -> &'a T + 'a {
    move || x
}
fn c3<'a>(x: &'a Vec<String>) -> impl Iterator<Item = impl AsRef<str> + 'a> + 'a {
    x.iter()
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
    fn a2<'a, 'b, T: Tr<A = &'b u32>>(x: &'b u32, _t: &T) -> impl Iterator<Item = T::A> {
        once(x)
    }
    fn a4<'a, 'b, T: Tr<A = &'b u32>>(
        x: &'a u32,
        y: &'b u32,
        _t: &T,
    ) -> impl Iterator<Item = (&'a u32, T::A)> {
        once((x, y))
    }
    fn a5<'a, 'b, T: Tr<A = &'b u32>>(
        x: &'a u32,
        y: &'b u32,
        _t: &T,
    ) -> impl Fn() -> (&'a u32, T::A) {
        move || (x, y)
    }
    fn a8<'a, 'b, T: Tr>(x: T::A) -> impl Iterator<Item = T::A> {
        once(x)
    }
    fn a9<'a, 'b, T: Tr>(y: &'a u32, x: T::A) -> impl Iterator<Item = (&'a u32, T::A)> {
        once((y, x))
    }
    fn b2<'a, 'b, T: Tr2<&'a u32, A = &'b u32>>(
        x: &'b u32,
        _t: &T,
    ) -> impl Iterator<Item = <T as Tr2<&'a u32>>::A> {
        once(x)
    }
    fn b3<'a, 'b, T: Tr2<&'a u32>>(x: T::A, _t: &'a T) -> impl Iterator<Item = T::A> {
        once(x)
    }
    fn b4<'a, T: Iterator<Item = &'a u32>>(x: T) -> impl Iterator<Item = T::Item> {
        x
    }
    fn b6<'a, T: IntoIterator<Item = &'a u32>>(x: T) -> impl Iterator<Item = Option<T::Item>> {
        x.into_iter().map(Some)
    }
    fn b9<'a, 'b, T: Tr<A = &'b u32, B = &'a u32>>(
        x: &'a u32,
        y: &'b u32,
        _t: &T,
    ) -> impl Iterator<Item = Result<T::A, T::B>> {
        let _ = y;
        once(Err(x))
    }
    fn c1<T: IntoIterator>(x: T) -> impl Iterator<Item = (usize, T::Item)> {
        x.into_iter().enumerate()
    }
    fn c2<'a, T: 'a>(x: &'a Vec<T>) -> impl Iterator<Item = <&'a Vec<T> as IntoIterator>::Item> {
        x.iter()
    }
}
fn main() {}
