trait Storage {
    type Item;

    fn get_mut(&mut self) -> &mut Self::Item;
}

impl Storage for i32 {
    type Item = i32;

    fn get_mut(&mut self) -> &mut i32 {
        self
    }
}

struct Array<S>(S);

trait Apply<'a, A: 'a> {
    type Output;

    fn apply(self, item: &'a mut A) -> Self::Output;
}

impl<S: Storage<Item = A>, A> Array<S> {
    fn edit<'a, M>(&'a mut self, action: M) -> M::Output
    where
        M: Apply<'a, A>,
    {
        action.apply(self.0.get_mut())
    }
}

struct Increment;

impl<'a> Apply<'a, i32> for Increment {
    type Output = &'a mut i32;

    fn apply(self, item: &'a mut i32) -> &'a mut i32 {
        *item += 1;
        item
    }
}

fn main() {
    let mut array = Array(41);
    let value = array.edit(Increment);
    assert_eq!(*value, 42);
    println!("{}", array.0);
}
