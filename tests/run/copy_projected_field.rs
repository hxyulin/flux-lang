use std::marker::PhantomData;

trait Referential<'a> {
    type Ref;
}

struct Shared;
struct Mutable;
struct Address<M, T: ?Sized>(PhantomData<(M, *const T)>);

impl<'a, T: ?Sized + 'a> Referential<'a> for Address<Shared, T> {
    type Ref = &'a T;
}
impl<'a, T: ?Sized + 'a> Referential<'a> for Address<Mutable, T> {
    type Ref = &'a mut T;
}

struct View<'a, M, T: ?Sized + 'a>(<Address<M, T> as Referential<'a>>::Ref)
where
    Address<M, T>: Referential<'a>;

impl<'a, T: ?Sized + 'a> Copy for View<'a, Shared, T> {}
impl<'a, T: ?Sized + 'a> Clone for View<'a, Shared, T> {
    fn clone(&self) -> Self {
        *self
    }
}

fn main() {
    let words = [7, 17, 23];
    let view: View<'_, Shared, [u32]> = View(&words[..]);
    let copied = view;
    println!("{} {}", view.0[0], copied.0[2]);
}
