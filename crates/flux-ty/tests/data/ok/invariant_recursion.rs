// A parameter that a type passes only to itself is used all the same where
// that position is invariant.

use std::cell::Cell;

trait HasSize {
    type Size;
}

struct Projected<T>(Option<Box<<Projected<T> as HasSize>::Size>>);

impl<T> HasSize for Projected<T> {
    type Size = u8;
}

struct Pointer<T>(*mut Pointer<T>);

struct InCell<T>(Option<Box<Cell<Option<InCell<T>>>>>);

struct Unique<'a, T>(Option<&'a mut Unique<'a, T>>);

struct Object<T>(Option<Box<dyn Iterator<Item = Object<T>>>>);

struct Through<T>(Option<Box<Wrap<Through<T>>>>);

struct Wrap<T>(*mut T);

fn main() {
    let _ = Projected::<u32>(Some(Box::new(1)));
    let _ = Pointer::<u32>(std::ptr::null_mut());
    let _ = InCell::<u32>(None);
    let _ = Unique::<u32>(None);
    let _ = Object::<u32>(None);
    let _ = Through::<u32>(None);
}
