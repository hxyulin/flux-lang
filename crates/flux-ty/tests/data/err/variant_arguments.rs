// Generic arguments belong to an enum or to its variant, not to both.

enum E<T> {
    Tuple(T),
    Record { x: T },
    Unit,
}

type Alias = E<u8>;

impl<T> E<T> {
    fn own(x: T) -> Self {
        Self::Tuple::<T>(x)
    }
}

fn paths() {
    E::<u8>::Tuple(1);
    E::Tuple::<u8>(1);
    E::<u8>::Tuple::<>(1);
    E::<u8>::Tuple::<u8>(1);
    E::<u8>::Record::<u16> { x: 1 };
    E::<u8>::Unit::<u8>;
    Alias::Tuple::<u8>(1);
    match E::Tuple(1) {
        E::<u8>::Tuple::<u8>(_) => {}
        _ => {}
    }
}

// More arguments than the last variant has fields.
enum Last {
    Only(i32),
}

fn surplus() {
    Last::Only(1, 2);
    Last::Only(1, 2, 3);
}
