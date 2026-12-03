trait Vector<const N: usize> {}

impl<T, const N: usize> Vector<N> for [T; N] {}

struct Color<T>(T);
struct Pixel<T>(T);

trait Components {
    type Value;
}

impl<T> Components for Pixel<T> {
    type Value = T;
}

trait Translate<T> {
    fn translate(input: T) -> usize;
}

impl<C: Components, const N: usize> Translate<[C::Value; N]> for Color<C> {
    fn translate(_: [C::Value; N]) -> usize {
        N
    }
}

impl<S, V: Vector<N>, const N: usize> Translate<[Color<Pixel<S>>; N]> for Color<Pixel<V>> {
    fn translate(_: [Color<Pixel<S>>; N]) -> usize {
        N + 1
    }
}

fn main() {
    println!("{}", Color::<Pixel<u8>>::translate([13u8, 29]));
    let pixels = [Color(Pixel(13u8)), Color(Pixel(29))];
    println!("{}", Color::<Pixel<[u8; 2]>>::translate(pixels));
}
