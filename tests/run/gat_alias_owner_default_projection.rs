trait Kind {
    type Kind;
}

trait Type<T: Kind, C = <T as Kind>::Kind>: Kind {
    type Ref<'a>: 'a
    where
        Self: 'a;

    fn reference(&self) -> Self::Ref<'_>;
}

type Reference<'a, T> = <T as Type<T>>::Ref<'a>;

impl Kind for u32 {
    type Kind = u8;
}

impl Type<u32> for u32 {
    type Ref<'a> = &'a u32;

    fn reference(&self) -> Self::Ref<'_> {
        self
    }
}

struct Value<T: Type<T>>(T);

impl<T: Type<T>> Value<T> {
    fn borrow(&self) -> Reference<'_, T> {
        self.0.reference()
    }
}

fn main() {
    let value = Value(42u32);
    println!("{}", value.borrow());
}
