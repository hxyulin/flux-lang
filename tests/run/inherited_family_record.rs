use std::marker::PhantomData;

trait Data {
    type Item<'w, 's>;

    fn make<'w>(value: &'w u32) -> Self::Item<'w, 'static>;
}

struct View;

struct Item<'w, 's> {
    value: &'w u32,
    state: PhantomData<&'s ()>,
}

impl Data for View {
    type Item<'w, 's> = Item<'w, 's>;

    fn make<'w>(value: &'w u32) -> Self::Item<'w, 'static> {
        Self::Item {
            value,
            state: PhantomData,
        }
    }
}

trait Release: Data {
    fn release<'w>(item: Self::Item<'w, '_>) -> Self::Item<'w, 'static>;
}

impl Release for View {
    fn release<'w>(item: Self::Item<'w, '_>) -> Self::Item<'w, 'static> {
        Self::Item {
            value: item.value,
            state: PhantomData,
        }
    }
}

fn main() {
    let local = 42;
    let item = View::make(&local);
    println!("{}", View::release(item).value);
}
