// A variant named through a type alias infers the alias's arguments, and
// the lifetimes in them.
use std::marker::PhantomData;

struct Bytes<'a, T: ?Sized>(&'a T);
struct Align<S, D: ?Sized>(S, PhantomData<D>);
struct Size<S, D: ?Sized>(S, PhantomData<D>);

enum Convert<A, S, V> {
    Align(A),
    Size(S),
    #[allow(dead_code)]
    Valid(V),
}

type Cast<S, D> = Convert<Align<S, D>, Size<S, D>, std::convert::Infallible>;
type Tagged<'t, S> = Convert<&'t str, S, ()>;

impl<'a> Bytes<'a, [u8]> {
    fn first<U>(self, skip: usize) -> Result<Bytes<'a, u8>, Cast<Self, U>> {
        match skip {
            0 => Ok(Bytes(&self.0[0])),
            1 => Err(Cast::Align(Align(self, PhantomData))),
            _ => Err(Cast::Size(Size(self, PhantomData))),
        }
    }
}

fn tagged<'t, 's>(tag: &'t str, value: &'s str, left: bool) -> Tagged<'t, Bytes<'s, str>> {
    if left { Tagged::Align(tag) } else { Tagged::Size(Bytes(value)) }
}

fn main() {
    let bytes = [7u8, 8];
    for skip in 0..3 {
        match Bytes(&bytes[..]).first::<u16>(skip) {
            Ok(byte) => println!("ok {}", byte.0),
            Err(Convert::Align(Align(b, _))) => println!("align {}", b.0.len()),
            Err(Convert::Size(Size(b, _))) => println!("size {}", b.0.len()),
            Err(Convert::Valid(never)) => match never {},
        }
    }
    for left in [true, false] {
        match tagged("tag", "value", left) {
            Convert::Align(tag) => println!("{tag}"),
            Convert::Size(Bytes(value)) => println!("{value}"),
            Convert::Valid(()) => {}
        }
    }
}
