use core::marker::PhantomData;

trait Marker: 'static {}
impl Marker for u8 {}

trait State {
    type Output: 'static;
}

struct Handle<'a, T>(PhantomData<&'a mut T>);

impl<T: 'static> State for Handle<'_, T> {
    type Output = T;
}

impl<A: State, B: State> State for (A, B) {
    type Output = (A::Output, B::Output);
}

struct Buffer<T>(T);

struct Set<K: Marker, C: 'static> {
    field: <(Handle<'static, K>, Handle<'static, Buffer<C>>) as State>::Output,
}

fn main() {
    let set = Set::<u8, u32> { field: (40, Buffer(2)) };
    println!("{}", u32::from(set.field.0) + set.field.1.0);
}
