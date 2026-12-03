trait FilterValues<'a> {
    type Ret: Iterator<Item = &'a u32>;

    fn keep_even(self) -> Self::Ret;
}

impl<'a, T: IntoIterator<Item = &'a u32>> FilterValues<'a> for T {
    type Ret = std::iter::Filter<T::IntoIter, fn(&&u32) -> bool>;

    fn keep_even(self) -> Self::Ret {
        fn is_even(value: &&u32) -> bool {
            **value % 2 == 0
        }
        self.into_iter().filter(is_even as fn(&&u32) -> bool)
    }
}

fn main() {
    let values = [10, 13, 32];
    let mut even = values.iter().keep_even();
    println!("{:?} {:?} {:?}", even.next(), even.next(), even.next());
}
