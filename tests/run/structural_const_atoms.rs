use core::marker::PhantomData;
use core::num::NonZeroU64;
use core::sync::atomic::{AtomicUsize, Ordering};

#[derive(PartialEq)]
struct Atom<T>(NonZeroU64, PhantomData<T>);

impl<T> Drop for Atom<T> {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::Relaxed);
    }
}

static DROPS: AtomicUsize = AtomicUsize::new(0);
const ATOM: Atom<u32> = Atom(NonZeroU64::new(17).unwrap(), PhantomData);

fn classify(value: Atom<u32>) -> bool {
    matches!(value, ATOM)
}

struct NoEquality;
const MARKER: PhantomData<NoEquality> = PhantomData;

fn main() {
    assert!(classify(Atom(NonZeroU64::new(17).unwrap(), PhantomData)));
    assert!(!classify(Atom(NonZeroU64::new(18).unwrap(), PhantomData)));
    assert!(matches!(PhantomData::<NoEquality>, MARKER));
    println!("{}", DROPS.load(Ordering::Relaxed));
}
