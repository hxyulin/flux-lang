// A field's type can be an associated type whose `impl` has bounds on types
// that other bounds introduce: those are what decides the block, and the
// size of the field.

use std::marker::PhantomData;

struct Zero;
struct One;
struct End;
struct Bits<U, B>(PhantomData<(U, B)>);

trait Bit<I> {
    type Output;
}
impl<U, B> Bit<Zero> for Bits<U, B> {
    type Output = B;
}
impl<U: Bit<Zero>, B> Bit<One> for Bits<U, B> {
    type Output = U::Output;
}

trait Size {
    type Array<T>;
}
impl Size for Bits<End, One> {
    type Array<T> = [T; 1];
}
impl Size for Bits<Bits<End, One>, Zero> {
    type Array<T> = [T; 2];
}

// As `typenum` picks the next step of a division by the bit it looks at.
trait Step<I> {
    type Size;
}
impl<N: Bit<I>, I> Step<I> for (N,)
where
    Bits<End, N::Output>: Size,
{
    type Size = Bits<End, N::Output>;
}

#[repr(transparent)]
struct Array<T, N: Size>(N::Array<T>);

struct Nonce<N: Size> {
    counter: u128,
    start: Array<u128, N>,
}

trait Flavor {
    type Nonce;
    fn nonce(start: u128) -> Self::Nonce;
    fn next(nonce: &mut Self::Nonce) -> u128;
}

struct Counter<N, I>(PhantomData<(N, I)>);

impl<N, I> Flavor for Counter<N, I>
where
    (N,): Step<I, Size = Bits<End, One>>,
{
    type Nonce = Nonce<<(N,) as Step<I>>::Size>;

    fn nonce(start: u128) -> Self::Nonce {
        Nonce { counter: 0, start: Array([start]) }
    }

    fn next(nonce: &mut Self::Nonce) -> u128 {
        nonce.counter += 1;
        nonce.start.0[0] + nonce.counter
    }
}

struct Core<F: Flavor> {
    key: [u8; 16],
    nonce: F::Nonce,
    tail: u64,
}

fn core<F: Flavor>(start: u128) -> Core<F> {
    Core { key: [3; 16], nonce: F::nonce(start), tail: 0x55 }
}

union Either<N: Size> {
    array: std::mem::ManuallyDrop<Array<u32, N>>,
    byte: u8,
}

fn main() {
    type Two = Bits<Bits<End, One>, Zero>;
    type Ctr = Counter<Two, One>;
    let mut c = core::<Ctr>(0x0909_0909_0909_0909_0909_0909_0909_0909);
    for _ in 0..3 {
        println!("{:x}", Ctr::next(&mut c.nonce));
    }
    println!("{:?} {:x}", c.key, c.tail);
    println!("{} {}", size_of::<<Ctr as Flavor>::Nonce>(), size_of::<Core<Ctr>>());
    println!("{} {}", size_of::<Nonce<Two>>(), size_of::<Either<Two>>());
}
