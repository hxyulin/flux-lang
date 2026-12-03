use std::{marker::PhantomData, mem::MaybeUninit};

trait Field<Key> {
    type Ty: ?Sized;
}

trait Layout {}
impl Layout for u32 {}

struct Record;

const _: () = {
    struct Key;
    impl Field<Key> for Record {
        type Ty = u32;
    }

    struct Storage(MaybeUninit<<Record as Field<Key>>::Ty>)
    where
        <Record as Field<Key>>::Ty: Layout;

    fn make() -> Storage {
        Storage(MaybeUninit::new(42))
    }

    impl Record {
        fn value() -> u32 {
            // SAFETY: make initializes the field.
            unsafe { make().0.assume_init() }
        }
    }
};

trait Param {
    type State: 'static;
    fn make() -> Self::State;
}

struct Query<'w, 's, D>(PhantomData<(&'w (), &'s (), D)>);
struct State<D>(PhantomData<D>, u8);

impl<D: 'static> Param for Query<'_, '_, D> {
    type State = State<D>;

    fn make() -> Self::State {
        State(PhantomData, 6)
    }
}

impl<A: Param, B: Param> Param for (A, B) {
    type State = (A::State, B::State);

    fn make() -> Self::State {
        (A::make(), B::make())
    }
}

type Fields<'w, 's> = (Query<'w, 's, &'static u8>, Query<'w, 's, &'static u16>);

struct FetchState {
    fields: <Fields<'static, 'static> as Param>::State,
}

struct GenericRecord<T>(T);

impl<T> Field<KeyForGenericRecord> for GenericRecord<T> {
    type Ty = T;
}

struct KeyForGenericRecord;

struct GenericStorage<T>(MaybeUninit<<GenericRecord<T> as Field<KeyForGenericRecord>>::Ty>);

fn main() {
    println!("{}", Record::value());
    let state = FetchState {
        fields: <Fields<'static, 'static> as Param>::make(),
    };
    let (a, b) = state.fields;
    println!("{}", a.1 + b.1);
    let value = GenericStorage::<u32>(MaybeUninit::new(9));
    // SAFETY: the constructor initialized the value.
    println!("{}", unsafe { value.0.assume_init() });
}
